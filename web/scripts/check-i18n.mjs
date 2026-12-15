#!/usr/bin/env node
/**
 * check-i18n.mjs — locale completeness guard for the literal-key i18n system.
 *
 * How i18n works here (web/src/i18n/runtime.ts): the English source string is
 * the key. `en` has no file (identity). Every other locale in
 * web/src/i18n/config.ts LOCALES loads web/public/i18n/literals/<locale>.json
 * (flat {english: translation}); a missing key falls back to the English
 * literal (`translationMap[trimmed] || text`), so gaps degrade to English
 * rather than blank/crash — but they are still gaps.
 *
 * Two tiers historically, because coverage was uneven (round 23 audit);
 * since round 40 the extended tier is empty (see below):
 *   CORE (web/scripts/i18n-core-keys.json, 1648 keys): required in EVERY
 *     locale file. This is the original 198-key set every locale shipped
 *     with, plus the 16 strings passed to translate() explicitly in
 *     WebLoginButton.tsx (incl. its STAGES labels), which previously existed
 *     in no locale at all, plus the 45 next-tier strings promoted in
 *     round 27: every extended key with >= 6 exact quoted/JSX-text
 *     occurrences in web/src, skipping code/proper/technical tokens that
 *     are not UI copy (dark/import/system/export/light/apiKey/OAuth/OIDC/
 *     GitHub/24h) and the loanword "Tokens", which would be an English
 *     copy in most locales. The 45 were translated into all 29 core-only
 *     locales (214 -> 259 keys each; the 5 extended locales already
 *     carried them, so the union is unchanged). No value is an English
 *     placeholder copy; the only identical-to-English values among the
 *     45 are genuine cognates whose correct spelling coincides with
 *     English (Model in cs/da/id/nl/pl/ro/tr, Region in de/no/pl/sv,
 *     Valid in id). Round 28 promoted the next tier the same way: the
 *     61 highest-frequency remaining extended strings (5, 4, then 3 exact
 *     quoted/JSX-text occurrences in web/src), again skipping
 *     code/proper/technical tokens (openid profile email/N/A/7D/30D)
 *     and the loanword-only Proxy/Prompt/Cookie, which would be English
 *     copies in most locales. They were translated into all 29
 *     core-only locales (259 -> 320 keys each; union unchanged). The
 *     only identical-to-English values among the 61 are genuine
 *     cognates/established loanwords (Tunnel in da/de/fr/it/nl/no/sv/tl,
 *     Test in cs/da/no incl. da "Test model", Stop/Input in da, Input
 *     in it/tl, Menu in da/fr/id/it/nl/pl/pt-PT/tl/vi, Prefix in ro/sv).
 *     Round 29 promoted the next 80 the same way: every remaining
 *     eligible 3-occurrence string (22, skipping the proper/placeholder
 *     Kimi, macOS / Linux / Windows:, sk-...) plus the 58
 *     highest-value 2-occurrence UI strings (account/connection/model/
 *     pricing/overview/history surfaces), skipping proper/technical/
 *     fragment tokens at that tier (Caveman/RTK/60D/AWS/Claude/MCP/
 *     OpenRouter/Voyage AI, hostnames, example model IDs, or just/Under/
 *     Sticky:). They were translated into all 29 core-only locales
 *     (320 -> 400 keys each; union unchanged). The only
 *     identical-to-English values among the 80 are the technical
 *     endpoint-type name Responses API (28 locales; ar translates it,
 *     as fa/pt-BR/zh-CN already did) and genuine cognates/loanwords
 *     (Format in da/de/fr/no/pl/ro/sv/tl, Account in it/nl/tl,
 *     Deploy in id). Round 30 promoted the next 80 the same way: the
 *     remaining eligible 3-occurrence string (Open menu, added by the
 *     round 29 aria work), every eligible 2-occurrence UI string (45,
 *     skipping proper/technical/fragment tokens at that tier:
 *     (Caveman)/(RTK)/(via inference test)/60D/AWS/Claude/MCP/
 *     OpenRouter/Voyage AI, hostnames, example model IDs, All rates
 *     are in/dollars per million tokens/git/grep/ls/tree/logs .../
 *     or just/Sticky:/Under) plus the 34 highest-value 1-occurrence
 *     UI strings (provider/connection/combo/password/profile/request
 *     surfaces, incl. Close menu pairing Open menu). They were
 *     translated into all 29 core-only locales (400 -> 480 keys each;
 *     union unchanged). The only identical-to-English values among
 *     the 80 are genuine cognates/established loanwords (Chat in
 *     cs/da/de/es/it/nl/no/ro/tl, Email in el/id/it/tl/vi, Output in
 *     da/id/tl, Fallback in de/it/tl, Send in da/no, Password in
 *     it/tl, Messages in fr). Round 31 promoted the next 80 the same
 *     way: no eligible 2+-occurrence strings remained (only the
 *     proper/technical/fragment tokens skipped in earlier rounds), so
 *     the 80 highest-value 1-occurrence UI strings were promoted
 *     (API-key/provider/account/auth/password/pricing/usage surfaces,
 *     in alphabetical order). They were translated into all 29
 *     core-only locales (480 -> 560 keys each; union unchanged).
 *     No value among the 80 is identical to English; technical terms
 *     (API/CLI/DNS/JSON/PKCE/URL/OpenAI) are kept inside otherwise
 *     translated strings. Round 32 promoted the next 80 the same
 *     way: the only 2+-occurrence strings left are still the
 *     proper/technical/fragment tokens skipped in earlier rounds
 *     (dark/import/system/light/apiKey/OAuth/OIDC/GitHub/Tokens/
 *     Proxy/Prompt/Cookie/Kimi/N/A/24h/7D/30D/60D/AWS Builder ID/
 *     Claude/OpenRouter/Voyage AI/Sticky:/macOS / Linux / Windows:/
 *     openid profile email/sk-.../hostnames/example model IDs), so
 *     the 80 highest-value remaining 1-occurrence UI strings were
 *     promoted (account/provider/pricing/proxy-pool/key/request/
 *     status surfaces, in alphabetical order), skipping proper-name,
 *     long-sentence and fragment strings at that tier. They were
 *     translated into all 29 core-only locales (560 -> 640 keys
 *     each; union unchanged). The only identical-to-English values
 *     among the 80 are genuine cognates/established loanwords
 *     (Status: in da/de/id/nl/no/pl/sv/tl, Desktop in de/id/it/ro/tl,
 *     Local in es/fr/pt-PT/ro, Action/Images in fr). Round 33 promoted
 *     the next 80 the same way: the only 2+-occurrence strings left are
 *     still the proper/technical/fragment tokens skipped in earlier
 *     rounds, so the 80 highest-value remaining 1-occurrence UI strings
 *     were promoted (account/token/provider/pricing/proxy-pool/quota/
 *     usage/chat surfaces, in alphabetical order), skipping proper-name,
 *     long-sentence and fragment strings at that tier. They were
 *     translated into all 29 core-only locales (640 -> 720 keys
 *     each; union unchanged). The only identical-to-English values
 *     among the 80 are genuine cognates/established loanwords
 *     (Dimensions in fr, Fusion in da/de/fr/sv, Input:/Output: in
 *     da/id/it/tl, Model: in cs/da/id/nl/pl/ro/tr, Original in
 *     da/de/es/fr/no/pt-PT/ro/sv, Provider: in it/nl/tl, Terminal in
 *     da/de/es/fr/id/nl/no/pl/pt-PT/ro/sv/tl/tr, Video in
 *     cs/da/de/es/fi/id/it/nl/no/ro/sv/tl/tr/vi). Round 34 promoted
 *     the next 80 the same way: the only 2+-occurrence strings left are
 *     still the proper/technical/fragment tokens skipped in earlier
 *     rounds, so the 80 highest-value remaining 1-occurrence UI strings
 *     were promoted (account/token/provider/pricing/proxy/quota/usage/
 *     auth surfaces, in alphabetical order), skipping proper-name,
 *     long-sentence and fragment strings at that tier. They were
 *     translated into all 29 core-only locales (720 -> 800 keys
 *     each; union unchanged). The only identical-to-English values
 *     among the 80 are genuine cognates/established loanwords
 *     (Dashboard: in de/nl/tl, Total: in es/id/pt-PT/ro, Timestamp:
 *     in it/tl, Tools in nl, Start DNS in da/no, Stop DNS in da,
 *     Test proxy in da/no). Round 35 promoted
 *     the next 80 the same way: the only 2+-occurrence strings left are
 *     still the proper/technical/fragment tokens skipped in earlier
 *     rounds, so the 80 highest-value remaining 1-occurrence UI strings
 *     were promoted (account/token/provider/pricing/proxy/quota/usage/
 *     auth surfaces, in alphabetical order), skipping proper-name,
 *     long-sentence and fragment strings at that tier. They were
 *     translated into all 29 core-only locales (800 -> 880 keys
 *     each; union unchanged). The only identical-to-English values
 *     among the 80 are genuine cognates/established loanwords and
 *     technical labels (ID: in cs/da/de/es/id/it/ja/ko/nl/no/pl/
 *     pt-PT/ro/ru/sv/tl/uk/vi/zh-TW, SSE URL in bn/hi/hu/ja/ko/ur/
 *     zh-TW, Open source in da/fr/it/nl/tl, Legal in es/pt-PT/ro/tl,
 *     Start MITM in da/no, Mask (URL) in sv/tl, Product/Tools:/Uptime
 *     in nl, Text-to-Speech/Uptime in tl). Round 36 promoted
 *     the next 80 the same way: the only 2+-occurrence strings left are
 *     still the proper/technical/fragment tokens skipped in earlier
 *     rounds, so the 80 highest-value remaining 1-occurrence UI strings
 *     were promoted (provider/pricing/proxy/relay/token/auth surfaces,
 *     in alphabetical order), skipping proper-name, long-sentence and
 *     fragment strings at that tier. They were translated into all 29
 *     core-only locales (880 -> 960 keys each; union unchanged). The
 *     only identical-to-English values among the 80 are genuine
 *     cognates (Detail in de/id/nl, Start Headroom in da/no, Stop
 *     Headroom in da). Round 37 promoted
 *     the next 80 the same way: the only 2+-occurrence strings left are
 *     still the proper/technical/fragment tokens skipped in earlier
 *     rounds, so the 80 highest-value remaining 1-occurrence UI strings
 *     were promoted (CLI-tool checking, provider-category, relay-deploy,
 *     cookie/OIDC-auth and pricing surfaces, in alphabetical order),
 *     skipping proper-name, long-sentence and fragment strings at that
 *     tier. They were translated into all 29 core-only locales
 *     (960 -> 1040 keys each; union unchanged). The only
 *     identical-to-English values among the 80 are genuine
 *     cognates/established loanwords (Start in da/no/pl/ro, Pool: in
 *     de/id/it/nl/pt-PT/sv/tl, Domain: in de/id/tl, Configuration in
 *     fr, Label in id/nl, Filters/Runtime in nl). Round 38 promoted
 *     the next 80 the same way: the only 2+-occurrence strings left are
 *     still the proper/technical/fragment tokens skipped in earlier
 *     rounds, so the 80 highest-value remaining 1-occurrence UI strings
 *     were promoted (CLI-tool manual-configuration/not-detected/
 *     assistant descriptions, request-flow, security/OIDC, PXPIPE and
 *     pricing-token surfaces, in alphabetical order), skipping
 *     proper-name, long-sentence and fragment strings at that tier.
 *     They were translated into all 29 core-only locales
 *     (1040 -> 1120 keys each; union unchanged). The only
 *     identical-to-English values among the 80 are genuine cognates
 *     (General in es/ro, Notifications in fr). Round 39 promoted
 *     the next 80 the same way: the only 2+-occurrence strings left are
 *     still the proper/technical/fragment tokens skipped in earlier
 *     rounds, so the 80 highest-value remaining translatable UI strings
 *     were promoted (landing, relay-deploy, provider, pricing and chat
 *     surfaces plus their short companion fragments, in alphabetical
 *     order), skipping proper-name and technical-token strings at that
 *     tier. They were translated into all 29 core-only locales
 *     (1120 -> 1200 keys each; union unchanged). No value among the 80
 *     is identical to English; proper names and technical terms
 *     (Cloudflare/Vercel/Deno/Cursor/Kiro/API/JSON/URL) are kept inside
 *     otherwise translated strings. Round 40 promoted the final 117
 *     extended keys the same way, so core is now the full union: they
 *     were translated into all 29 core-only locales (1200 -> 1317 keys
 *     each) and every locale carries 1317/1317. The only
 *     identical-to-English values among the 117 are the 48 proper-name/
 *     brand/identifier/format strings kept identical in every locale
 *     (provider/product names, hostnames, URLs, apiKey/name|apiKey/
 *     openid profile email/sk-.../no_proxy:/TTFT:/API/MCP/OIDC/PATH and
 *     similar) plus genuine cognates/established loanwords/units
 *     (Cookie in 19 locales, Windows: in 25, Proxy in 17, Prompt in
 *     16, s)/s... in 13, Tokens in 9, ms / Total in 7, system in
 *     da/de/no/pl/sv, AWS IAM Identity Center in da/de/no/sv, Under in
 *     da/no/sv, In in nl/sv). Round 42 promoted the attribute tier:
 *     round 41 taught the runtime to translate placeholder/title/
 *     aria-label/aria-description/alt/label attributes, but 226 static
 *     JSX attribute literals in web/src were still missing from the
 *     map and fell back to English (189 excluding label=, 37 label-only;
 *     no 184-item audit list exists in the repo, so the full scanned
 *     set was promoted). All 226 were added to core and translated
 *     into all 34 locales (1317 -> 1543 keys each); 51 are
 *     example/technical strings kept identical everywhere (URLs,
 *     token/model-ID examples, hostnames, provider/model-id and
 *     similar), the other 175 are real translations (identical values
 *     beyond the 51 are cognates/loanwords, e.g. API key in id/tl).
 *     The attribute scan below now requires every static JSX
 *     attribute literal to be a core key, like explicit translate().
 *     Round 43 promoted the object-prop tier the same way: 105 static
 *     label:/title: string literals in web/src object constants
 *     (option lists, nav/header titles, confirm-modal titles, feature
 *     labels) were still missing from the map and fell back to English
 *     when rendered as text. All 105 were added to core and translated
 *     into all 34 locales (1543 -> 1648 keys each); 19 are
 *     unit/proper/technical strings kept identical everywhere (1D/200K/
 *     300K/30d/500K/700K/7d/90D, Browser MCP, Exa, JSON (Base64),
 *     Lite, n, STT, System One, Tavily, Ultra, 文 Lite, 文 Ultra),
 *     the other 86 are real translations (identical values beyond the
 *     19 are cognates/loanwords, e.g. Audio/Codec/Monitor/Vision).
 *     The object-prop scan below now requires every static
 *     label:/title: literal to be a core key, like attributes.
 *     CORE_KEY_FLOOR below ratchets the core count so
 *     deleting a core key from the manifest and every file still fails.
 *     Deleting/renaming a core key anywhere fails.
 *   EXTENDED: none remain after round 40 — core is the full union of
 *     all files and every locale is complete, so nothing falls back to
 *     English. Historically the extended tier was the keys beyond core
 *     carried only by fa/km/th/zh-CN/pt-BR.
 *     Round 25 stale sweep: 272 extended keys that appear nowhere in
 *     web/src, crates/, docs/, scripts/, tests/ or .agents/ (verbatim,
 *     whitespace/escape-normalized) and cannot be produced by a JS
 *     template literal or Rust format string were removed from every
 *     locale — pre-rename 9Router wording, old landing-page copy, and
 *     superseded phrasings whose current wording is a different key.
 *     13 template-produced keys were kept (e.g. `Manage your ${label}
 *     providers`, `Remove [${extra}] and its packages?`). pt-BR was
 *     then filled to the full union (missing 0); round 26 filled the
 *     remaining fa/km/th (92 each) and zh-CN (83) gaps, so all 5
 *     extended locales now carry the full union (missing 0).
 *     For the 5 formerly-extended locales a ratchet baseline below pins the exact
 *     set of extended keys each is still missing (count + hash of the
 *     sorted missing keys): any NEW missing key fails, and filling keys
 *     fails until the baseline is lowered in the same change, so coverage
 *     can only move in the open. Adding a brand-new key to any single
 *     locale grows the union and trips the ratchet for the extended
 *     locales — decide then whether it is core (add to the manifest +
 *     translate everywhere), extended (translate in the 5 / update the
 *     baseline), or not a UI string at all.
 *
 * Also checked: LOCALES <-> literal files <-> LOCALE_FLAGS agreement,
 * normalizeLocale() branches, valid flat string->string JSON, no duplicate
 * raw keys (JSON.parse would silently drop them), no empty values, no
 * keys with leading/trailing whitespace (runtime trims before lookup, so
 * such keys are unreachable), every explicit translate("...") literal
 * in web/src must be a core key, every static JSX attribute literal
 * (placeholder/title/aria-label/aria-description/alt/label, round 42)
 * must be a core key, and every static object-prop literal
 * (label:/title: "..." in object constants, round 43) must be a core
 * key. Dynamic translate(variable) call sites
 * cannot be scanned; their strings must be added to core by hand (as the
 * WebLoginButton STAGES labels were).
 *
 * Identical-to-English values are reported, not failed: proper nouns and
 * technical terms (MITM, OK, provider names, URLs) legitimately stay
 * identical in many locales.
 *
 * Run: `node scripts/check-i18n.mjs` (from web/, or anywhere — paths
 * resolve relative to this file), `pnpm check:i18n`, or via the web unit
 * tests (web/tests/i18n.test.ts, which also proves planted deletions fail).
 *
 * Node built-ins only; no dependencies.
 */

