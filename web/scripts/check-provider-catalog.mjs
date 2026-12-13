#!/usr/bin/env node
/**
 * check-provider-catalog.mjs — provider-catalog drift guard (U4).
 *
 * 9Router derives UI provider metadata from the backend registry at runtime;
 * OpenProxy hardcodes `web/src/shared/constants/providers.ts`. This script is
 * the build-time check so a provider added on either side cannot silently
 * miss the other side:
 *
 *   Rust source of truth: `crates/providers/providers.json` (chat
 *     transports, loaded by `crates/providers/src/registry_utils.rs` via
 *     `include_str!`) plus `crates/providers/service-providers.json`
 *     (media/search/fetch/systemone configs, loaded by
 *     `crates/providers/src/service_registry.rs`). The split mirrors the
 *     oracle: JS `PROVIDERS` only carries entries with a `transport`
 *     (`js/9router/open-sse/providers/index.js:33-38`), while
 *     `PROVIDER_MEDIA` is built from the same registry's MEDIA_KEYS
 *     fields (`index.js:20-52`).
 *   UI catalog: `AI_PROVIDERS` in `web/src/shared/constants/providers.ts`
 *     (union of FREE_PROVIDERS, FREE_TIER_PROVIDERS, OAUTH_PROVIDERS,
 *     APIKEY_PROVIDERS, WEB_COOKIE_PROVIDERS).
 *
 * Checks (all failures exit non-zero with the offending ids listed):
 *   1. Every Rust registry id must exist in AI_PROVIDERS. A Rust provider
 *      with no UI metadata cannot be created or configured from the
 *      dashboard — this is the drift the check exists to catch.
 *   2. Every AI_PROVIDERS id must exist in the Rust registry, unless it is
 *      on UI_ONLY_ALLOWLIST below. The allowlist is deliberate, not a
 *      loophole: an allowlisted id that later gains Rust coverage (or is
 *      removed from the UI) fails as stale, so the list cannot rot.
 *   3. Every id in `WEB_LOGIN_PROVIDERS` (WebLoginButton.tsx) must exist in
 *      AI_PROVIDERS and in the Rust registry — the web-login button must
 *      never offer a provider the dashboard cannot render.
 *   4. A Rust entry with `authType: "cookie"` must have `authType: "cookie"`
 *      in its UI entry, so web-cookie providers are never mis-rendered as
 *      API-key providers.
 *
 * Run: `node scripts/check-provider-catalog.mjs` (from `web/`, or anywhere —
 * paths resolve relative to this file) or `pnpm check:providers`.
 *
 * Node built-ins only; no dependencies. The providers.ts parser is a small
 * string/comment-aware scanner (no TS import, so it works on any Node
 * version the repo supports).
 */

import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
  "..",
);
const RUST_REGISTRY = path.join(ROOT, "crates", "providers", "providers.json");
const RUST_SERVICE_REGISTRY = path.join(
  ROOT,
  "crates",
  "providers",
  "service-providers.json",
);
const UI_PROVIDERS = path.join(
  ROOT,
  "web",
  "src",
  "shared",
  "constants",
  "providers.ts",
);
const WEB_LOGIN_BUTTON = path.join(
  ROOT,
  "web",
  "src",
  "components",
  "providers",
  "WebLoginButton.tsx",
);

const PROVIDER_MAPS = [
  "FREE_PROVIDERS",
  "FREE_TIER_PROVIDERS",
  "OAUTH_PROVIDERS",
  "APIKEY_PROVIDERS",
  "WEB_COOKIE_PROVIDERS",
];

/**
 * UI ids that intentionally have no Rust registry entry (verified
 * 2026-12-12). Everything else the UI lists is covered: chat transports
 * in `providers.json` (including completions/enally/modal/nlpcloud/
 * predibase, whose executor support is
 * `crates/providers/src/executors_deployment.rs`) and media/search/
 * fetch/systemone configs in `service-providers.json` (extracted from
 * `js/9router/open-sse/providers/registry/{id}.js`, plus the
 * OpenProxy-extension `serpingapi` row: no oracle registry file, but
 * a real search caller now exists — `crates/http-api/src/search.rs`
 * config/builder/normalizer, vendor wire verified 2026-12-12 at
 * serpingapi.com: POST https://api.serpingapi.com/v1/search,
 * X-API-Key, {q,gl,hl,num}, Serper-style `organic[]` reply; the
 * service row's baseUrl is that full endpoint, the web catalog's
 * is the host).
 *
 * The two remaining entries have no truthful registry row to add:
 *   qwen        — deprecated upstream; the standalone provider was
 *                 removed and its API-key route runs on the `alims-intl`
 *                 transport (see deprecationNotice in providers.ts).
 *                 No `registry/qwen.js` exists in the oracle. Do not
 *                 resurrect a transport.
 *   topaz       — oracle `registry/topaz.js` declares only
 *                 `serviceKinds: ["image"]` with no `imageConfig`, and
 *                 no image executor/caller exists for it; an entry
 *                 would be a fake config.
 */
