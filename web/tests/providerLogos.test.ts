/**
 * Provider-logo guard.
 *
 * Background: 32 files in web/public/providers/ were byte-identical copies
 * of openai.png (the OpenAI mark) standing in for unrelated providers.
 * They are now brand-neutral generated initials marks (see
 * web/scripts/generate-provider-initials-logos.mjs). This test keeps it
 * that way:
 *
 *   1. Every provider in the Rust registries (the dashboard builds
 *      /providers/<id>.png dynamically) has a logo file, and every
 *      literal /providers/<file> reference in web/src resolves.
 *   2. Each placeholder on the NEUTRAL_INITIALS_LOGOS manifest is
 *      byte-identical to its deterministic neutral render — so a copied
 *      brand mark (the old openai.png placeholder included) fails here
 *      instead of shipping.
 *   3. No neutral mark collides with another neutral mark or with any
 *      real provider logo.
 *
 * Run with: node --test web/tests/providerLogos.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import {
  cpSync,
  existsSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
// @ts-expect-error plain .mjs generator script, no type declarations
import {
  NEUTRAL_INITIALS_LOGOS,
  NEUTRAL_PALETTE,
  checkNeutralInitialsLogos,
  renderInitialsLogo,
} from "../scripts/generate-provider-initials-logos.mjs";

const WEB = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const ROOT = path.resolve(WEB, "..");
const LOGO_DIR = path.join(WEB, "public", "providers");

function registryProviderIds(): string[] {
  const ids = new Set<string>();
  for (const file of ["providers.json", "service-providers.json"]) {
    const registry = JSON.parse(
      readFileSync(path.join(ROOT, "crates", "providers", file), "utf8"),
    );
    for (const id of Object.keys(registry)) ids.add(id);
  }
  return [...ids].sort();
}

function literalLogoRefs(): string[] {
  const refs = new Set<string>();
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (/\.(ts|tsx|astro)$/.test(entry.name)) {
        const src = readFileSync(full, "utf8");
        for (const m of src.matchAll(/\/providers\/([\w.-]+\.(?:png|svg))/g)) {
          refs.add(m[1]);
        }
      }
    }
  };
  walk(path.join(WEB, "src"));
  return [...refs].sort();
}

test("every registry provider has a logo file", () => {
  const ids = registryProviderIds();
  assert.ok(ids.length >= 150, `registry provider count: ${ids.length}`);
  const missing = ids.filter((id) => {
    const file = path.join(LOGO_DIR, `${id}.png`);
    return !existsSync(file) || statSync(file).size === 0;
  });
  assert.deepEqual(missing, [], `providers missing /providers/<id>.png: ${missing}`);
});

test("every literal /providers/<file> reference in web/src exists", () => {
  const refs = literalLogoRefs();
  assert.ok(refs.length > 0, "expected literal logo references in web/src");
  const missing = refs.filter((ref) => !existsSync(path.join(LOGO_DIR, ref)));
  assert.deepEqual(missing, [], `referenced logo files missing: ${missing}`);
});

test("manifest is exactly the 32 former openai.png placeholders", () => {
  assert.equal(NEUTRAL_INITIALS_LOGOS.length, 32);
  const ids = NEUTRAL_INITIALS_LOGOS.map((e: any) => e.id);
  assert.equal(new Set(ids).size, ids.length, "manifest ids must be unique");
  assert.ok(!ids.includes("openai"), "openai.png is a real logo, not a placeholder");
  for (const { id, initials } of NEUTRAL_INITIALS_LOGOS) {
    assert.match(initials, /^[A-Z0-9]{2}$/, `${id} initials`);
    assert.ok(
      registryProviderIds().includes(id),
      `${id} on the manifest is not a registry provider`,
    );
  }
});

test("placeholder logos are the generated neutral initials marks", () => {
  assert.deepEqual(checkNeutralInitialsLogos(LOGO_DIR), []);
});

test("neutral marks collide with no other logo, real or generated", () => {
  const neutralIds = new Set(NEUTRAL_INITIALS_LOGOS.map((e: any) => `${e.id}.png`));
  const hash = (file: string) =>
    createHash("sha256").update(readFileSync(path.join(LOGO_DIR, file))).digest("hex");
  const neutralHashes = new Map<string, string>();
  for (const file of neutralIds) {
    const h = hash(file);
    assert.ok(
      !neutralHashes.has(h),
      `${file} is byte-identical to ${neutralHashes.get(h)}`,
    );
    neutralHashes.set(h, file);
  }
  for (const file of readdirSync(LOGO_DIR)) {
    if (neutralIds.has(file)) continue;
    assert.ok(
      !neutralHashes.has(hash(file)),
      `${file} is byte-identical to placeholder ${neutralHashes.get(hash(file))}`,
    );
  }
});

test("render is deterministic and palette stays neutral", () => {
  const a = renderInitialsLogo("baidu", "BQ");
  const b = renderInitialsLogo("baidu", "BQ");
  assert.ok(a.equals(b), "same input must render identical bytes");
  assert.ok(
    !a.equals(renderInitialsLogo("tencent", "TH")),
    "different providers must render different marks",
  );
  // Neutral = low saturation (max-min channel spread small) and dark
  // enough for white initials; no brand colors may sneak into the palette.
  for (const [r, g, bl] of NEUTRAL_PALETTE) {
    // Slate (the bluest neutral here) spreads 34; saturated brand colors spread far more.
    assert.ok(Math.max(r, g, bl) - Math.min(r, g, bl) <= 40, `palette color ${[r, g, bl]}`);
    assert.ok(Math.max(r, g, bl) <= 0x69, `palette color too light: ${[r, g, bl]}`);
  }
});

test("planted copied brand mark fails the check, naming the file", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "openproxy-logos-"));
  try {
    cpSync(LOGO_DIR, dir, { recursive: true });
    // Recreate the original bug: baidu showing the OpenAI mark.
    writeFileSync(path.join(dir, "baidu.png"), readFileSync(path.join(dir, "openai.png")));
    const errors = checkNeutralInitialsLogos(dir);
    assert.equal(errors.length, 1, `expected exactly the planted failure, got: ${errors}`);
    assert.ok(errors[0].includes("baidu.png"), errors[0]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
