/**
 * Drift guard: the OAuth modal's hardcoded device-code provider list
 * (web/src/shared/components/OAuthModal.tsx) must agree with the
 * backend registry (`provider_flow` in
 * crates/server/src/generic_oauth_routes.rs, Flow::DeviceCode).
 * The modal comment says the two lists have to agree; until now
 * nothing enforced it, and a mismatch makes a provider unreachable
 * from the UI (or sends it to a device-code route that rejects it).
 * Aliases admitted by the backend (`kimi-coding` -> `kimi`,
 * `codebuddy` -> `codebuddy-cn`) are allowed in the modal list.
 *
 * Run with: node --test web/tests/deviceCodeProviders.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

function modalDeviceCodeProviders(): string[] {
  const src = readFileSync(
    path.join(ROOT, "web/src/shared/components/OAuthModal.tsx"),
    "utf8",
  );
  const block = src.match(/const deviceCodeProviders = \[([\s\S]*?)\];/);
  assert.ok(block, "deviceCodeProviders list not found in OAuthModal.tsx");
  return [...block[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
}

function backendDeviceCodeProviders(): { canonical: string[]; aliases: string[] } {
  const src = readFileSync(
    path.join(ROOT, "crates/server/src/generic_oauth_routes.rs"),
    "utf8",
  );
  const fn = src.match(/fn provider_flow\(provider: &str\)[^{]*\{([\s\S]*?)\n\}/);
  assert.ok(fn, "provider_flow not found in generic_oauth_routes.rs");
  const canonical: string[] = [];
  const aliases: string[] = [];
  for (const arm of fn[1].matchAll(/((?:"[^"]+"\s*(?:\|\s*)?)+)\s*=>\s*\("([^"]+)",\s*DeviceCode\)/g)) {
    const names = [...arm[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
    canonical.push(arm[2]);
    for (const name of names) {
      if (name !== arm[2]) aliases.push(name);
    }
  }
  assert.ok(canonical.length > 0, "no DeviceCode arms parsed from provider_flow");
  return { canonical, aliases };
}

test("OAuth modal device-code list matches backend Flow::DeviceCode registry", () => {
  const modal = modalDeviceCodeProviders();
  const { canonical, aliases } = backendDeviceCodeProviders();
  const admitted = new Set([...canonical, ...aliases]);
  for (const provider of modal) {
    assert.ok(
      admitted.has(provider),
      `modal lists "${provider}" but backend provider_flow does not admit it as device-code`,
    );
  }
  for (const provider of canonical) {
    assert.ok(
      modal.includes(provider),
      `backend admits "${provider}" as device-code but the OAuth modal list omits it (unreachable from UI)`,
    );
  }
});
