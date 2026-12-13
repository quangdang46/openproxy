#!/usr/bin/env node
/**
 * generate-provider-initials-logos.mjs — brand-neutral initials marks for
 * providers that have no real logo asset.
 *
 * Why this exists: 32 files in web/public/providers/ were byte-identical
 * copies of openai.png (the OpenAI mark) used as placeholders for unrelated
 * providers (agentrouter, baidu, tencent, scaleway, ...), and three more
 * were byte-identical copies of another provider's real mark (deepgram.png
 * was anthropic.png, hyperbolic.png was openrouter.png, nanobanana.png
 * was gemini.png — NanoBanana API is a third-party proxy, not Google;
 * see its notice in web/src/shared/constants/providers.ts). Showing another
 * company's logo for a provider is wrong; until a real logo is available
 * for one of these providers, it gets a neutral generated mark instead:
 * its initials (the provider's `textIcon` in
 * web/src/shared/constants/providers.ts; qoder/qoder-cn have no textIcon
 * and nanobanana's is an emoji, so theirs are derived from the display
 * name/alias) in white on a muted
 * neutral (slate/zinc/stone/gray) rounded square. No brand colors, no
 * copied artwork.
 *
 * The marks stay at /providers/<id>.png (128x128, the size of the files
 * they replace) because the dashboard builds that URL dynamically
 * (e.g. ProvidersPageClient, providerIcon.ts); only the pixels change.
 *
 * Deterministic: Node built-ins only (zlib for PNG IDAT), a built-in 5x7
 * bitmap font, background picked by an FNV-1a hash of the provider id.
 * Same input -> same bytes on the same Node/zlib, so the guard test
 * (web/tests/providerLogos.test.ts) can byte-compare every file against
 * a fresh render and fail if a placeholder is ever replaced by a copied
 * brand mark again.
 *
 * Usage (from web/):
 *   node scripts/generate-provider-initials-logos.mjs          # (re)write the manifest PNGs
 *   node scripts/generate-provider-initials-logos.mjs --check  # verify, write nothing
 *
 * To retire a placeholder once a real logo lands: drop the real
 * /providers/<id>.png in place and remove the id from
 * NEUTRAL_INITIALS_LOGOS below in the same change.
 */

import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { deflateSync } from "node:zlib";

export const LOGO_DIR = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
  "public",
  "providers",
);

/**
 * The 35 providers whose logo was a copy of another provider's mark (32
 * copies of openai.png, deepgram.png = anthropic.png, hyperbolic.png =
 * openrouter.png, nanobanana.png = gemini.png), with the initials
 * rendered on their neutral mark — each provider's `textIcon` in
 * web/src/shared/constants/providers.ts (nanobanana: "NB" from its
 * alias/name; its textIcon is an emoji). Sorted by id. The providers
 * whose real marks were copied (openai, anthropic, openrouter, gemini)
 * are NOT in this list: their files are their real marks and stay
 * untouched.
 */
export const NEUTRAL_INITIALS_LOGOS = [
  { id: "agentrouter", initials: "AR" },
  { id: "aimlapi", initials: "AM" },
  { id: "api-airforce", initials: "AF" },
  { id: "assemblyai", initials: "AA" },
  { id: "baidu", initials: "BQ" },
  { id: "baseten", initials: "BT" },
  { id: "bazaarlink", initials: "BZ" },
  { id: "bluesminds", initials: "BM" },
  { id: "bytez", initials: "BT" },
  { id: "chatgpt-web", initials: "CG" },
  { id: "completions", initials: "CM" },
  { id: "deepgram", initials: "DG" },
  { id: "enally", initials: "EN" },
  { id: "freetheai", initials: "FA" },
  { id: "hyperbolic", initials: "HY" },
  { id: "kilo-gateway", initials: "KG" },
  { id: "kluster", initials: "KL" },
  { id: "llm7", initials: "L7" },
  { id: "longcat", initials: "LC" },
  { id: "morph", initials: "MR" },
  { id: "nanobanana", initials: "NB" },
  { id: "nous", initials: "NR" },
  { id: "nous-research", initials: "NR" },
  { id: "nscale", initials: "NS" },
  { id: "opencode-zen", initials: "OC" },
  { id: "poolside", initials: "PO" },
  { id: "predibase", initials: "PB" },
  { id: "publicai", initials: "PA" },
  { id: "puter", initials: "PT" },
  { id: "qoder", initials: "QA" },
  { id: "qoder-cn", initials: "QC" },
  { id: "sambanova", initials: "SN" },
  { id: "scaleway", initials: "SC" },
  { id: "tencent", initials: "TH" },
  { id: "uncloseai", initials: "UA" },
];