import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const WEB_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Ratchet floor for the core manifest: 214 keys through round 26, raised
 * to 259 in round 27, to 320 in round 28, to 400 in round 29, to
 * 480 in round 30, to 560 in round 31, to 640 in round 32, to
 * 720 in round 33, to 800 in round 34, to 880 in round 35, to 960 in
 * round 36, to 1040 in round 37, to 1120 in round 38, to 1200 in
 * round 39, to 1317 in round 40 when the
 * 45 + 61 + 80 + 80 + 80 + 80 + 80 + 80 + 80 + 80 + 80 + 80 + 80 + 117
 * next-tier strings were promoted to core and translated into the 29
 * core-only locales (core is now the full union), to 1543 in
 * round 42 when the 226 static JSX attribute literals were promoted
 * and translated into all 34 locales, and to 1648 in round 43 when
 * the 105 static label:/title: object-prop literals were promoted
 * and translated into all 34 locales, and to 1663 in round 44 when
 * the 15 composed Monaco skip-link/editor-label strings
 * (`Skip past {step} editor`, `{step} editor`, `Skip past editor`)
 * were promoted and translated into all 34 locales, and to 1754 in
 * round 45 when the 91 JSX-text baseline literals from
 * ProfilePageClient/CombosPageClient/DbBackupsPageClient were promoted
 * and translated into all 34 locales, and to 1847 in round 45 when
 * the 93 JSX-text baseline literals from XiaomiMimoAuthModal/
 * PayloadRules/ProxyPools/AddApiKeyModal/ProviderDetail/Providers
 * were promoted and translated into all 34 locales, and to 1937 in
 * round 46 when the 90 JSX-text baseline literals from
 * Compression/ProviderLimits/MediaProvidersKindId/CompressionStats/
 * UsageAnalyticsGrid/Cowork/Hermes/AutoPingSchedule/SmartPolicy/
 * CacheStats/Endpoint were promoted and translated into all 34 locales.
 * (Rounds 46-47 raised it further to 2228; round 48 raises it to
 * 2341 when the 4 concat-residual sites' fragment/full strings,
 * the 11 Astro-residual literals, and all 90 branch-residual
 * literals were promoted and translated into all 34 locales, and
 * its template restructuring took it to 2444. Round 49 raises it
 * to 2494 when the 55 imperative-residual literals/patterns were
 * promoted: 27 static literals plus 23 new translate() fragment
 * keys, translated into all 34 locales, and to 2548 when the
 * 47 template-residual patterns were restructured into
 * full-sentence placeholder keys (+54 keys incl. plural/variant
 * splits and two companion literals), translated into all 34
 * locales.)
 * Raise it in the same
 * change that promotes more keys; never lower it to make a deletion pass.
 */
