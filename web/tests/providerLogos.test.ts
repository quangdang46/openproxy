/**
 * Provider-logo guard.
 *
 * Background: 32 files in web/public/providers/ were byte-identical copies
 * of openai.png (the OpenAI mark) standing in for unrelated providers, and
 * three more were copies of another provider's real mark (deepgram.png was
 * anthropic.png, hyperbolic.png was openrouter.png, nanobanana.png was
 * gemini.png — a third-party proxy showing Google's mark). They are now
 * brand-neutral generated initials marks (see
 * web/scripts/generate-provider-initials-logos.mjs). Two further files
 * (nebius.png, siliconflow.png) held JPEG bytes under a .png name; they
 * are real PNGs now. This test keeps all of that from regressing:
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
 *   4. No two logo files are byte-identical unless they are variants of
 *      the same brand/product family on the explicit
 *      SAME_BRAND_DUPLICATE_GROUPS allowlist below — a wrong-brand copy
 *      between different providers fails here.
 *   5. Every logo file's actual bytes match its extension (a JPEG named
 *      .png fails here), sniffed from magic bytes / SVG markup.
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

test("manifest is exactly the 35 former wrong-brand placeholders", () => {
  assert.equal(NEUTRAL_INITIALS_LOGOS.length, 35);
  const ids = NEUTRAL_INITIALS_LOGOS.map((e: any) => e.id);
  assert.equal(new Set(ids).size, ids.length, "manifest ids must be unique");
  // The copied real marks stay real logos, never placeholders.
  for (const real of ["openai", "anthropic", "openrouter", "gemini", "gemini-web"]) {
    assert.ok(!ids.includes(real), `${real}.png is a real logo, not a placeholder`);
  }
  // The three wrong-brand copies found after the original 32.
  assert.ok(ids.includes("deepgram"), "deepgram.png was a copy of anthropic.png");
  assert.ok(ids.includes("hyperbolic"), "hyperbolic.png was a copy of openrouter.png");
  // NanoBanana API (nanobananaapi.ai) is a third-party proxy for Google's
  // Nano Banana models, explicitly not the official Gemini provider
  // (notice in web/src/shared/constants/providers.ts), so it must not
  // ship Google's Gemini mark.
  assert.ok(ids.includes("nanobanana"), "nanobanana.png was a copy of gemini.png");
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

/**
 * The only byte-identical logo groups allowed: variants of the same
 * brand/product family intentionally sharing one mark (regional,
 * web/CLI, or plan variants of one provider). Every other duplicate
 * pair is a wrong-brand copy (anthropic/deepgram, hyperbolic/openrouter
 * were exactly that) and must fail. Adding a group here is a deliberate
 * review decision that the files really are the same brand — never a
 * way to silence a copy between different providers; give the provider
 * without a real logo a neutral initials mark instead.
 */
const SAME_BRAND_DUPLICATE_GROUPS: string[][] = [
  ["alicode-intl.png", "alicode.png"],
  ["cline.png", "clinepass.png"],
  ["codebuddy-cn.png", "codebuddy-intl.png"],
  // Reviewed: one product, two surfaces. The `github` provider is named
  // "GitHub Copilot" (providers.ts; crates/providers/providers.json
  // baseUrl api.githubcopilot.com, website github.com/features/copilot)
  // and `copilot.png` is the CLI-tool card for the same GitHub Copilot
  // (cliTools.ts: name "GitHub Copilot", mitmDomain
  // api.individual.githubcopilot.com). The shared file is the Copilot
  // mascot mark, correct for both; no distinct in-repo asset exists.
  ["copilot.png", "github.png"],
  ["deepseek-web.png", "deepseek.png"],
  // Reviewed: gemini (ai.google.dev / generativelanguage.googleapis.com)
  // and gemini-web (gemini.google.com) are Google's own Gemini surfaces
  // sharing the Gemini spark. nanobanana.png was formerly in this group
  // but is NOT same-brand: NanoBanana API is a third-party proxy
  // (providers.ts notice: "3rd-party proxy for Google Nano Banana ...
  // For official, use Gemini provider"), so it now carries a neutral
  // "NB" initials mark (NEUTRAL_INITIALS_LOGOS) instead of Google's mark.
  ["gemini-web.png", "gemini.png"],
  ["glm-cn.png", "glm.png"],
  ["grok-cli.png", "grok-web.png", "xai.png"], // Grok / xAI
  ["kimi-coding.png", "kimi.png"],
  ["mimo-free.png", "xiaomi-mimo.png", "xiaomi-tokenplan.png"],
  ["minimax-cn.png", "minimax-code-global.png", "minimax-code.png", "minimax.png"],
  ["ollama-local.png", "ollama-search.png", "ollama.png"],
  ["opencode-go.png", "opencode.png"],
  ["perplexity-agent.png", "perplexity-web.png", "perplexity.png"],
  ["sensenova-intl.png", "sensenova.png"],
  ["vertex-partner.png", "vertex.png"],
];

function logoFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true })
    .filter((e) => e.isFile())
    .map((e) => e.name)
    .sort();
}

/**
 * Byte-duplicate guard: every group of byte-identical files in `dir`
 * must be exactly one SAME_BRAND_DUPLICATE_GROUPS entry, and every
 * allowlisted group must still exist and still be byte-identical (so a
 * stale allowlist entry fails instead of quietly covering a future
 * copy). Returns error strings; empty = all good.
 */
function duplicateLogoErrors(dir: string): string[] {
  const errors: string[] = [];
  const byHash = new Map<string, string[]>();
  for (const file of logoFiles(dir)) {
    const h = createHash("sha256").update(readFileSync(path.join(dir, file))).digest("hex");
    byHash.set(h, [...(byHash.get(h) ?? []), file]);
  }
  const allowed = new Set(SAME_BRAND_DUPLICATE_GROUPS.map((g) => [...g].sort().join("\n")));
  for (const group of byHash.values()) {
    if (group.length < 2) continue;
    if (!allowed.has([...group].sort().join("\n"))) {
      errors.push(
        `byte-identical logos across different providers: ${group.join(", ")} — ` +
          `replace the wrong-brand copy with a neutral initials mark ` +
          `(web/scripts/generate-provider-initials-logos.mjs), or, only if these ` +
          `are variants of the same brand, add the group to SAME_BRAND_DUPLICATE_GROUPS`,
      );
    }
  }
  for (const group of SAME_BRAND_DUPLICATE_GROUPS) {
    const hashes = group.map((file) => {
      try {
        return createHash("sha256").update(readFileSync(path.join(dir, file))).digest("hex");
      } catch {
        return null;
      }
    });
    if (hashes.some((h) => h === null) || new Set(hashes).size !== 1) {
      errors.push(
        `stale SAME_BRAND_DUPLICATE_GROUPS entry [${group.join(", ")}]: ` +
          `files are missing or no longer byte-identical — update the allowlist`,
      );
    }
  }
  return errors;
}

type LogoFormat = "png" | "jpeg" | "gif" | "webp" | "ico" | "svg";

const EXTENSION_FORMAT: Record<string, LogoFormat> = {
  ".png": "png",
  ".jpg": "jpeg",
  ".jpeg": "jpeg",
  ".gif": "gif",
  ".webp": "webp",
  ".ico": "ico",
  ".svg": "svg",
};