/** Muted neutrals only (slate/zinc/stone/gray 600-700); white text on each. */
export const NEUTRAL_PALETTE = [
  [0x33, 0x41, 0x55], // slate-700
  [0x3f, 0x3f, 0x46], // zinc-700
  [0x44, 0x40, 0x3c], // stone-700
  [0x37, 0x41, 0x51], // gray-700
  [0x47, 0x55, 0x69], // slate-600
  [0x52, 0x52, 0x5b], // zinc-600
  [0x57, 0x53, 0x4e], // stone-600
  [0x4b, 0x55, 0x63], // gray-600
];

/** 5x7 bitmap font, rows top-to-bottom, "1" = filled pixel. */
const FONT = {
  A: ["01110", "10001", "10001", "11111", "10001", "10001", "10001"],
  B: ["11110", "10001", "10001", "11110", "10001", "10001", "11110"],
  C: ["01110", "10001", "10000", "10000", "10000", "10001", "01110"],
  D: ["11100", "10010", "10001", "10001", "10001", "10010", "11100"],
  E: ["11111", "10000", "10000", "11110", "10000", "10000", "11111"],
  F: ["11111", "10000", "10000", "11110", "10000", "10000", "10000"],
  G: ["01110", "10001", "10000", "10111", "10001", "10001", "01111"],
  H: ["10001", "10001", "10001", "11111", "10001", "10001", "10001"],
  I: ["01110", "00100", "00100", "00100", "00100", "00100", "01110"],
  J: ["00111", "00010", "00010", "00010", "00010", "10010", "01100"],
  K: ["10001", "10010", "10100", "11000", "10100", "10010", "10001"],
  L: ["10000", "10000", "10000", "10000", "10000", "10000", "11111"],
  M: ["10001", "11011", "10101", "10101", "10001", "10001", "10001"],
  N: ["10001", "11001", "10101", "10011", "10001", "10001", "10001"],
  O: ["01110", "10001", "10001", "10001", "10001", "10001", "01110"],
  P: ["11110", "10001", "10001", "11110", "10000", "10000", "10000"],
  Q: ["01110", "10001", "10001", "10001", "10101", "10010", "01101"],
  R: ["11110", "10001", "10001", "11110", "10100", "10010", "10001"],
  S: ["01111", "10000", "10000", "01110", "00001", "00001", "11110"],
  T: ["11111", "00100", "00100", "00100", "00100", "00100", "00100"],
  U: ["10001", "10001", "10001", "10001", "10001", "10001", "01110"],
  V: ["10001", "10001", "10001", "10001", "10001", "01010", "00100"],
  W: ["10001", "10001", "10001", "10101", "10101", "10101", "01010"],
  X: ["10001", "01010", "00100", "00100", "00100", "01010", "10001"],
  Y: ["10001", "10001", "01010", "00100", "00100", "00100", "00100"],
  Z: ["11111", "00001", "00010", "00100", "01000", "10000", "11111"],
  0: ["01110", "10001", "10011", "10101", "11001", "10001", "01110"],
  1: ["00100", "01100", "00100", "00100", "00100", "00100", "01110"],
  2: ["01110", "10001", "00001", "00010", "00100", "01000", "11111"],
  3: ["11111", "00010", "00100", "00010", "00001", "10001", "01110"],
  4: ["00010", "00110", "01010", "10010", "11111", "00010", "00010"],
  5: ["11111", "10000", "11110", "00001", "00001", "10001", "01110"],
  6: ["00110", "01000", "10000", "11110", "10001", "10001", "01110"],
  7: ["11111", "00001", "00010", "00100", "01000", "01000", "01000"],
  8: ["01110", "10001", "10001", "01110", "10001", "10001", "01110"],
  9: ["01110", "10001", "10001", "01111", "00001", "00010", "01100"],
};

