#!/usr/bin/env node
/**
 * check-docs-routes.mjs — docs/API-reference accuracy guard.
 *
 * The route table is assembled in exactly one place
 * (`crates/server/src/lib.rs`, `build_router_with_state_and_dir`):
 * every `.route("<path>", <methods>)` registration there is a real
 * endpoint, and unmatched `/api/*` is a 404 (`/api/{*path}`), so an
 * endpoint named in the docs/skills that is not in that table does
 * not exist. This script fails when:
 *
 *   1. README.md, docs/**.md, or .agents/skills/**.md name an
 *      `/api`, `/v1`, `/v1beta`, `/health`, `/responses`,
 *      `/systemone`, or `/codex` path (bare, or as a
 *      localhost:4623 / 127.0.0.1:4623 URL) that no registered
 *      route matches — including `{a,b}` brace expansions and
 *      `<id>` / `{id}` / `[id]` placeholders — or name it with an
 *      HTTP method the route does not register.
 *   2. A `<tool>-settings` name in those files has no
 *      `/api/cli-tools/<tool>-settings` route (dashboard-only tools
 *      such as cursor/roo/continue must not be documented as
 *      settings endpoints).
 *   3. The structural counts the docs cite drift from the tree:
 *      registered routes, provider catalog (transport + service),
 *      chat-dispatch wiring assertion, 501 construction sites
 *      (15 precise `StatusCode::NOT_IMPLEMENTED` sites in the
 *      server crate + 4 raw numeric-`501` construction sites
 *      elsewhere in `crates/` = 19 textual sites, round 52),
 *      skill count, crate count.
 *
 * Historical/oracle mentions that are not OpenProxy endpoints are
 * allowlisted below with their reason; everything else must match.
 * Node built-ins only. Run: `node scripts/check-docs-routes.mjs`.
 */
import { readFileSync, readdirSync, existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => readFileSync(path.join(ROOT, rel), "utf8");

// ---------------------------------------------------------------- routes
function parseRoutes() {
  const src = read("crates/server/src/lib.rs");
  const routes = [];
  const re = /\.route\(\s*"([^"]+)"/g;
  let m;
  while ((m = re.exec(src)) !== null) {
    const next = src.indexOf(".route(", re.lastIndex);
    const snippet = src.slice(
      re.lastIndex,
      Math.min(next === -1 ? src.length : next, re.lastIndex + 800),
    );
    const methods = new Set();
    for (const mm of snippet.matchAll(
      /(?:^|[.\s:])(get|post|put|patch|delete|head|options|any)\s*\(/g,
    )) {
      methods.add(mm[1]);
    }
    routes.push({ path: m[1], methods });
  }
  return routes;
}

const routes = parseRoutes();
const isParam = (seg) => /^\{[^}]+\}$/.test(seg) && !seg.startsWith("{*");
const isPlaceholder = (seg) =>
  /^\{[^}]+\}$/.test(seg) || /^<[^>]+>$/.test(seg) || /^\[[^\]]+\]$/.test(seg);

/** Match a documented path against the route table.
 *  Returns { route, methodOk } or null. Literal routes win over
 *  parameterised ones; a documented placeholder only matches a
 *  route parameter, never a literal segment. */