/** Sniff the real format from magic bytes (SVG: markup), not the name. */
function sniffLogoFormat(buf: Buffer): LogoFormat | null {
  if (buf.length >= 8 && buf.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]))) return "png";
  if (buf.length >= 3 && buf[0] === 0xff && buf[1] === 0xd8 && buf[2] === 0xff) return "jpeg";
  if (buf.subarray(0, 6).toString("latin1").startsWith("GIF8")) return "gif";
  if (buf.subarray(0, 4).toString("latin1") === "RIFF" && buf.subarray(8, 12).toString("latin1") === "WEBP") return "webp";
  if (buf.length >= 4 && buf[0] === 0x00 && buf[1] === 0x00 && buf[2] === 0x01 && buf[3] === 0x00) return "ico";
  const head = buf.subarray(0, 2048).toString("utf8").replace(/^\uFEFF/, "").trimStart();
  if (head.startsWith("<") && /<svg[\s>]/.test(head)) return "svg";
  return null;
}

/**
 * Extension/format guard: every file in `dir` must carry a known image
 * extension and bytes that actually are that format (nebius.png and
 * siliconflow.png were JPEGs under a .png name). Returns error strings;
 * empty = all good.
 */
function formatMismatchErrors(dir: string): string[] {
  const errors: string[] = [];
  for (const file of logoFiles(dir)) {
    const ext = path.extname(file).toLowerCase();
    const expected = EXTENSION_FORMAT[ext];
    if (!expected) {
      errors.push(`${file}: unknown logo extension "${ext || "(none)"}"`);
      continue;
    }
    const actual = sniffLogoFormat(readFileSync(path.join(dir, file)));
    if (actual !== expected) {
      errors.push(
        `${file}: extension ${ext} but bytes are ${actual ?? "not a recognized image"} — ` +
          `convert the file to real ${expected} or rename it and update its references`,
      );
    }
  }
  return errors;
}

test("no byte-duplicate logos across different providers", () => {
  // Allowlist hygiene: groups of >=2, no file in two groups.
  const seen = new Set<string>();
  for (const group of SAME_BRAND_DUPLICATE_GROUPS) {
    assert.ok(group.length >= 2, `allowlist group too small: ${group}`);
    for (const file of group) {
      assert.ok(!seen.has(file), `${file} appears in two allowlist groups`);
      seen.add(file);
      assert.ok(existsSync(path.join(LOGO_DIR, file)), `allowlisted ${file} missing`);
    }
  }
  assert.deepEqual(duplicateLogoErrors(LOGO_DIR), []);
});

test("every logo file's bytes match its extension", () => {
  assert.ok(logoFiles(LOGO_DIR).length >= 150, "expected the full logo set");
  assert.deepEqual(formatMismatchErrors(LOGO_DIR), []);
});

test("planted wrong-brand duplicate fails the guard, naming both files", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "openproxy-logos-"));
  try {
    cpSync(LOGO_DIR, dir, { recursive: true });
    // Recreate the anthropic/deepgram bug class on non-manifest files:
    // openai showing the Anthropic mark.
    writeFileSync(path.join(dir, "openai.png"), readFileSync(path.join(dir, "anthropic.png")));
    const errors = duplicateLogoErrors(dir);
    assert.equal(errors.length, 1, `expected exactly the planted failure, got: ${errors}`);
    assert.ok(errors[0].includes("anthropic.png"), errors[0]);
    assert.ok(errors[0].includes("openai.png"), errors[0]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("planted extension/format mismatches fail the guard, naming the files", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "openproxy-logos-"));
  try {
    cpSync(LOGO_DIR, dir, { recursive: true });
    // Recreate the nebius/siliconflow bug: JPEG bytes under a .png name.
    writeFileSync(
      path.join(dir, "nebius.png"),
      Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00]),
    );
    // And the mirror image: PNG bytes under an .svg name.
    writeFileSync(path.join(dir, "pi.svg"), readFileSync(path.join(dir, "openai.png")));
    const errors = formatMismatchErrors(dir);
    assert.equal(errors.length, 2, `expected exactly the planted failures, got: ${errors}`);
    assert.ok(errors.some((e) => e.includes("nebius.png") && e.includes("jpeg")), `${errors}`);
    assert.ok(errors.some((e) => e.includes("pi.svg") && e.includes("png")), `${errors}`);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