const UI_ONLY_ALLOWLIST = {
  qwen: "deprecated-upstream",
  topaz: "media-no-config",
};

// ---------------------------------------------------------------------------
// Minimal JS scanner: string/comment-aware, so braces inside string
// literals or comments never corrupt brace-depth tracking.
// ---------------------------------------------------------------------------

/** Skip a string literal starting at src[i]; returns index just past it. */
function skipString(src, i) {
  const quote = src[i];
  i += 1;
  while (i < src.length) {
    const c = src[i];
    if (c === "\\") {
      i += 2;
      continue;
    }
    if (quote === "`" && c === "$" && src[i + 1] === "{") {
      // Template substitution: skip a brace-balanced expression.
      i = skipBalanced(src, i + 1, "{", "}");
      continue;
    }
    if (c === quote) return i + 1;
    if (c === "\n" && quote !== "`") return i; // unterminated; bail out
    i += 1;
  }
  return i;
}

/** Skip a brace-balanced span starting at src[i] (which is `open`); returns index just past `close`. */
function skipBalanced(src, i, open, close) {
  let depth = 0;
  while (i < src.length) {
    const c = src[i];
    if (c === "'" || c === '"' || c === "`") {
      i = skipString(src, i);
      continue;
    }
    if (c === "/" && src[i + 1] === "/") {
      const nl = src.indexOf("\n", i + 2);
      i = nl === -1 ? src.length : nl;
      continue;
    }
    if (c === "/" && src[i + 1] === "*") {
      const end = src.indexOf("*/", i + 2);
      i = end === -1 ? src.length : end + 2;
      continue;
    }
    if (c === open) depth += 1;
    else if (c === close) {
      depth -= 1;
      if (depth === 0) return i + 1;
    }
    i += 1;
  }
  return i;
}

/**
 * Extract the top-level entries of one `export const NAME = { ... }` map.
 * Returns Map<id, { serviceKinds: string[] | null, authType: string | null }>.
 */
function extractMap(src, mapName) {
  const head = new RegExp(
    `export const ${mapName}\\b[^=]*=\\s*\\{`,
  ).exec(src);
  if (!head) throw new Error(`provider map ${mapName} not found in providers.ts`);
  const mapStart = head.index + head[0].length - 1; // index of `{`
  const mapEnd = skipBalanced(src, mapStart, "{", "}");
  const entries = new Map();

  let i = mapStart + 1;
  let depth = 1;
  let prevSignificant = "{";
  while (i < mapEnd - 1) {
    const c = src[i];
    if (c === "'" || c === '"' || c === "`") {
      // A quoted string at depth 1 right after `{` or `,` is a map key.
      if (depth === 1 && (prevSignificant === "{" || prevSignificant === ",")) {
        const end = skipString(src, i);
        const key = src.slice(i + 1, end - 1);
        let j = end;
        while (j < mapEnd && /\s/.test(src[j])) j += 1;
        if (src[j] === ":") {
          recordEntry(src, j + 1, key, entries);
          i = j + 1;
          prevSignificant = ":";
          continue;
        }
      }
      i = skipString(src, i);
      prevSignificant = "s";
      continue;
    }
    if (c === "/" && src[i + 1] === "/") {
      const nl = src.indexOf("\n", i + 2);
      i = nl === -1 ? src.length : nl;
      continue;
    }
    if (c === "/" && src[i + 1] === "*") {
      const end = src.indexOf("*/", i + 2);
      i = end === -1 ? src.length : end + 2;
      continue;
    }
    if (c === "{") depth += 1;
    else if (c === "}") depth -= 1;
    else if (!/\s/.test(c)) {
      // Bare identifier key at depth 1 after `{` or `,`.
      if (depth === 1 && (prevSignificant === "{" || prevSignificant === ",")) {
        const m = /^[A-Za-z_$][A-Za-z0-9_$-]*\s*:/.exec(src.slice(i));
        if (m) {
          const key = m[0].replace(/\s*:$/, "");
          recordEntry(src, i + m[0].length, key, entries);
          i += m[0].length;
          prevSignificant = ":";
          continue;
        }
      }
      prevSignificant = c;
    }
    i += 1;
  }
  return entries;
}

function recordEntry(src, valueStart, key, entries) {
  let j = valueStart;
  while (j < src.length && /\s/.test(src[j])) j += 1;
  if (src[j] !== "{") {
    entries.set(key, { serviceKinds: null, authType: null });
    return;
  }
  const end = skipBalanced(src, j, "{", "}");
  const body = src.slice(j, end);
  const sk = /serviceKinds\s*:\s*\[([^\]]*)\]/.exec(body);
  const at = /authType\s*:\s*"([^"]+)"/.exec(body);
  entries.set(key, {
    serviceKinds: sk
      ? [...sk[1].matchAll(/"([^"]+)"/g)].map((m) => m[1])
      : null,
    authType: at ? at[1] : null,
  });
}