// Round 49 static batch 1 adds 100 (first 100 static-baseline
// entries promoted and translated into all 34 locales); static
// batch 2 adds the next 100 likewise. Round 50 adds the final
// 91 static-baseline entries likewise (static baseline now 0).
// Round 51 adds the 39 position-baseline entries likewise (35
// static literals plus 4 placeholder keys for the composed
// patterns; position baseline now 0). Round 52 adds the final
// word/call residual entries: the 2 word literals (Expired,
// Now) and 15 of the 16 call entries as new core keys (12
// static literals plus 3 placeholder keys for the composed
// patterns), translated into all 34 locales; the 16th call
// pattern (`{…} mock mode`) restructured onto the already-core
// "enable mock mode"/"disable mock mode" branch literals, so
// it adds no key. Word/call baselines now 0. The TTS sample
// sentence and the embedding pangram are identical-by-design
// in every locale (sample input text, not UI copy).
// Round 55 adds 22 keys from the unscanned-tier audit (see
// check-i18n-residual.mjs header): 5 lowercase label/format-
// helper word literals (queued/testing/success/never/limits),
// the composed "{0} limits" placeholder key plus its 4 limit
// names (session/weekly/Opus weekly/Sonnet weekly), 3 badge
// status literals wrapped in translate() (paused/expired/
// unavailable), and 9 nested generic-call literals (Default
// Key, Failed to fetch settings/quota, Test request failed,
// OpenAI/Anthropic Compatible, CommandCode CLI, Custom
// Embedding, probe failed), translated into all 34 locales.
export const CORE_KEY_FLOOR = 2917;