function matchRoute(docPath, method) {
  const docSegs = docPath === "/" ? [] : docPath.replace(/^\//, "").split("/");
  let best = null;
  for (const route of routes) {
    if (route.path === "/api/{*path}") continue; // the 404 catch-all
    const rSegs =
      route.path === "/" ? [] : route.path.replace(/^\//, "").split("/");
    let score = 0;
    let ok = true;
    for (let i = 0; i < rSegs.length; i++) {
      const rs = rSegs[i];
      if (rs.startsWith("{*")) {
        score += 1; // wildcard tail matches the rest
        i = rSegs.length;
        break;
      }
      if (i >= docSegs.length) {
        ok = false;
        break;
      }
      const ds = docSegs[i];
      if (ds === "**" || ds === "...") {
        score += 1; // documented prefix wildcard
        i = rSegs.length;
        break;
      }
      if (isPlaceholder(ds)) {
        if (!isParam(rs)) {
          ok = false;
          break;
        }
        score += 2;
      } else if (ds.includes("*")) {
        const pat = new RegExp(
          "^" + ds.split("*").map((s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join(".*") + "$",
        );
        if (!pat.test(rs)) {
          ok = false;
          break;
        }
        score += 1;
      } else if (rs === ds) {
        score += 3;
      } else if (isParam(rs)) {
        score += 2; // concrete id in docs, parameter in route
      } else {
        ok = false;
        break;
      }
      if (i === rSegs.length - 1 && docSegs.length !== rSegs.length) {
        // documented path is longer/shorter than the route, unless
        // it ends in a prefix wildcard handled above
        const tail = docSegs[rSegs.length];
        if (tail !== "**" && tail !== "..." && tail !== "*") ok = false;
      }
    }
    if (!ok || score === 0) continue;
    if (!best || score > best.score) best = { route, score };
  }
  if (!best) return null;
  const methodOk =
    !method ||
    best.route.methods.has("any") ||
    best.route.methods.has(method.toLowerCase());
  return { route: best.route, methodOk };
}

// ------------------------------------------------------------- doc scan
// Not OpenProxy endpoints: bare prefixes and 9Router-oracle paths
// mentioned as history/reference in docs/feature-matrix.md §2.
const ALLOWLIST = new Map([
  ["/api", "bare prefix mention"],
  ["/v1beta", "bare prefix mention (routes are /v1beta/models...)"],
  ["/api/cli-tools", "bare prefix mention (/api/cli-tools/...)"],
  ["/api/cloud", "oracle dashboardGuard list, §2 history"],
  ["/api/sts", "oracle dashboardGuard list, §2 history"],
  ["/api/relay", "oracle dashboardGuard list, §2 history"],
  ["/v1/compress", "oracle '-style' reference, §2 history"],
  ["/api/cloud/*", "negated claim: no such call exists in web/src"],
  ["/v1/rerank", "negated claim: no such route (feature-matrix §3)"],
  ["/v1/moderations", "negated claim: no such route (feature-matrix §3)"],
  ["/api/settings.js", "negated claim: .js suffix stays guarded (public-routes-audit)"],
  ["/api/v1", "dead public-LLM prefix, no handler (public-routes-audit R3)"],
  ["/api/v1beta", "dead public-LLM prefix, no handler (public-routes-audit R3)"],
  ["/api/v1/*", "dead public-LLM prefix wildcard (public-routes-audit R3)"],
  ["/api/v1beta/*", "dead public-LLM prefix wildcard (public-routes-audit R3)"],
  ["/api/{*path}", "the 404 catch-all itself (public-routes-audit)"],
  ["/api/auth/oidc", "bare prefix mention, formerly-public (public-routes-audit F1)"],
  ["/api/auth/saml", "bare prefix mention, formerly-public (public-routes-audit F1)"],
  ["/api/v1*", "dead prefix spelling (public-routes-audit R3)"],
]);

function expandBraces(s) {
  const m = s.match(/\{([^{}]*,[^{}]*)\}/);
  if (!m) return [s];
  return m[1]
    .split(",")
    .flatMap((alt) => expandBraces(s.slice(0, m.index) + alt + s.slice(m.index + m[0].length)));
}

function docFiles() {
  const files = ["README.md"];
  const walk = (dir) => {
    for (const e of readdirSync(path.join(ROOT, dir), { withFileTypes: true })) {
      const rel = `${dir}/${e.name}`;
      if (e.isDirectory()) walk(rel);
      else if (e.name.endsWith(".md")) files.push(rel);
    }
  };
  walk("docs");
  walk(".agents/skills");
  return files;
}

const failures = [];
let endpointMentions = 0;

for (const file of docFiles()) {
  const lines = read(file).split("\n");
  lines.forEach((line, idx) => {
    const where = `${file}:${idx + 1}`;
    const found = []; // { raw, method }
    // localhost URLs (skills curl examples)
    for (const m of line.matchAll(
      /(?:localhost|127\.0\.0\.1):4623(\/[^\s"'`)]*)?/g,
    )) {
      if (!m[1]) continue;
      const before = line.slice(0, m.index);
      const curl = before.match(/-X\s+(GET|POST|PUT|PATCH|DELETE)\b[^|]*$/);
      found.push({ raw: m[1], method: curl ? curl[1] : null });
    }
    // bare paths: /api..., /v1..., /health, /responses, /systemone, /codex...
    for (const m of line.matchAll(
      /\/(?:api|v1beta|v1|health|responses|systemone|codex)(?:\/[^\s"'`)]*)?/g,
    )) {
      const prev = m.index === 0 ? " " : line[m.index - 1];
      if (/[\w./-]/.test(prev)) continue; // inside a URL / longer path
      const before = line.slice(0, m.index);
      const meth = before.match(
        /\b(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)((?:\/(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS))*)\s*`?$/,
      );
      const methods = meth
        ? [meth[1], ...meth[2].split("/").filter(Boolean)]
        : [null];
      // trailing "(GET/POST)" after the path
      const after = line.slice(m.index + m[0].length);
      const trail = after.match(/^\s*\(((?:GET|POST|PUT|PATCH|DELETE)(?:\/(?:GET|POST|PUT|PATCH|DELETE))*)\)/);
      const all = trail ? trail[1].split("/") : methods;
      for (const method of all) found.push({ raw: m[0], method });
    }
    for (const { raw, method } of found) {
      let p = raw.split("?")[0];
      if (!p.endsWith("/...")) p = p.replace(/[.,;:]+$/, "");
      if (p.length > 1) p = p.replace(/\/$/, "");
      for (const expanded of expandBraces(p)) {
        endpointMentions++;
        if (ALLOWLIST.has(expanded)) continue;
        if (expanded === "/dashboard" || expanded.startsWith("/dashboard/")) {
          const page = expanded.replace(/^\//, "");
          const candidates = [
            `web/src/pages/${page}.astro`,
            `web/src/pages/${page}/index.astro`,
          ];
          if (!candidates.some((c) => existsSync(path.join(ROOT, c)))) {
            failures.push(`${where}: ${expanded} — no such dashboard page`);
          }
          continue;
        }
        const hit = matchRoute(expanded, method);
        if (!hit) {
          failures.push(`${where}: ${method ?? "-"} ${expanded} — no such route`);
        } else if (!hit.methodOk) {
          failures.push(
            `${where}: ${method} ${expanded} — route ${hit.route.path} registers ${[...hit.route.methods].join("/")}`,
          );
        }
      }
    }
    // <tool>-settings names must be real settings routes
    for (const m of line.matchAll(/`([a-z][a-z0-9-]*-settings)`/g)) {
      endpointMentions++;
      if (!routes.some((r) => r.path === `/api/cli-tools/${m[1]}`)) {
        failures.push(`${where}: \`${m[1]}\` — no /api/cli-tools/${m[1]} route`);
      }
    }
  });
}

// ------------------------------------------------------- structural counts
const transport = Object.keys(
  JSON.parse(read("crates/providers/providers.json")),
).length;
const service = Object.keys(
  JSON.parse(read("crates/providers/service-providers.json")),
).length;
const skills = readdirSync(path.join(ROOT, ".agents/skills")).length;
const crates = readdirSync(path.join(ROOT, "crates")).length;
const dispatchTest = read("crates/server/tests/round6_dispatch.rs");
const dispatchWired = /assert_eq!\(wired\.len\(\), (\d+)/.exec(dispatchTest)?.[1];
// 501 construction sites, two spellings (round 52 expanded the
// metric; trigger paths unchanged, no behavior change):
//   precise — `StatusCode::NOT_IMPLEMENTED` occurrences in
//     crates/server/src/*.rs that are not test assertions (15).
//   raw — numeric-`501` constructions the precise spelling
//     misses, anywhere under crates/*/src/**/*.rs (4):
//       crates/server/src/missing_api_routes.rs
//         write_simple_response(..., 501, ...) — cursor MITM,
//         oracle-faithful (oracle cursor handler is a 501).
//       crates/server/src/precise_dispatch.rs
//         TransportError::new(501, "...no precise media
//         transport") — defensive match fallback.
//       crates/providers/src/precise_web.rs
//         TransportError::new(501, Turnstile message) —
//         capability/environment (browser-only VM challenge).
//       crates/providers/src/precise_media.rs
//         TransportError::new(501, LOCAL_DEVICE_UNSUPPORTED) —
//         environment (host has no say/SAPI/espeak).
// Not counted (not constructions): `error.status == 501` checks,
// the `501 => "Not Implemented"` reason-phrase table, and the
// gateway `MitmDecision::CursorNotImplemented` decision enum
// (it feeds the missing_api_routes raw site above).
let precise501 = 0;
for (const e of readdirSync(path.join(ROOT, "crates/server/src"))) {
  if (!e.endsWith(".rs")) continue;
  for (const line of read(`crates/server/src/${e}`).split("\n")) {
    if (line.includes("StatusCode::NOT_IMPLEMENTED") && !line.includes("assert")) {
      precise501++;
    }
  }
}
const RAW_501_PATTERNS = [
  /TransportError::new\(\s*501\b/g,
  /write_simple_response\([^,]+,\s*501\s*,/g,
  /StatusCode::from_u16\(\s*501\s*\)/g,
];
let raw501 = 0;
const walkRs = (dir) => {
  for (const e of readdirSync(path.join(ROOT, dir), { withFileTypes: true })) {
    const rel = `${dir}/${e.name}`;
    if (e.isDirectory()) walkRs(rel);
    else if (e.name.endsWith(".rs")) {
      const src = read(rel);
      for (const re of RAW_501_PATTERNS) {
        raw501 += [...src.matchAll(re)].length;
      }
    }
  }
};
for (const crate of readdirSync(path.join(ROOT, "crates"))) {
  walkRs(`crates/${crate}/src`);
}
const sites501 = precise501 + raw501;

const counts = {
  routes: routes.length,
  uniqueRoutes: new Set(routes.map((r) => r.path)).size,
  methodHandlers: routes.reduce((n, r) => n + r.methods.size, 0),
  catalog: `${transport + service} (${transport} transport + ${service} service)`,
  dispatchWired,
  precise501,
  raw501,
  sites501,
  skills,
  crates,
  endpointMentions,
};
console.log("docs-route check:", JSON.stringify(counts));

const expect = [
  ["routes", counts.routes, 238, "docs/feature-test-matrix.md route count"],
  ["uniqueRoutes", counts.uniqueRoutes, counts.routes, "duplicate route paths"],
  ["transport providers", transport, 129, "dispatch 129/129 denominator"],
  ["catalog total", transport + service, 171, "catalog 171/173"],
  ["dispatch wired", Number(dispatchWired), 129, "dispatch 129/129"],
  ["precise 501 sites", precise501, 15, "docs/releases/v0.3.0.md 501 inventory (20 through round 43; round 44 merged video/web-login helpers and removed a test-only dead site, trigger paths unchanged)"],
  ["raw 501 sites", raw501, 4, "round-52 metric expansion: numeric-501 constructions outside the NOT_IMPLEMENTED spelling (cursor MITM, precise-media fallback, Turnstile, local-device TTS)"],
  ["501 sites", sites501, 19, "15 precise + 4 raw textual 501 construction sites (round 52)"],
  ["skills", skills, 13, "README 13 agent skills"],
  ["crates", crates, 14, "release notes 14 crates"],
];
for (const [name, got, want, claim] of expect) {
  if (got !== want) {
    failures.push(`count ${name}: tree has ${got}, docs claim ${want} (${claim}) — update docs or this script together`);
  }
}
if (!existsSync(path.join(ROOT, "scripts/check-docs-routes.mjs"))) {
  failures.push("scripts/check-docs-routes.mjs missing (docs reference it)");
}

if (failures.length) {
  console.error(`\nFAIL (${failures.length}):`);
  for (const f of failures) console.error("  " + f);
  process.exit(1);
}
console.log("OK: every documented endpoint matches a registered route");
