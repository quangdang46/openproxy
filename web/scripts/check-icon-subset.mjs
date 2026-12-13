#!/usr/bin/env node
/**
 * check-icon-subset.mjs — Material Symbols subset guard.
 *
 * The dashboard ships a subset icon font
 * (`src/shared/components/styles/material-symbols-outlined.subset.woff2`,
 * ~47 KB instead of the 3.96 MB upstream variable font; see
 * `scripts/subset-material-symbols.py`). An icon name that is not in the
 * subset does not fail anywhere at build time — it silently renders as its
 * literal ligature text (e.g. the words "expand_more" in the UI). This
 * script makes that a build failure instead:
 *
 *   1. It reads the ligature names actually present in the subset font
 *      (WOFF2 directory + brotli via node:zlib, then cmap + GSUB ligature
 *      subtables — no dependencies, and no manifest that can drift from
 *      the font binary).
 *   2. It statically collects icon names referenced from `web/src`:
 *        - ligature text / string branches inside elements whose class
 *          contains `material-symbols-outlined`
 *          (`>delete<`, `{copied ? "check" : "content_copy"}`),
 *        - `icon="…"`, `iconRight="…"`, `icon: "…"`, `icon = "…"` values,
 *          including ternary / `||` fallback branches
 *          (`icon={isDark ? "light_mode" : "dark_mode"}`).
 *      Dynamic values (`{cap.icon}`, `{tool.icon}`) are covered at their
 *      definition site by the `icon:` rule. Comparison operands
 *      (`copied === "tunnel_url" ? …`) are not collected.
 *   3. Any referenced name missing from the subset exits non-zero and
 *      lists every offending `file:line`.
 *
 * Fix for a failure: if the icon exists upstream, re-run
 * `python3 web/scripts/subset-material-symbols.py` to regenerate the
 * subset; if it does not (renamed/typo'd name), pick an existing icon.
 *
 * Wired into `pnpm build` and `pnpm test` (see package.json); run alone
 * with `pnpm check:icons`. Optional path arguments replace the default
 * `src/` scan root (used to prove the guard on a planted file).
 */