/**
 * Ratchet baseline: extended keys each extended locale is still missing
 * vs the union of all locale files, as of round 26 (fa/km/th/zh-CN
 * filled to the full union, joining pt-BR from round 25). All 5
 * extended locales miss 0; since round 40 every locale misses 0 (core
 * is the full union, so the core check pins the other 29). Lower these
 * (count + hash printed
 * by a failing run) in the same change that fills keys — never raise
 * them to make a regression pass without translating or documenting why.
 */
export const EXTENDED_BASELINE = {
  fa: { missing: 0, hash: "e3b0c44298fc1c14" },
  km: { missing: 0, hash: "e3b0c44298fc1c14" },
  th: { missing: 0, hash: "e3b0c44298fc1c14" },
  "pt-BR": { missing: 0, hash: "e3b0c44298fc1c14" },
  "zh-CN": { missing: 0, hash: "e3b0c44298fc1c14" },
};

function missingHash(sortedMissing) {
  return createHash("sha256").update(sortedMissing.join("\n")).digest("hex").slice(0, 16);
}

/** Top-level keys of a flat JSON object, in raw order, duplicates kept. */
export function rawTopLevelKeys(raw) {
  const keys = [];
  let i = 0;
  const n = raw.length;
  const skipWs = () => { while (i < n && /\s/.test(raw[i])) i++; };
  const readString = () => {
    // raw[i] === '"'; returns the decoded string.
    let j = i + 1;
    while (j < n) {
      if (raw[j] === "\\") j += 2;
      else if (raw[j] === '"') break;
      else j++;
    }
    const decoded = JSON.parse(raw.slice(i, j + 1));
    i = j + 1;
    return decoded;
  };
  skipWs();
  if (raw[i] !== "{") return keys;
  i++;
  skipWs();
  if (raw[i] === "}") return keys;
  while (i < n) {
    skipWs();
    if (raw[i] !== '"') break;
    keys.push(readString());
    skipWs();
    if (raw[i] === ":") i++;
    skipWs();
    // Skip the value: string, or a primitive up to , or }.
    if (raw[i] === '"') readString();
    else while (i < n && raw[i] !== "," && raw[i] !== "}") i++;
    skipWs();
    if (raw[i] === ",") { i++; continue; }
    break;
  }
  return keys;
}