function main() {
  const errors = [];
  const notes = [];

  const rust = JSON.parse(readFileSync(RUST_REGISTRY, "utf8"));
  const rustService = JSON.parse(readFileSync(RUST_SERVICE_REGISTRY, "utf8"));
  const rustIds = new Set([...Object.keys(rust), ...Object.keys(rustService)]);

  const uiSrc = readFileSync(UI_PROVIDERS, "utf8");
  const uiEntries = new Map();
  for (const name of PROVIDER_MAPS) {
    for (const [id, meta] of extractMap(uiSrc, name)) {
      if (!uiEntries.has(id)) uiEntries.set(id, meta);
    }
  }
  const uiIds = new Set(uiEntries.keys());

  // 1. Rust providers missing UI metadata.
  const rustOnly = [...rustIds].filter((id) => !uiIds.has(id)).sort();
  if (rustOnly.length > 0) {
    errors.push(
      `Rust registry providers missing from web/src/shared/constants/providers.ts (AI_PROVIDERS):\n` +
        rustOnly.map((id) => `  - ${id}`).join("\n"),
    );
  }

  // 2. UI providers missing Rust coverage (unless allowlisted).
  const uiOnly = [...uiIds].filter((id) => !rustIds.has(id)).sort();
  const unlisted = uiOnly.filter((id) => !(id in UI_ONLY_ALLOWLIST));
  if (unlisted.length > 0) {
    errors.push(
      `UI providers missing from crates/providers/providers.json and not on UI_ONLY_ALLOWLIST:\n` +
        unlisted
          .map((id) => {
            const kinds = uiEntries.get(id)?.serviceKinds?.join(",") ?? "(no serviceKinds)";
            return `  - ${id} [${kinds}]`;
          })
          .join("\n") +
        `\n  Add the provider to the Rust registry (providers.json for chat transports, service-providers.json for media/search/systemone), or add it to UI_ONLY_ALLOWLIST in web/scripts/check-provider-catalog.mjs with a reason.`,
    );
  }
  const stale = Object.keys(UI_ONLY_ALLOWLIST)
    .filter((id) => !uiOnly.includes(id))
    .sort();
  if (stale.length > 0) {
    errors.push(
      `Stale UI_ONLY_ALLOWLIST entries (no longer UI-only — remove them):\n` +
        stale.map((id) => `  - ${id}`).join("\n"),
    );
  }

  // 3. Web-login providers must exist on both sides.
  const buttonSrc = readFileSync(WEB_LOGIN_BUTTON, "utf8");
  const setMatch = /WEB_LOGIN_PROVIDERS\s*=\s*new Set\(\[([\s\S]*?)\]\)/.exec(buttonSrc);
  if (!setMatch) {
    errors.push(`WEB_LOGIN_PROVIDERS set not found in ${WEB_LOGIN_BUTTON}`);
  } else {
    const webLogin = [...setMatch[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
    for (const id of webLogin) {
      if (!uiIds.has(id)) {
        errors.push(`Web-login provider "${id}" is missing from AI_PROVIDERS (providers.ts).`);
      }
      if (!rustIds.has(id)) {
        errors.push(`Web-login provider "${id}" is missing from the Rust registry (providers.json / service-providers.json).`);
      }
    }
    notes.push(`web-login providers checked: ${webLogin.length} (${webLogin.join(", ")})`);
  }

  // 4. Cookie-auth providers must be marked cookie in the UI.
  for (const id of rustIds) {
    if (rust[id]?.authType === "cookie" && uiEntries.has(id)) {
      if (uiEntries.get(id).authType !== "cookie") {
        errors.push(
          `Provider "${id}" has authType "cookie" in the Rust registry but authType ` +
            `"${uiEntries.get(id).authType ?? "(none)"}" in providers.ts.`,
        );
      }
    }
  }

  if (uiOnly.length > 0) {
    notes.push(
      `UI-only providers (allowlisted, ${uiOnly.length}): ` +
        Object.entries(
          uiOnly.reduce((acc, id) => {
            const cat = UI_ONLY_ALLOWLIST[id];
            (acc[cat] ??= []).push(id);
            return acc;
          }, {}),
        )
          .map(([cat, ids]) => `${cat} ${ids.length}`)
          .join(", "),
    );
  }

  if (errors.length > 0) {
    console.error("provider-catalog check FAILED:\n");
    for (const e of errors) console.error(`${e}\n`);
    process.exit(1);
  }
  console.log(
    `provider-catalog check OK: ${rustIds.size} Rust providers (${Object.keys(rust).length} transport + ${Object.keys(rustService).length} service), ${uiIds.size} UI providers.`,
  );
  for (const n of notes) console.log(`  ${n}`);
}

main();