import { readFileSync, readdirSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { brotliDecompressSync } from "node:zlib";

const WEB_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const FONT_PATH = path.join(
  WEB_ROOT,
  "src/shared/components/styles/material-symbols-outlined.subset.woff2",
);
const SCAN_EXTS = new Set([".tsx", ".ts", ".astro", ".jsx", ".js"]);
const ICON_NAME = /^[a-z][a-z0-9_]*$/;

// ---------------------------------------------------------------------------
// Subset font: WOFF2 -> { cmap, GSUB } table bytes
// ---------------------------------------------------------------------------

// WOFF2 known table tags, in spec order (index 63 = custom tag follows).
const WOFF2_TAGS = [
  "cmap", "head", "hhea", "hmtx", "maxp", "name", "OS/2", "post",
  "cvt ", "fpgm", "glyf", "loca", "prep", "CFF ", "VORG", "EBDT",
  "EBLC", "gasp", "hdmx", "kern", "LTSH", "PCLT", "VDMX", "vhea",
  "vmtx", "BASE", "GDEF", "GPOS", "GSUB", "EBSC", "JSTF", "MATH",
  "CBDT", "CBLC", "COLR", "CPAL", "SVG ", "sbix", "acnt", "avar",
  "bdat", "bloc", "bsln", "cvar", "fdsc", "feat", "fmtx", "fvar",
  "gvar", "hsty", "just", "lcar", "mort", "morx", "opbd", "prop",
  "trak", "Zapf", "Silf", "Glat", "Gloc", "Feat", "Sill",
];

function readWoff2Tables(buf) {
  if (buf.toString("ascii", 0, 4) !== "wOF2") {
    throw new Error(`${FONT_PATH}: not a WOFF2 font`);
  }
  const numTables = buf.readUInt16BE(12);
  const totalCompressedSize = buf.readUInt32BE(20);
  let off = 48; // WOFF2 header
  const readBase128 = () => {
    let value = 0;
    for (let i = 0; i < 5; i++) {
      const byte = buf[off++];
      value = (value << 7) | (byte & 0x7f);
      if (!(byte & 0x80)) return value;
    }
    throw new Error("WOFF2: invalid base128 length");
  };
  const directory = [];
  for (let i = 0; i < numTables; i++) {
    const flags = buf[off++];
    const tagIndex = flags & 0x3f;
    const transformVersion = flags >> 6;
    let tag;
    if (tagIndex === 63) {
      tag = buf.toString("ascii", off, off + 4);
      off += 4;
    } else {
      tag = WOFF2_TAGS[tagIndex];
    }
    const origLength = readBase128();
    // Only glyf/loca carry a transform; version 0 = transformed (a
    // transformLength follows), 3 = stored as-is. Other tables are raw.
    const streamLength =
      (tag === "glyf" || tag === "loca") && transformVersion === 0
        ? readBase128()
        : origLength;
    directory.push({ tag, origLength, streamLength });
  }
  const stream = brotliDecompressSync(
    buf.subarray(off, off + totalCompressedSize),
  );
  const tables = new Map();
  let pos = 0;
  for (const { tag, streamLength } of directory) {
    tables.set(tag, stream.subarray(pos, pos + streamLength));
    pos += streamLength;
  }
  if (pos !== stream.length) {
    throw new Error(
      `WOFF2: table directory sums to ${pos} bytes, stream is ${stream.length}`,
    );
  }
  return tables;
}

// ---------------------------------------------------------------------------
// cmap: glyph id -> character (only the ligature component characters matter)
// ---------------------------------------------------------------------------

function glyphChars(cmap) {
  const numTables = cmap.readUInt16BE(2);
  let best = null;
  for (let i = 0; i < numTables; i++) {
    const offset = cmap.readUInt32BE(4 + i * 8 + 4);
    const format = cmap.readUInt16BE(offset);
    if (format === 12 || format === 4) {
      if (!best || format > best.format) best = { offset, format };
    }
  }
  if (!best) throw new Error("cmap: no format 4/12 subtable");
  const { offset, format } = best;
  const chars = new Map(); // glyphId -> char, lowercase preferred
  const record = (codepoint, glyphId) => {
    if (!glyphId) return;
    const ch = String.fromCodePoint(codepoint);
    if (!/^[a-z0-9_ ]$/i.test(ch)) return;
    const lower = ch.toLowerCase();
    if (!chars.has(glyphId) || ch === lower) chars.set(glyphId, lower);
  };
  if (format === 12) {
    const nGroups = cmap.readUInt32BE(offset + 12);
    for (let i = 0; i < nGroups; i++) {
      const rec = offset + 16 + i * 12;
      const start = cmap.readUInt32BE(rec);
      const end = cmap.readUInt32BE(rec + 4);
      const startGlyph = cmap.readUInt32BE(rec + 8);
      for (let cp = start; cp <= end && cp < 0x80; cp++) {
        record(cp, startGlyph + (cp - start));
      }
    }
  } else {
    const segCount = cmap.readUInt16BE(offset + 6) / 2;
    const endCodes = offset + 14;
    const startCodes = endCodes + 2 * segCount + 2;
    const idDeltas = startCodes + 2 * segCount;
    const idRangeOffsets = idDeltas + 2 * segCount;
    for (let s = 0; s < segCount; s++) {
      const end = cmap.readUInt16BE(endCodes + 2 * s);
      const start = cmap.readUInt16BE(startCodes + 2 * s);
      const delta = cmap.readInt16BE(idDeltas + 2 * s);
      const rangeOffset = cmap.readUInt16BE(idRangeOffsets + 2 * s);
      for (let cp = start; cp <= end && cp < 0x80; cp++) {
        let glyphId;
        if (rangeOffset === 0) {
          glyphId = (cp + delta) & 0xffff;
        } else {
          const glyphIndexOffset =
            idRangeOffsets + 2 * s + rangeOffset + 2 * (cp - start);
          glyphId = cmap.readUInt16BE(glyphIndexOffset);
          if (glyphId) glyphId = (glyphId + delta) & 0xffff;
        }
        record(cp, glyphId);
      }
    }
  }
  return chars;
}

// ---------------------------------------------------------------------------
// GSUB: ligature substitution names (e.g. "expand_more")
// ---------------------------------------------------------------------------

function coverageGlyphs(gsub, offset) {
  const format = gsub.readUInt16BE(offset);
  const glyphs = [];
  if (format === 1) {
    const count = gsub.readUInt16BE(offset + 2);
    for (let i = 0; i < count; i++) {
      glyphs.push(gsub.readUInt16BE(offset + 4 + 2 * i));
    }
  } else if (format === 2) {
    const count = gsub.readUInt16BE(offset + 2);
    for (let i = 0; i < count; i++) {
      const rec = offset + 4 + i * 6;
      const start = gsub.readUInt16BE(rec);
      const end = gsub.readUInt16BE(rec + 2);
      for (let g = start; g <= end; g++) glyphs.push(g);
    }
  }
  return glyphs;
}

function ligatureNames(gsub, chars) {
  const names = new Set();
  const lookupListOffset = gsub.readUInt16BE(8);
  if (!lookupListOffset) return names;
  const lookupCount = gsub.readUInt16BE(lookupListOffset);
  const collectLigatures = (subtableOffset) => {
    if (gsub.readUInt16BE(subtableOffset) !== 1) return; // format 1 only
    const coverage = coverageGlyphs(
      gsub,
      subtableOffset + gsub.readUInt16BE(subtableOffset + 2),
    );
    const setCount = gsub.readUInt16BE(subtableOffset + 4);
    for (let i = 0; i < setCount && i < coverage.length; i++) {
      const setOffset =
        subtableOffset + gsub.readUInt16BE(subtableOffset + 6 + 2 * i);
      const ligCount = gsub.readUInt16BE(setOffset);
      for (let j = 0; j < ligCount; j++) {
        const ligOffset = setOffset + gsub.readUInt16BE(setOffset + 2 + 2 * j);
        const componentCount = gsub.readUInt16BE(ligOffset + 2);
        const sequence = [coverage[i]];
        for (let k = 0; k < componentCount - 1; k++) {
          sequence.push(gsub.readUInt16BE(ligOffset + 4 + 2 * k));
        }
        if (sequence.every((g) => chars.has(g))) {
          names.add(sequence.map((g) => chars.get(g)).join(""));
        }
      }
    }
  };
  for (let i = 0; i < lookupCount; i++) {
    const lookupOffset =
      lookupListOffset + gsub.readUInt16BE(lookupListOffset + 2 + 2 * i);
    const lookupType = gsub.readUInt16BE(lookupOffset);
    const subtableCount = gsub.readUInt16BE(lookupOffset + 4);
    for (let j = 0; j < subtableCount; j++) {
      const subtableOffset =
        lookupOffset + gsub.readUInt16BE(lookupOffset + 6 + 2 * j);
      if (lookupType === 4) {
        collectLigatures(subtableOffset);
      } else if (lookupType === 7) {
        // Extension substitution wrapping a ligature subtable.
        if (gsub.readUInt16BE(subtableOffset + 2) === 4) {
          collectLigatures(
            subtableOffset + gsub.readUInt32BE(subtableOffset + 4),
          );
        }
      }
    }
  }
  return names;
}

// ---------------------------------------------------------------------------
// Source scan
// ---------------------------------------------------------------------------

function* walk(target) {
  const stat = statSync(target);
  if (stat.isFile()) {
    yield target;
    return;
  }
  for (const entry of readdirSync(target, { withFileTypes: true })) {
    const full = path.join(target, entry.name);
    if (entry.isDirectory()) yield* walk(full);
    else if (SCAN_EXTS.has(path.extname(entry.name))) yield full;
  }
}

/**
 * Index just past the `>` closing the opening tag that contains `from`,
 * or -1 when the class is not inside a JSX opening tag (e.g. a class-name
 * variable — its icon values are collected at their definition site).
 * Scanning starts at the tag's `<` so quote state is known; starting
 * mid-attribute would mistake the closing quote for an opening one.
 */
function openingTagEnd(text, from) {
  const tagStart = text.lastIndexOf("<", from);
  if (tagStart < 0 || !/[A-Za-z]/.test(text[tagStart + 1] ?? "")) return -1;
  let braceDepth = 0;
  let quote = null;
  for (let i = tagStart; i < text.length; i++) {
    // The class must sit inside a quoted attribute of this tag: reaching
    // it unquoted, or past the tag's closing `>`, means it is not one.
    // (`>` inside {…} handlers/comparisons before the class is fine.)
    if (i === from && !quote) return -1;
    const ch = text[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = null;
    } else if (ch === '"' || ch === "'" || ch === "`") {
      quote = ch;
    } else if (ch === "{") {
      braceDepth++;
    } else if (ch === "}") {
      braceDepth = Math.max(0, braceDepth - 1);
    } else if (ch === ">" && braceDepth === 0) {
      return i > from ? i + 1 : -1;
    }
  }
  return text.length;
}

function collectUsedIcons(files) {
  const used = new Map(); // name -> [{file, line, kind}]
  const add = (name, file, text, index, kind) => {
    if (!ICON_NAME.test(name)) return;
    const line = text.slice(0, index).split("\n").length;
    if (!used.has(name)) used.set(name, []);
    used.get(name).push({ file, line, kind });
  };
  // String literals in value position of a ternary / logical expression,
  // plus a lone {"name"} — never comparison operands.
  const branchStrings = (expr) => {
    const names = [];
    for (const m of expr.matchAll(/(?:[?:]|&&|\|\|)\s*"([a-z][a-z0-9_]*)"/g)) {
      names.push(m[1]);
    }
    const lone = expr.match(/^\{\s*"([a-z][a-z0-9_]*)"\s*\}$/);
    if (lone) names.push(lone[1]);
    return names;
  };

  for (const file of files) {
    const text = readFileSync(file, "utf8");
    const rel = path.relative(WEB_ROOT, file);

    // Ligature text / branches inside material-symbols elements.
    for (const m of text.matchAll(/material-symbols-outlined/g)) {
      const childStart = openingTagEnd(text, m.index);
      if (childStart < 0) continue;
      const childEnd = text.indexOf("</", childStart);
      if (childEnd < 0) continue;
      const child = text.slice(childStart, childEnd);
      const bare = child.trim();
      if (ICON_NAME.test(bare)) {
        add(bare, rel, text, m.index, "icon element text");
      } else {
        for (const name of branchStrings(child)) {
          add(name, rel, text, m.index, "icon element branch");
        }
      }
    }

    // icon="…" / icon: "…" / icon = "…" (and iconRight), incl. branches.
    for (const m of text.matchAll(
      /\b(?:icon|iconRight)\s*[:=]\s*(\{[^{}]*\}|"[^"]*"|'[^']*'|[^,}\n]+)/g,
    )) {
      const expr = m[1].trim();
      const direct = expr.match(/^"([a-z][a-z0-9_]*)"$/);
      if (direct) {
        add(direct[1], rel, text, m.index, "icon value");
      } else {
        for (const name of branchStrings(expr)) {
          add(name, rel, text, m.index, "icon branch");
        }
      }
    }
  }
  return used;
}

// ---------------------------------------------------------------------------

function main() {
  const tables = readWoff2Tables(readFileSync(FONT_PATH));
  const subset = ligatureNames(tables.get("GSUB"), glyphChars(tables.get("cmap")));
  if (subset.size === 0) {
    console.error("check-icon-subset: no ligatures decoded from subset font");
    process.exit(1);
  }

  const roots = process.argv.slice(2);
  const targets = roots.length
    ? roots.map((r) => path.resolve(r))
    : [path.join(WEB_ROOT, "src")];
  const files = targets.flatMap((t) => [...walk(t)]);
  const used = collectUsedIcons(files);
  const refs = [...used.values()].reduce((n, v) => n + v.length, 0);

  const missing = [...used.entries()].filter(([name]) => !subset.has(name));
  if (missing.length > 0) {
    console.error(
      `check-icon-subset: ${missing.length} icon(s) used in source are not ` +
        `in the subset font and would render as literal text:`,
    );
    for (const [name, sites] of missing.sort()) {
      for (const site of sites) {
        console.error(`  ${name}  ${site.file}:${site.line} (${site.kind})`);
      }
    }
    console.error(
      "Fix: re-run `python3 web/scripts/subset-material-symbols.py` if the " +
        "icon exists upstream, or use an icon already in the subset.",
    );
    process.exit(1);
  }
  console.log(
    `check-icon-subset: ok — ${used.size} distinct icons (${refs} references) ` +
      `all present in subset (${subset.size} ligatures)`,
  );
}

main();