function parseLocales(configSrc, errors) {
  const m = configSrc.match(/export const LOCALES[^=]*=\s*\[([^\]]*)\]/);
  if (!m) {
    errors.push("config.ts: LOCALES array not found");
    return [];
  }
  return [...m[1].matchAll(/"([^"]+)"/g)].map((x) => x[1]);
}

function parseFlagLocales(flagsSrc, errors) {
  const m = flagsSrc.match(/LOCALE_FLAGS[^=]*=\s*\{([\s\S]*?)\n\};/);
  if (!m) {
    errors.push("locales.ts: LOCALE_FLAGS object not found");
    return [];
  }
  return [...m[1].matchAll(/^\s*(?:"([^"]+)"|([A-Za-z][\w-]*))\s*:/gm)].map(
    (x) => x[1] ?? x[2],
  );
}

function walkSrc(dir, out = []) {
  for (const entry of readdirSync(dir)) {
    const p = path.join(dir, entry);
    if (statSync(p).isDirectory()) walkSrc(p, out);
    else if (/\.(ts|tsx|astro)$/.test(entry)) out.push(p);
  }
  return out;
}

/** Explicit translate("...") / translate('...') literals under srcDir. */
export function explicitTranslateLiterals(srcDir) {
  const found = new Map(); // literal -> first file (relative)
  const re = /translate\(\s*(["'])((?:\\.|(?!\1)[\s\S])*?)\1/g;
  for (const file of walkSrc(srcDir)) {
    const src = readFileSync(file, "utf8");
    for (const m of src.matchAll(re)) {
      let literal;
      try {
        literal =
          m[1] === '"'
            ? JSON.parse(`"${m[2]}"`)
            : m[2].replace(/\\'/g, "'").replace(/\\\\/g, "\\");
      } catch {
        continue;
      }
      if (!found.has(literal)) found.set(literal, path.relative(srcDir, file));
    }
  }
  return found;
}

/**
 * Static JSX attribute literals (round 42) for the attributes the
 * runtime translates (web/src/i18n/trackedAttributes.ts):
 * placeholder/title/aria-label/aria-description/alt/label written as
 * attr="...", attr='...', attr={"..."}, attr={'...'} or attr={`...`}
 * (no interpolation). Dynamic values (attr={expr}, template literals
 * with ${...}) cannot be scanned; their strings must be added to core
 * by hand. Object props (label: "..." in constants) are not DOM
 * attributes; they are scanned separately by objectPropLiterals below.
 */
export function attributeLiterals(srcDir) {
  const found = new Map(); // literal -> first "attr in file"
  const attrs = ["placeholder", "title", "aria-label", "aria-description", "alt", "label"];
  for (const file of walkSrc(srcDir)) {
    const src = readFileSync(file, "utf8");
    for (const attr of attrs) {
      const patterns = [
        new RegExp(`\\b${attr}\\s*=\\s*"([^"]*)"`, "g"),
        new RegExp(`\\b${attr}\\s*=\\s*'([^']*)'`, "g"),
        new RegExp(`\\b${attr}\\s*=\\s*\\{\\s*"((?:\\\\.|[^"\\\\])*)"\\s*\\}`, "g"),
        new RegExp(`\\b${attr}\\s*=\\s*\\{\\s*'((?:\\\\.|[^'\\\\])*)'\\s*\\}`, "g"),
        new RegExp("\\b" + attr + "\\s*=\\s*\\{\\s*`([^`$]*)`\\s*\\}", "g"),
      ];
      for (const re of patterns) {
        for (const m of src.matchAll(re)) {
          let literal = m[1];
          try {
            literal = JSON.parse(`"${literal.replace(/"/g, '\\"')}"`);
          } catch {
            // keep the raw literal
          }
          if (!literal.trim()) continue;
          if (!found.has(literal))
            found.set(literal, `${attr}= in ${path.relative(srcDir, file)}`);
        }
      }
    }
  }
  return found;
}

/**
 * Static object-prop literals (round 43): label:/title: "...",
 * label:/title: '...' or label:/title: `...` (no interpolation) in
 * object constants — option lists, nav/header titles, confirm-modal
 * titles and feature labels that render as text, so the runtime
 * text-node translation can only reach them if they are in the map.
 * The lookbehind keeps aria-label:/data-label: and longer identifiers
 * ending in label/title out; quoted keys ("label": ...) are not
 * scanned (they only occur inside JSON example strings). Dynamic
 * values (label: expr, template literals with ${...}, ternaries)
 * cannot be scanned; their strings must be added to core by hand.
 */
export function objectPropLiterals(srcDir) {
  const found = new Map(); // literal -> first "prop: in file"
  const patterns = [
    /(?<![\w$-])(label|title)\s*:\s*"((?:\\.|[^"\\\n])*)"/g,
    /(?<![\w$-])(label|title)\s*:\s*'((?:\\.|[^'\\\n])*)'/g,
    /(?<![\w$-])(label|title)\s*:\s*`([^`$]*)`/g,
  ];
  for (const file of walkSrc(srcDir)) {
    const src = readFileSync(file, "utf8");
    for (const [i, re] of patterns.entries()) {
      for (const m of src.matchAll(re)) {
        let literal = m[2];
        try {
          literal =
            i === 0
              ? JSON.parse(`"${m[2]}"`)
              : m[2].replace(/\\'/g, "'").replace(/\\\\/g, "\\");
        } catch {
          // keep the raw literal
        }
        if (!literal.trim()) continue;
        if (!found.has(literal))
          found.set(literal, `${m[1]}: in ${path.relative(srcDir, file)}`);
      }
    }
  }
  return found;
}

/**
 * Run all checks. Paths default to the real tree; tests override
 * literalsDir (and keep the rest real) to prove planted deletions fail.
 * Returns { errors: string[], stats: {...} }.
 */
export function checkI18n({
  literalsDir = path.join(WEB_ROOT, "public", "i18n", "literals"),
  configPath = path.join(WEB_ROOT, "src", "i18n", "config.ts"),
  flagsPath = path.join(WEB_ROOT, "src", "shared", "constants", "locales.ts"),
  coreKeysPath = path.join(WEB_ROOT, "scripts", "i18n-core-keys.json"),
  srcDir = path.join(WEB_ROOT, "src"),
} = {}) {
  const errors = [];
  const configSrc = readFileSync(configPath, "utf8");
  const locales = parseLocales(configSrc, errors);
  const defaultLocale =
    configSrc.match(/DEFAULT_LOCALE\s*=\s*"([^"]+)"/)?.[1] ?? "en";
  const flagLocales = parseFlagLocales(readFileSync(flagsPath, "utf8"), errors);

  // LOCALES <-> flags <-> normalizeLocale branches.
  for (const loc of locales) {
    if (!flagLocales.includes(loc))
      errors.push(`LOCALE_FLAGS is missing locale "${loc}"`);
  }
  for (const loc of flagLocales) {
    if (!locales.includes(loc))
      errors.push(`LOCALE_FLAGS has "${loc}" which is not in LOCALES`);
  }
  const normalizeBody =
    configSrc.match(/function normalizeLocale[\s\S]*?\n\}/)?.[0] ?? "";
  const normalizeBranches = new Set(
    [...normalizeBody.matchAll(/locale === "([^"]+)"/g)].map((x) => x[1]),
  );
  for (const loc of locales) {
    if (!normalizeBranches.has(loc))
      errors.push(`normalizeLocale() has no branch for locale "${loc}"`);
  }

  // Core manifest sanity.
  let coreKeys = [];
  try {
    coreKeys = JSON.parse(readFileSync(coreKeysPath, "utf8"));
  } catch (e) {
    errors.push(`i18n-core-keys.json: ${e.message}`);
  }
  if (!Array.isArray(coreKeys) || coreKeys.some((k) => typeof k !== "string" || !k || k !== k.trim()))
    errors.push("i18n-core-keys.json: must be an array of non-empty trimmed strings");
  if (new Set(coreKeys).size !== coreKeys.length)
    errors.push("i18n-core-keys.json: duplicate core keys");
  if (coreKeys.length < CORE_KEY_FLOOR)
    errors.push(
      `i18n-core-keys.json: ${coreKeys.length} core keys is below the ratchet floor ` +
        `${CORE_KEY_FLOOR} — core keys were deleted; restore them (or, if keys were ` +
        `promoted, raise CORE_KEY_FLOOR in check-i18n.mjs instead of lowering it)`,
    );
  const coreSet = new Set(coreKeys);

  // Literal files <-> LOCALES (default locale has no file: identity).
  const expectedFiles = locales.filter((l) => l !== defaultLocale);
  const actualFiles = existsSync(literalsDir)
    ? readdirSync(literalsDir)
        .filter((f) => f.endsWith(".json"))
        .map((f) => f.slice(0, -".json".length))
    : [];
  for (const loc of expectedFiles) {
    if (!actualFiles.includes(loc))
      errors.push(`missing literal file for locale "${loc}" (${loc}.json)`);
  }
  for (const loc of actualFiles) {
    if (!expectedFiles.includes(loc))
      errors.push(`literal file "${loc}.json" is not a non-default locale in LOCALES`);
  }

  // Per-file shape + core completeness.
  const data = new Map();
  for (const loc of actualFiles) {
    const file = path.join(literalsDir, `${loc}.json`);
    const raw = readFileSync(file, "utf8");
    let obj;
    try {
      obj = JSON.parse(raw);
    } catch (e) {
      errors.push(`${loc}.json: invalid JSON (${e.message})`);
      continue;
    }
    if (obj === null || typeof obj !== "object" || Array.isArray(obj)) {
      errors.push(`${loc}.json: top level must be a flat object`);
      continue;
    }
    const rawKeys = rawTopLevelKeys(raw);
    const seen = new Set();
    for (const k of rawKeys) {
      if (seen.has(k)) errors.push(`${loc}.json: duplicate key ${JSON.stringify(k)}`);
      seen.add(k);
    }
    for (const [k, v] of Object.entries(obj)) {
      if (typeof v !== "string" || !v.trim())
        errors.push(`${loc}.json: value for ${JSON.stringify(k)} must be a non-empty string`);
      if (k !== k.trim())
        errors.push(
          `${loc}.json: key ${JSON.stringify(k)} has leading/trailing whitespace (unreachable: runtime trims before lookup)`,
        );
    }
    for (const k of coreKeys) {
      if (!(k in obj))
        errors.push(`${loc}.json: missing core key ${JSON.stringify(k)}`);
    }
    // Full-sentence placeholder keys (round 49 template
    // restructure): every locale value must carry the same {n}
    // placeholders as the English key, or runtime substitution
    // (translate("Wait {0}s", n)) would silently drop a value.
    for (const k of coreKeys) {
      if (!/\{\d+\}/.test(k) || !(k in obj)) continue;
      const placeholders = (s) =>
        [...s.matchAll(/\{(\d+)\}/g)].map((m) => m[1]).sort().join(",");
      if (placeholders(k) !== placeholders(String(obj[k])))
        errors.push(
          `${loc}.json: placeholder mismatch for ${JSON.stringify(k)}: ` +
            `key has {${placeholders(k)}} but value ${JSON.stringify(obj[k])} ` +
            `has {${placeholders(String(obj[k]))}}`,
        );
    }
    data.set(loc, obj);
  }

  // Explicit translate() literals must be core (translated everywhere).
  const explicit = explicitTranslateLiterals(srcDir);
  for (const [literal, file] of explicit) {
    if (!coreSet.has(literal))
      errors.push(
        `translate(${JSON.stringify(literal)}) in ${file} is not a core key — add it to i18n-core-keys.json and translate it in every locale`,
      );
  }

  // Static JSX attribute literals must be core (round 42).
  const attribute = attributeLiterals(srcDir);
  for (const [literal, where] of attribute) {
    if (!coreSet.has(literal.trim()))
      errors.push(
        `attribute literal ${JSON.stringify(literal)} (${where}) is not a core key — add it to i18n-core-keys.json and translate it in every locale`,
      );
  }

  // Static object-prop literals must be core (round 43).
  const objectProp = objectPropLiterals(srcDir);
  for (const [literal, where] of objectProp) {
    if (!coreSet.has(literal.trim()))
      errors.push(
        `object-prop literal ${JSON.stringify(literal)} (${where}) is not a core key — add it to i18n-core-keys.json and translate it in every locale`,
      );
  }

  // Extended ratchet.
  const union = new Set();
  for (const obj of data.values()) for (const k of Object.keys(obj)) union.add(k);
  const perLocale = {};
  for (const [loc, obj] of [...data.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    const missing = [...union].filter((k) => !(k in obj)).sort();
    perLocale[loc] = {
      keys: Object.keys(obj).length,
      coreMissing: coreKeys.filter((k) => !(k in obj)).length,
      missingVsUnion: missing.length,
      identical: Object.entries(obj).filter(([k, v]) => k === v).length,
    };
    const baseline = EXTENDED_BASELINE[loc];
    if (baseline) {
      const hash = missingHash(missing);
      if (missing.length !== baseline.missing || hash !== baseline.hash) {
        errors.push(
          `${loc}.json: extended-tier missing set changed (baseline ${baseline.missing} keys/${baseline.hash}, ` +
            `now ${missing.length} keys/${hash}). If keys were filled, lower EXTENDED_BASELINE.${loc} to ` +
            `{ missing: ${missing.length}, hash: "${hash}" } in the same change; if a key was deleted or a new ` +
            `key was added elsewhere, translate it instead of raising the baseline. ` +
            `First missing: ${missing.slice(0, 5).map((k) => JSON.stringify(k)).join(", ")}`,
        );
      }
    }
  }

  return {
    errors,
    stats: {
      locales: locales.length,
      defaultLocale,
      files: data.size,
      coreKeys: coreKeys.length,
      unionKeys: union.size,
      explicitLiterals: explicit.size,
      attributeLiterals: attribute.size,
      objectPropLiterals: objectProp.size,
      perLocale,
    },
  };
}

function main() {
  const { errors, stats } = checkI18n();
  console.log(
    `i18n: ${stats.locales} locales (${stats.defaultLocale} = identity, no file), ` +
      `${stats.files} literal files, ${stats.coreKeys} core keys, ` +
      `${stats.unionKeys} keys in union, ${stats.explicitLiterals} explicit translate() literals, ` +
      `${stats.attributeLiterals} static attribute literals, ` +
      `${stats.objectPropLiterals} static object-prop literals`,
  );
  console.log("locale  keys  core-missing  missing-vs-union  identical-to-english");
  for (const [loc, s] of Object.entries(stats.perLocale)) {
    console.log(
      `${loc.padEnd(7)} ${String(s.keys).padStart(5)} ${String(s.coreMissing).padStart(13)} ` +
        `${String(s.missingVsUnion).padStart(17)} ${String(s.identical).padStart(21)}`,
    );
  }
  if (errors.length) {
    console.error(`\ncheck-i18n FAILED (${errors.length} error(s)):`);
    for (const e of errors) console.error(`  - ${e}`);
    process.exit(1);
  }
  console.log("\ncheck-i18n OK: core (= full union) complete in every locale; extended ratchet unchanged.");
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