const SIZE = 128;
const RADIUS = 24;
const SCALE = 7; // one font pixel = 7x7 output pixels
const GLYPH_W = 5;
const GLYPH_H = 7;
const GLYPH_GAP = 2; // font pixels between the two initials
const SS = 4; // supersampling factor for antialiased edges

/** FNV-1a 32-bit hash of the provider id; picks the neutral background. */
function hashId(id) {
  let h = 0x811c9dc5;
  for (let i = 0; i < id.length; i += 1) {
    h ^= id.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return h >>> 0;
}

/**
 * Background assignment for the manifest: hash of the id, bumped past any
 * shade already taken by a provider with the same initials, so marks that
 * share initials (baseten/bytez "BT", nous/nous-research "NR") never come
 * out byte-identical.
 */
const BACKGROUND_INDEX = (() => {
  const takenByInitials = new Map();
  const assignment = new Map();
  for (const { id, initials } of NEUTRAL_INITIALS_LOGOS) {
    const taken = takenByInitials.get(initials) ?? new Set();
    let index = hashId(id) % NEUTRAL_PALETTE.length;
    while (taken.has(index)) index = (index + 1) % NEUTRAL_PALETTE.length;
    taken.add(index);
    takenByInitials.set(initials, taken);
    assignment.set(id, index);
  }
  return assignment;
})();

export function backgroundFor(id) {
  const index = BACKGROUND_INDEX.get(id) ?? hashId(id) % NEUTRAL_PALETTE.length;
  return NEUTRAL_PALETTE[index];
}

/**
 * Render one neutral initials mark as a 128x128 RGBA PNG Buffer.
 * Pure function of (id, initials): id only selects the background shade,
 * so providers sharing initials (baseten/bytez "BT") still differ.
 */
export function renderInitialsLogo(id, initials) {
  if (!/^[A-Z0-9]{2}$/.test(initials)) {
    throw new Error(`initials for ${id} must be 2 chars A-Z0-9, got ${JSON.stringify(initials)}`);
  }
  const bg = backgroundFor(id);
  const textW = (GLYPH_W * 2 + GLYPH_GAP) * SCALE;
  const textH = GLYPH_H * SCALE;
  const originX = (SIZE - textW) / 2;
  const originY = (SIZE - textH) / 2;

  const inRoundedRect = (x, y) => {
    const cx = Math.min(Math.max(x, RADIUS), SIZE - RADIUS);
    const cy = Math.min(Math.max(y, RADIUS), SIZE - RADIUS);
    return (x - cx) ** 2 + (y - cy) ** 2 <= RADIUS ** 2;
  };
  const inGlyph = (x, y) => {
    const gx = Math.floor((x - originX) / SCALE);
    const gy = Math.floor((y - originY) / SCALE);
    if (gy < 0 || gy >= GLYPH_H || gx < 0 || gx >= GLYPH_W * 2 + GLYPH_GAP) return false;
    if (gx >= GLYPH_W && gx < GLYPH_W + GLYPH_GAP) return false;
    const glyph = FONT[initials[gx < GLYPH_W ? 0 : 1]];
    return glyph[gy][gx < GLYPH_W ? gx : gx - GLYPH_W - GLYPH_GAP] === "1";
  };

  // Supersample, then box-downsample with premultiplied alpha so the
  // rounded corners and glyph edges antialias against transparency.
  const rgba = Buffer.alloc(SIZE * SIZE * 4);
  for (let y = 0; y < SIZE; y += 1) {
    for (let x = 0; x < SIZE; x += 1) {
      let r = 0;
      let g = 0;
      let b = 0;
      let a = 0;
      for (let sy = 0; sy < SS; sy += 1) {
        for (let sx = 0; sx < SS; sx += 1) {
          const px = x + (sx + 0.5) / SS;
          const py = y + (sy + 0.5) / SS;
          if (!inRoundedRect(px, py)) continue;
          const c = inGlyph(px, py) ? [0xff, 0xff, 0xff] : bg;
          r += c[0];
          g += c[1];
          b += c[2];
          a += 1;
        }
      }
      const o = (y * SIZE + x) * 4;
      if (a > 0) {
        rgba[o] = Math.round(r / a);
        rgba[o + 1] = Math.round(g / a);
        rgba[o + 2] = Math.round(b / a);
        rgba[o + 3] = Math.round((a / (SS * SS)) * 255);
      }
    }
  }
  return encodePng(rgba, SIZE, SIZE);
}

// --- Minimal PNG encoder (8-bit RGBA, filter 0, zlib IDAT) ----------------

const CRC_TABLE = (() => {
  const table = new Int32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let c = n;
    for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c;
  }
  return table;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i += 1) {
    c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const out = Buffer.alloc(12 + data.length);
  out.writeUInt32BE(data.length, 0);
  out.write(type, 4, "ascii");
  data.copy(out, 8);
  out.writeUInt32BE(crc32(out.subarray(4, 8 + data.length)), 8 + data.length);
  return out;
}

function encodePng(rgba, width, height) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // color type RGBA
  const raw = Buffer.alloc(height * (1 + width * 4));
  for (let y = 0; y < height; y += 1) {
    rgba.copy(raw, y * (1 + width * 4) + 1, y * width * 4, (y + 1) * width * 4);
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", ihdr),
    chunk("IDAT", deflateSync(raw, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

// --- Check / write ----------------------------------------------------------

/**
 * Verify every manifest logo in `logoDir` is byte-identical to its
 * generated neutral initials mark. Returns a list of error strings
 * (empty = all good). This is what stops a copied brand logo from
 * silently coming back as a placeholder.
 */
export function checkNeutralInitialsLogos(logoDir = LOGO_DIR) {
  const errors = [];
  for (const { id, initials } of NEUTRAL_INITIALS_LOGOS) {
    const file = path.join(logoDir, `${id}.png`);
    let actual;
    try {
      actual = readFileSync(file);
    } catch {
      errors.push(`${id}.png is missing (expected neutral initials mark "${initials}")`);
      continue;
    }
    if (!actual.equals(renderInitialsLogo(id, initials))) {
      errors.push(
        `${id}.png is not the generated neutral initials mark "${initials}" — ` +
          `regenerate with: node scripts/generate-provider-initials-logos.mjs ` +
          `(or, if this is a real logo, remove "${id}" from NEUTRAL_INITIALS_LOGOS)`,
      );
    }
  }
  return errors;
}

function main(argv) {
  if (argv.includes("--check")) {
    const errors = checkNeutralInitialsLogos();
    if (errors.length > 0) {
      console.error("provider initials-logo check FAILED:\n");
      for (const e of errors) console.error(`  - ${e}`);
      process.exit(1);
    }
    console.log(
      `provider initials-logo check OK: ${NEUTRAL_INITIALS_LOGOS.length} neutral initials marks match their generated render.`,
    );
    return;
  }
  for (const { id, initials } of NEUTRAL_INITIALS_LOGOS) {
    writeFileSync(path.join(LOGO_DIR, `${id}.png`), renderInitialsLogo(id, initials));
  }
  console.log(
    `wrote ${NEUTRAL_INITIALS_LOGOS.length} neutral initials logos to ${LOGO_DIR}`,
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2));
}
