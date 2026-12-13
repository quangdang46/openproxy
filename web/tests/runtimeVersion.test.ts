/**
 * Unit tests for the runtime version fetch + first-load update
 * banner retry (web/src/shared/utils/runtimeVersion.ts,
 * re-exported from shared/constants/config.ts). The server
 * serves `latestVersion: null` while its background update check
 * is pending (first seconds after startup) or has failed
 * (offline / opted out); the banner must still appear on first
 * load once the check lands, without polling forever offline.
 *
 *   node --test web/tests/runtimeVersion.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";

type ConfigModule = typeof import("../src/shared/utils/runtimeVersion.ts");

let caseNo = 0;
/** Fresh module instance (the version cache is module state). */
async function freshConfig(): Promise<ConfigModule> {
  caseNo += 1;
  return import(`../src/shared/utils/runtimeVersion.ts?case=${caseNo}`);
}

function versionResponse(body: unknown, ok = true) {
  return { ok, json: async () => body };
}

test("retry resolves once latestVersion lands, reporting each attempt", async () => {
  const { fetchRuntimeVersionWithRetry } = await freshConfig();
  const results = [
    { currentVersion: "0.3.0", latestVersion: null, hasUpdate: false },
    null,
    { currentVersion: "0.3.0", latestVersion: "0.4.0", hasUpdate: true },
  ];
  let calls = 0;
  const seen: unknown[] = [];
  const sleeps: number[] = [];
  const info = await fetchRuntimeVersionWithRetry({
    fetchOnce: async () => results[calls++],
    sleep: async (ms) => {
      sleeps.push(ms);
    },
    onResult: (data) => seen.push(data),
  });
  assert.equal(calls, 3);
  assert.equal(seen.length, 3);
  assert.deepEqual(sleeps, [1500, 1500]);
  assert.equal(info?.latestVersion, "0.4.0");
  assert.equal(info?.hasUpdate, true);
});

test("retry stops immediately when latest is known (no update)", async () => {
  const { fetchRuntimeVersionWithRetry } = await freshConfig();
  let calls = 0;
  const info = await fetchRuntimeVersionWithRetry({
    fetchOnce: async () => {
      calls += 1;
      return { currentVersion: "0.3.0", latestVersion: "0.3.0", hasUpdate: false };
    },
    sleep: async () => {
      throw new Error("must not sleep");
    },
  });
  assert.equal(calls, 1);
  assert.equal(info?.hasUpdate, false);
});

test("retry is bounded offline: defaults exhaust silently", async () => {
  const {
    fetchRuntimeVersionWithRetry,
    RUNTIME_VERSION_MAX_ATTEMPTS,
    RUNTIME_VERSION_RETRY_DELAY_MS,
  } = await freshConfig();
  let calls = 0;
  const sleeps: number[] = [];
  const info = await fetchRuntimeVersionWithRetry({
    fetchOnce: async () => {
      calls += 1;
      return { currentVersion: "0.3.0", latestVersion: null, hasUpdate: false };
    },
    sleep: async (ms) => {
      sleeps.push(ms);
    },
  });
  assert.equal(calls, RUNTIME_VERSION_MAX_ATTEMPTS);
  assert.equal(sleeps.length, RUNTIME_VERSION_MAX_ATTEMPTS - 1);
  assert.ok(sleeps.every((ms) => ms === RUNTIME_VERSION_RETRY_DELAY_MS));
  assert.equal(info?.currentVersion, "0.3.0");
  assert.equal(info?.latestVersion, null);
});

test("retry stops when the caller goes away (unmount)", async () => {
  const { fetchRuntimeVersionWithRetry } = await freshConfig();
  let calls = 0;
  let active = true;
  const info = await fetchRuntimeVersionWithRetry({
    fetchOnce: async () => {
      calls += 1;
      active = false;
      return null;
    },
    sleep: async () => {},
    shouldContinue: () => active,
  });
  assert.equal(calls, 1);
  assert.equal(info, null);
});

test("fetchRuntimeVersion does not session-cache an unknown latest", async () => {
  const { fetchRuntimeVersion } = await freshConfig();
  const bodies = [
    { currentVersion: "0.3.0", latestVersion: null, hasUpdate: false },
    { currentVersion: "0.3.0", latestVersion: "v0.4.0", hasUpdate: true },
  ];
  let calls = 0;
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () =>
    versionResponse(bodies[Math.min(calls++, bodies.length - 1)])) as typeof fetch;
  try {
    const first = await fetchRuntimeVersion();
    assert.equal(first?.latestVersion, null);
    // Not cached: the next call re-fetches and sees the update.
    const second = await fetchRuntimeVersion();
    assert.equal(second?.latestVersion, "0.4.0");
    assert.equal(second?.hasUpdate, true);
    assert.equal(calls, 2);
    // Known latest stays cached for the session.
    const third = await fetchRuntimeVersion();
    assert.equal(third?.latestVersion, "0.4.0");
    assert.equal(calls, 2);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("fetchRuntimeVersion error resolves null and allows retry", async () => {
  const { fetchRuntimeVersion } = await freshConfig();
  let calls = 0;
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => {
    calls += 1;
    if (calls === 1) throw new Error("offline");
    return versionResponse({
      currentVersion: "0.3.0",
      latestVersion: "0.3.0",
      hasUpdate: false,
    });
  }) as typeof fetch;
  try {
    assert.equal(await fetchRuntimeVersion(), null);
    assert.equal((await fetchRuntimeVersion())?.latestVersion, "0.3.0");
    assert.equal(calls, 2);
  } finally {
    globalThis.fetch = originalFetch;
  }
});
