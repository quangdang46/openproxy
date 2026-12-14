/**
 * i18n completeness guard (round 23): every locale file must carry every
 * core key (web/scripts/i18n-core-keys.json), explicit translate("...")
 * literals must be core keys, and the formerly extended-tier locales
 * (fa/km/th/pt-BR/zh-CN) must not silently lose keys (ratchet baseline in
 * web/scripts/check-i18n.mjs). Since round 40 core is the full union and
 * every locale is complete — see check-i18n.mjs header.
 * Round 27 promoted the 45 highest-frequency extended strings to core
 * (214 -> 259 keys, translated in all 29 core-only locales), round
 * 28 the next 61 (259 -> 320), round 29 the next 80 (320 -> 400),
 * round 30 the next 80 (400 -> 480), round 31 the next 80
 * (480 -> 560), round 32 the next 80 (560 -> 640), round 33
 * the next 80 (640 -> 720), round 34 the next 80 (720 -> 800),
 * round 35 the next 80 (800 -> 880), round 36 the next 80
 * (880 -> 960), round 37 the next 80 (960 -> 1040), round 38 the
 * next 80 (1040 -> 1120), round 39 the next 80 (1120 -> 1200) and
 * round 40 the final 117 (1200 -> 1317, core = full union) and
 * round 42 the 226 static JSX attribute literals (1317 -> 1543,
 * translated in all 34 locales; check-i18n now also requires every
 * static placeholder/title/aria-label/aria-description/alt/label
 * literal to be a core key) and round 43 the 105 static
 * label:/title: object-prop literals (1543 -> 1648, translated in
 * all 34 locales; check-i18n now also requires every static
 * object-prop literal to be a core key);
 * the floor
 * assertions below pin that
 * count so a baseline edit cannot reopen it.
 *
 * The planted-deletion tests copy the literal files to a temp dir and
 * remove keys there, proving the check actually fails on a missing core
 * key and on a missing extended key, without touching the real tree.
 *
 * Run with: node --test web/tests/i18n.test.ts
 * (or `pnpm check:i18n` in web/ for the human-readable table).
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
// @ts-expect-error plain .mjs guard script, no type declarations
import { checkI18n } from "../scripts/check-i18n.mjs";

const WEB = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const LITERALS = path.join(WEB, "public", "i18n", "literals");

function withPlantedDeletion(
  locale: string,
  key: string,
  fn: (literalsDir: string) => void,
) {
  const dir = mkdtempSync(path.join(tmpdir(), "openproxy-i18n-"));
  try {
    cpSync(LITERALS, dir, { recursive: true });
    const file = path.join(dir, `${locale}.json`);
    const obj = JSON.parse(readFileSync(file, "utf8"));
    assert.ok(key in obj, `planted key ${JSON.stringify(key)} must exist in ${locale}.json`);
    delete obj[key];
    writeFileSync(file, JSON.stringify(obj, null, 1));
    fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("real tree: core complete in every locale, extended ratchet unchanged", () => {
  const { errors, stats } = checkI18n();
  assert.deepEqual(errors, []);
  assert.equal(stats.locales, 35); // incl. en (identity, no file)
  assert.equal(stats.files, 34);
  assert.ok(stats.coreKeys >= 1648, `core keys: ${stats.coreKeys}`);
  assert.ok(
    stats.attributeLiterals >= 400,
    `attribute literals: ${stats.attributeLiterals}`,
  );
  assert.ok(
    stats.objectPropLiterals >= 230,
    `object-prop literals: ${stats.objectPropLiterals}`,
  );
  assert.equal(stats.unionKeys, stats.coreKeys); // round 40: core = full union
  for (const [locale, s] of Object.entries<any>(stats.perLocale)) {
    assert.equal(s.coreMissing, 0, `${locale} missing core keys`);
    assert.ok(s.keys >= stats.coreKeys, `${locale} has fewer keys than core`);
  }
  // Round 25: pt-BR carries the full union (core + extended); round 26
  // filled fa/km/th/zh-CN to the full union too. The ratchet baseline
  // pins all 5 at 0 missing, asserted here explicitly so a baseline
  // edit cannot silently reopen the gap.
  for (const locale of ["fa", "km", "th", "pt-BR", "zh-CN"]) {
    assert.equal(stats.perLocale[locale].missingVsUnion, 0, locale);
    assert.equal(stats.perLocale[locale].keys, stats.unionKeys, locale);
  }
  // Rounds 27-43: the 29 formerly core-only locales now carry the full
  // 1648-key core (214 + 45 + 61 + 80 + 80 + 80 + 80 + 80 + 80 + 80 + 80
  // + 80 + 80 + 80 + 117 promoted next-tier strings + 226 round-42
  // attribute literals + 105 round-43 object-prop literals), so each
  // misses 0
  // keys vs the union.
  const extended = new Set(["fa", "km", "th", "pt-BR", "zh-CN"]);
  const coreOnly = Object.entries<any>(stats.perLocale).filter(
    ([locale]) => !extended.has(locale),
  );
  assert.equal(coreOnly.length, 29);
  for (const [locale, s] of coreOnly) {
    assert.ok(s.keys >= 1648, `${locale} keys: ${s.keys}`);
    assert.equal(
      s.missingVsUnion,
      0,
      `${locale} missing vs union: ${s.missingVsUnion}`,
    );
  }
});

test("planted missing core key fails, naming locale and key", () => {
  withPlantedDeletion("de", "Login via Browser", (literalsDir) => {
    const { errors } = checkI18n({ literalsDir });
    assert.ok(
      errors.some(
        (e: string) => e.includes("de.json") && e.includes('"Login via Browser"'),
      ),
      `expected a de.json core-missing error, got: ${errors.join("; ")}`,
    );
  });
});

test("planted missing extended key fails the ratchet", () => {
  // "Headroom" is a core key (promoted in round 40) carried by th;
  // deleting it from th only must trip the extended-tier baseline
  // (and the core-completeness check).
  withPlantedDeletion("th", "Headroom", (literalsDir) => {
    const { errors } = checkI18n({ literalsDir });
    assert.ok(
      errors.some((e: string) => e.includes("th.json") && e.includes("extended")),
      `expected a th.json extended-ratchet error, got: ${errors.join("; ")}`,
    );
  });
});

test("planted duplicate raw key fails (JSON.parse alone would hide it)", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "openproxy-i18n-"));
  try {
    cpSync(LITERALS, dir, { recursive: true });
    const file = path.join(dir, "vi.json");
    const raw = readFileSync(file, "utf8");
    writeFileSync(file, raw.replace('"Cancel":', '"Cancel": "Hủy",\n "Cancel":'));
    const { errors } = checkI18n({ literalsDir: dir });
    assert.ok(
      errors.some((e: string) => e.includes("vi.json") && e.includes("duplicate")),
      `expected a vi.json duplicate-key error, got: ${errors.join("; ")}`,
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
