#!/usr/bin/env node
/**
 * csp-soak-sweep.mjs — CSP report-only soak sweep over every built
 * dashboard page (round 38; see docs/csp-rollout.md).
 *
 * There is deliberately no report collector endpoint, so a browser
 * only logs report-only violations to its console. This script is
 * the repeatable substitute: it crawls every HTML page in the
 * built dist from a running server, reads the actual
 * `Content-Security-Policy-Report-Only` headers served, and
 * statically evaluates what a browser would report for each page
 * under both policies (phase 1 `script-src 'unsafe-inline'`, and
 * the stricter phase-2 hash policy):
 *
 *   - inline scripts (phase-2 hash must be present), inline event
 *     handlers and `javascript:` URLs (phase 2 reports them);
 *   - cross-page inline scripts: Astro's ClientRouter soft
 *     navigation clones and executes inline scripts from the
 *     destination page that the initial document has not run yet,
 *     under the *initial* document's policy — so every page's
 *     phase-2 `script-src` must cover the union of inline-script
 *     hashes across the whole dist, not just its own;
 *   - external subresources (script/style/img/frame/object/form/
 *     base/media/font via <link>) against their directives;
 *   - referenced same-origin assets must exist; CSS `url(...)`
 *     references are checked against img-src/font-src;
 *   - JS bundles are scanned for runtime loads a static page scan
 *     cannot see: `eval`/`new Function`, absolute-URL
 *     fetch/EventSource/WebSocket/Worker/dynamic-import targets.
 *     Known latent patterns that cannot fire in a browser (dead
 *     `Function("return this")` global-this fallbacks, Monaco's
 *     unused jsDelivr loader default, the ClientRouter
 *     `data:`-module trick) are reported as notes, not
 *     violations; their disposition lives in docs/csp-rollout.md.
 *
 * Usage:
 *   node scripts/csp-soak-sweep.mjs [--base http://127.0.0.1:4623]
 *                                   [--dist web/dist] [--json]
 *
 * Dashboard pages sit behind the login guard. On a throwaway local
 * instance, pass the password via the environment (never argv):
 *   CSP_SWEEP_PASSWORD=... node scripts/csp-soak-sweep.mjs
 * or a ready session cookie via CSP_SWEEP_COOKIE. Without either,
 * guarded pages redirect to /login and are reported as violations
 * (the sweep did not actually cover them).
 *
 * Exit code: 0 = no violations, 1 = violations found, 2 = the
 * sweep itself could not run (server unreachable, dist missing).
 * Node builtins only, so it runs anywhere the server does.
 */

import { createHash } from "node:crypto";
import { readdir, readFile, stat } from "node:fs/promises";
import http from "node:http";
import https from "node:https";
import path from "node:path";
import process from "node:process";

// ---------------------------------------------------------------- args

const args = process.argv.slice(2);
function argValue(name, fallback) {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1] : fallback;
}
const BASE = argValue("--base", "http://127.0.0.1:4623").replace(/\/$/, "");
const DIST = argValue("--dist", "web/dist");
const JSON_OUT = args.includes("--json");
const baseUrl = new URL(BASE);

// ---------------------------------------------------------------- http

/** GET/POST without redirect following; rawHeaders keep duplicate
 *  report-only headers separate (fetch would comma-join them). */
function request(method, url, { headers = {}, body = null } = {}) {
  return new Promise((resolve, reject) => {
    const u = new URL(url);
    const lib = u.protocol === "https:" ? https : http;
    const req = lib.request(
      u,
      { method, headers, timeout: 15_000 },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          const raw = {};
          for (let i = 0; i + 1 < res.rawHeaders.length; i += 2) {
            const k = res.rawHeaders[i].toLowerCase();
            (raw[k] ??= []).push(res.rawHeaders[i + 1]);
          }
          resolve({
            status: res.statusCode,
            headers: raw,
            body: Buffer.concat(chunks),
          });
        });
      },
    );
    req.on("timeout", () => req.destroy(new Error(`timeout ${url}`)));
    req.on("error", reject);
    if (body) req.write(body);
    req.end();
  });
}

// ------------------------------------------------------------- policies

function parsePolicy(value) {
  const directives = new Map();
  for (const part of value.split(";")) {
    const tokens = part.trim().split(/\s+/).filter(Boolean);
    if (tokens.length) directives.set(tokens[0].toLowerCase(), tokens.slice(1));
  }
  return directives;
}

/** Source list for a directive, with default-src fallback for the
 *  fetch directives (frame-ancestors/form-action/base-uri do not
 *  fall back; callers pass fallback=false for those). */
function sourcesFor(policy, directive, fallback = true) {
  if (policy.has(directive)) return policy.get(directive);
  if (fallback && policy.has("default-src")) return policy.get("default-src");
  return null; // unrestricted
}

/** Would `url` (resolved against the page) be allowed by `sources`? */
function urlAllowed(sources, url) {
  if (sources === null) return true;
  if (sources.includes("'none'")) return false;
  for (const src of sources) {
    if (src === "'self'") {
      if (url.origin === baseUrl.origin) return true;
    } else if (/^[a-z][a-z0-9+.-]*:$/.test(src)) {
      if (url.protocol === src) return true;
    } else if (/^https?:\/\//.test(src)) {
      // Host source, optionally with port/path: origin match is
      // the granularity our policy uses (raw.githubusercontent.com).
      try {
        if (url.origin === new URL(src).origin) return true;
      } catch { /* malformed source never matches */ }
    } else if (src === "*") {
      if (url.protocol === "http:" || url.protocol === "https:") return true;
    }
  }
  return false;
}

// ------------------------------------------------------------ html scan

const RAW_TEXT = new Set([
  "style", "textarea", "title", "noscript", "xmp", "iframe",
  "noembed", "noframes",
]);
const HASHABLE_SCRIPT_TYPES = new Set([
  "", "module", "importmap", "speculationrules",
  "text/javascript", "application/javascript", "text/ecmascript",
  "application/ecmascript", "text/jscript",
]);

/**
 * Tokenize a page the way the phase-2 server scanner does: skip
 * comments and raw-text element content, parse start-tag
 * attributes (quoted or bare). Returns elements with attrs, plus
 * inline script bodies. This is a CSP inventory, not a DOM.
 */
function scanHtml(html) {
  const elements = [];
  const inlineScripts = []; // {type, body}
  let pos = 0;
  const lower = html.toLowerCase();
  while (pos < html.length) {
    const lt = html.indexOf("<", pos);
    if (lt < 0) break;
    if (html.startsWith("<!--", lt)) {
      const end = html.indexOf("-->", lt + 4);
      pos = end < 0 ? html.length : end + 3;
      continue;
    }
    const next = html[lt + 1] ?? "";
    if (next === "!" || next === "?" || next === "/") {
      const end = html.indexOf(">", lt);
      pos = end < 0 ? html.length : end + 1;
      continue;
    }
    if (!/[a-zA-Z]/.test(next)) { pos = lt + 1; continue; }
    // Start tag: name, then attributes up to '>' outside quotes.
    let i = lt + 1;
    while (i < html.length && /[a-zA-Z0-9-]/.test(html[i])) i++;
    const name = lower.slice(lt + 1, i);
    const attrs = new Map();
    while (i < html.length) {
      while (i < html.length && /\s/.test(html[i])) i++;
      if (html[i] === ">") { i++; break; }
      if (html[i] === "/" && html[i + 1] === ">") { i += 2; break; }
      if (i >= html.length) break;
      const nameStart = i;
      while (i < html.length && !/[\s=/>]/.test(html[i])) i++;
      const attrName = lower.slice(nameStart, i);
      let attrValue = "";
      while (i < html.length && /\s/.test(html[i])) i++;
      if (html[i] === "=") {
        i++;
        while (i < html.length && /\s/.test(html[i])) i++;
        const quote = html[i];
        if (quote === '"' || quote === "'") {
          const end = html.indexOf(quote, i + 1);
          attrValue = html.slice(i + 1, end < 0 ? html.length : end);
          i = end < 0 ? html.length : end + 1;
        } else {
          const start = i;
          while (i < html.length && !/[\s>]/.test(html[i])) i++;
          attrValue = html.slice(start, i);
        }
      }
      if (attrName) attrs.set(attrName, attrValue);
    }
    elements.push({ name, attrs });
    if (name === "plaintext") break;
    if (name === "script" || RAW_TEXT.has(name)) {
      const close = lower.indexOf(`</${name}`, i);
      const contentEnd = close < 0 ? html.length : close;
      if (name === "script" && !attrs.has("src")) {
        inlineScripts.push({
          type: (attrs.get("type") ?? "").trim().toLowerCase(),
          body: html.slice(i, contentEnd),
        });
      }
      if (name === "style") {
        elements[elements.length - 1].body = html.slice(i, contentEnd);
      }
      const gt = close < 0 ? -1 : html.indexOf(">", close);
      pos = gt < 0 ? html.length : gt + 1;
      continue;
    }
    pos = i;
  }
  return { elements, inlineScripts };
}

function scriptHash(body) {
  // HTML input-stream newline normalization, as browsers hash it.
  const normalized = body.replace(/\r\n?/g, "\n");
  const digest = createHash("sha256").update(normalized, "utf8").digest("base64");
  return `'sha256-${digest}'`;
}

// ------------------------------------------------------- resource rules

/** Map an element to the CSP directive governing its load, or null
 *  when CSP does not govern it (anchor navigation, meta, ...). */
function resourceDirective(el) {
  const { name, attrs } = el;
  const rel = (attrs.get("rel") ?? "").toLowerCase();
  switch (name) {
    case "script": return attrs.has("src") ? ["script-src", attrs.get("src")] : null;
    case "link": {
      if (!attrs.has("href")) return null;
      if (rel.includes("stylesheet")) return ["style-src", attrs.get("href")];
      if (rel.includes("icon")) return ["img-src", attrs.get("href")];
      if (rel === "modulepreload") return ["script-src", attrs.get("href")];
      if (rel === "manifest") return ["manifest-src", attrs.get("href")];
      if (rel.includes("preload") || rel.includes("prefetch")) {
        const as = (attrs.get("as") ?? "").toLowerCase();
        const dir = { script: "script-src", style: "style-src", font: "font-src",
          image: "img-src", fetch: "connect-src", worker: "worker-src",
          document: "frame-src" }[as] ?? "default-src";
        return [dir, attrs.get("href")];
      }
      return null; // canonical, alternate, dns-prefetch, ...
    }
    case "img": return attrs.has("src") ? ["img-src", attrs.get("src")] : null;
    case "input":
      return (attrs.get("type") ?? "").toLowerCase() === "image" && attrs.has("src")
        ? ["img-src", attrs.get("src")] : null;
    case "iframe": return attrs.has("src") ? ["frame-src", attrs.get("src")] : null;
    case "object": return attrs.has("data") ? ["object-src", attrs.get("data")] : null;
    case "embed": return attrs.has("src") ? ["object-src", attrs.get("src")] : null;
    case "form": return attrs.has("action") ? ["form-action", attrs.get("action")] : null;
    case "base": return attrs.has("href") ? ["base-uri", attrs.get("href")] : null;
    case "video": case "audio": case "source": case "track":
      return attrs.has("src") ? ["media-src", attrs.get("src")] : null;
    default: return null;
  }
}
const NO_FALLBACK = new Set(["form-action", "base-uri", "frame-ancestors"]);

// ----------------------------------------------------------------- main

const violations = []; // {page, class, detail}
const notes = [];      // latent / dispositioned, never fatal
const violate = (page, cls, detail) => violations.push({ page, class: cls, detail });
const note = (where, cls, detail) => notes.push({ where, class: cls, detail });

async function walk(dir, ext) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const p = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...await walk(p, ext));
    else if (entry.name.endsWith(ext)) out.push(p);
  }
  return out.sort();
}

async function main() {
  let distStat;
  try {
    distStat = await stat(DIST);
  } catch {
    console.error(`dist not found: ${DIST} (build web/ first)`);
    process.exit(2);
  }
  if (!distStat.isDirectory()) {
    console.error(`dist is not a directory: ${DIST}`);
    process.exit(2);
  }
  const pageFiles = await walk(DIST, ".html");
  if (!pageFiles.length) {
    console.error(`no HTML pages under ${DIST}`);
    process.exit(2);
  }

  // Authenticate for guarded dashboard pages when asked to.
  let cookie = process.env.CSP_SWEEP_COOKIE ?? "";
  if (!cookie && process.env.CSP_SWEEP_PASSWORD) {
    const res = await request("POST", `${BASE}/api/auth/login`, {
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ password: process.env.CSP_SWEEP_PASSWORD }),
    }).catch((e) => { console.error(`login request failed: ${e.message}`); process.exit(2); });
    const setCookie = res.headers["set-cookie"]?.[0] ?? "";
    cookie = setCookie.split(";")[0];
    if (res.status !== 200 || !cookie) {
      console.error(`login failed: HTTP ${res.status}`);
      process.exit(2);
    }
  }
  const authHeaders = cookie ? { cookie } : {};

  // Crawl every built page from the server (not from disk: the
  // headers are part of what is being swept).
  const pages = [];
  for (const file of pageFiles) {
    const rel = path.relative(DIST, file).split(path.sep).join("/");
    const url = `${BASE}/${rel}`;
    let res;
    try {
      res = await request("GET", url, { headers: authHeaders });
    } catch (e) {
      console.error(`cannot reach ${BASE}: ${e.message}`);
      process.exit(2);
    }
    const html = res.body.toString("utf8");
    const { elements, inlineScripts } = scanHtml(html);
    pages.push({ rel, url, res, html, elements, inlineScripts });
  }

  // Union of inline-script hashes across the dist: the set a
  // soft-navigation clone can execute under any initial document.
  const unionHashes = new Set();
  const pagesWithInlineModule = [];
  for (const page of pages) {
    // Round 39: an inline-module page without the view-transitions
    // meta (callback.html opts out of ClientRouter) forces a full
    // page load, so the router's data: flush can never fire for it.
    const softNavigable = page.html.includes("astro-view-transitions-enabled");
    for (const s of page.inlineScripts) {
      if (HASHABLE_SCRIPT_TYPES.has(s.type)) unionHashes.add(scriptHash(s.body));
      if (s.type === "module" && softNavigable) pagesWithInlineModule.push(page.rel);
    }
  }

  const assetUrls = new Set(); // same-origin script/style/icon to verify
  let inlineScriptCount = 0, inlineStyleCount = 0, handlerCount = 0;

  for (const page of pages) {
    const { rel, res } = page;
    if (res.status !== 200) {
      violate(rel, "unreachable",
        `HTTP ${res.status}` +
        (res.headers.location ? ` -> ${res.headers.location[0]}` : "") +
        " (guarded? set CSP_SWEEP_PASSWORD/CSP_SWEEP_COOKIE)");
      continue;
    }
    if (res.headers["content-security-policy"]) {
      violate(rel, "enforcing-header",
        "Content-Security-Policy present; rollout is report-only");
    }
    const roValues = res.headers["content-security-policy-report-only"] ?? [];
    if (roValues.length !== 2) {
      violate(rel, "report-only-count",
        `expected 2 report-only policies, got ${roValues.length}`);
      continue;
    }
    const [phase1, phase2] = roValues.map(parsePolicy);
    // Phase 2 must differ from phase 1 only in script-src, and
    // must have dropped 'unsafe-inline' there.
    const p2Script = phase2.get("script-src") ?? [];
    if (p2Script.includes("'unsafe-inline'")) {
      violate(rel, "phase2-unsafe-inline", "phase-2 script-src keeps 'unsafe-inline'");
    }
    for (const [directive, sources] of phase1) {
      if (directive === "script-src") continue;
      const other = phase2.get(directive) ?? [];
      if (JSON.stringify(other) !== JSON.stringify(sources)) {
        violate(rel, "phase2-drift", `${directive} differs between phase 1 and 2`);
      }
    }

    // Inline scripts: phase 1 allows via 'unsafe-inline'; phase 2
    // needs the hash — for this page's scripts and, because of
    // ClientRouter cloning, for every dist page's scripts.
    for (const s of page.inlineScripts) {
      if (!HASHABLE_SCRIPT_TYPES.has(s.type)) continue;
      inlineScriptCount++;
      const hash = scriptHash(s.body);
      if (!p2Script.includes(hash)) {
        violate(rel, "phase2-inline-script", `hash ${hash} not in phase-2 script-src`);
      }
    }
    for (const hash of unionHashes) {
      if (!p2Script.includes(hash)) {
        violate(rel, "phase2-cross-page",
          `dist inline-script hash ${hash} missing; ClientRouter soft ` +
          "navigation from this page would report (and enforcement " +
          "would block the cloned script)");
      }
    }

    for (const el of page.elements) {
      // Inline event handlers / javascript: URLs: allowed by
      // phase 1, reported by phase 2 (script-src-attr/-elem fall
      // back to script-src).
      for (const [attr, value] of el.attrs) {
        if (/^on[a-z]+$/.test(attr)) {
          handlerCount++;
          violate(rel, "inline-handler", `<${el.name} ${attr}=...> reports under phase 2`);
        }
        if ((attr === "href" || attr === "src" || attr === "action") &&
            /^\s*javascript:/i.test(value)) {
          violate(rel, "javascript-url", `<${el.name} ${attr}="javascript:..."> reports under phase 2`);
        }
      }
      if (el.name === "style") {
        inlineStyleCount++;
        const styleSrc = sourcesFor(phase2, "style-src") ?? [];
        if (!styleSrc.includes("'unsafe-inline'")) {
          violate(rel, "inline-style", "<style> not covered by style-src");
        }
      }
      if (el.attrs.has("style")) {
        const styleSrc = sourcesFor(phase2, "style-src") ?? [];
        if (!styleSrc.includes("'unsafe-inline'")) {
          violate(rel, "inline-style-attr", `<${el.name} style=...> not covered`);
        }
      }
      const resource = resourceDirective(el);
      if (resource) {
        const [directive, raw] = resource;
        let url;
        try { url = new URL(raw, page.url); } catch { continue; }
        for (const [label, policy] of [["phase1", phase1], ["phase2", phase2]]) {
          const sources = sourcesFor(policy, directive, !NO_FALLBACK.has(directive));
          if (!urlAllowed(sources, url)) {
            violate(rel, `${label}-${directive}`,
              `<${el.name}> loads ${raw} (resolved ${url.href})`);
          }
        }
        if (url.origin === baseUrl.origin &&
            ["script-src", "style-src", "img-src", "font-src"].includes(directive)) {
          assetUrls.add(url.href);
        }
      }
      // srcset candidates are img-src loads too.
      if (el.attrs.has("srcset")) {
        for (const candidate of el.attrs.get("srcset").split(",")) {
          const raw = candidate.trim().split(/\s+/)[0];
          if (!raw) continue;
          const url = new URL(raw, page.url);
          if (!urlAllowed(sourcesFor(phase2, "img-src"), url)) {
            violate(rel, "phase2-img-src", `srcset loads ${raw}`);
          }
        }
      }
    }
  }

  // Referenced same-origin assets must actually serve; CSS url()
  // references are img/font loads under the page policy.
  const cssUrls = [];
  for (const asset of [...assetUrls].sort()) {
    const res = await request("GET", asset, { headers: authHeaders });
    if (res.status !== 200) {
      violate(asset, "asset-status", `referenced asset serves HTTP ${res.status}`);
      continue;
    }
    if (asset.endsWith(".css")) cssUrls.push([asset, res.body.toString("utf8")]);
  }
  // Evaluate CSS references against a representative page policy
  // (all pages share directives except script-src hashes).
  const sample = pages.find((p) => p.res.status === 200);
  const samplePhase2 = sample
    ? parsePolicy(sample.res.headers["content-security-policy-report-only"][1])
    : null;
  if (samplePhase2) {
    for (const [cssUrl, css] of cssUrls) {
      for (const m of css.matchAll(/url\(\s*['"]?([^'")]+)['"]?\s*\)/g)) {
        const raw = m[1].trim();
        if (!raw || raw.startsWith("#")) continue;
        const url = new URL(raw, cssUrl);
        const directive = /\.(woff2?|ttf|otf|eot)(\?|$)/i.test(url.pathname)
          ? "font-src" : "img-src";
        if (!urlAllowed(sourcesFor(samplePhase2, directive), url)) {
          violate(cssUrl, `css-${directive}`, `url(${raw.slice(0, 80)})`);
        }
      }
      if (/@import\s+['"]https?:/i.test(css)) {
        violate(cssUrl, "css-import", "external @import reports under style-src");
      }
    }
  }

  // Runtime loads hidden in JS bundles.
  const jsFiles = await walk(DIST, ".js");
  const connectSources = samplePhase2 ? sourcesFor(samplePhase2, "connect-src") : null;
  const workerSources = samplePhase2 ? sourcesFor(samplePhase2, "worker-src") : null;
  for (const file of jsFiles) {
    const rel = path.relative(DIST, file).split(path.sep).join("/");
    const js = await readFile(file, "utf8");
    if (/\beval\s*\(/.test(js)) {
      violate(rel, "bundle-eval", "eval() reports under script-src (no 'unsafe-eval')");
    }
    for (const m of js.matchAll(/(?<![\w$.])(?:new\s+)?Function\s*\(\s*(['"])(.*?)\1/g)) {
      if (m[2] === "return this") {
        note(rel, "bundle-function-dead",
          'Function("return this") global-this fallback; unreachable ' +
          "where globalThis/self exist (all supported browsers)");
      } else {
        violate(rel, "bundle-function", `Function(${JSON.stringify(m[2].slice(0, 40))}) is eval-class`);
      }
    }
    for (const m of js.matchAll(/\b(?:fetch|EventSource|WebSocket)\s*\(\s*[`"'](https?:\/\/[^`"']+)/g)) {
      const url = new URL(m[1]);
      if (!urlAllowed(connectSources, url)) {
        violate(rel, "bundle-connect", `absolute connect target ${m[1].slice(0, 80)}`);
      }
    }
    for (const m of js.matchAll(/\bWorker\s*\(\s*[`"'](https?:\/\/[^`"']+)/g)) {
      const url = new URL(m[1]);
      if (!urlAllowed(workerSources, url)) {
        violate(rel, "bundle-worker", `absolute worker target ${m[1].slice(0, 80)}`);
      }
    }
    if (/\bimport\s*\(\s*[`"']https?:\/\//.test(js)) {
      violate(rel, "bundle-import", "dynamic import of absolute URL reports under script-src");
    }
    // Monaco's loader ships a jsDelivr default that our config
    // overrides with the bundled instance (MonacoEditor.tsx
    // loader.config({ monaco })); the string alone loads nothing.
    if (js.includes("cdn.jsdelivr.net")) {
      note(rel, "bundle-cdn-default",
        "jsDelivr string present (Monaco loader default); unused " +
        "while loader.config({ monaco }) injects the local bundle");
    }
    if (js.includes('src="data:application/javascript,"')) {
      if (pagesWithInlineModule.length) note(rel, "router-data-module",
        "ClientRouter inserts a data: module script after soft " +
        "navigation when the destination has an unseen inline " +
        "module script; script-src allows no data: in either " +
        `phase. Soft-navigable pages with inline module scripts: ${pagesWithInlineModule.join(", ")}`);
    }
  }

  const summary = {
    base: BASE,
    dist: DIST,
    pagesSwept: pages.length,
    pagesOk: pages.filter((p) => p.res.status === 200).length,
    inlineScripts: inlineScriptCount,
    distinctInlineScriptHashes: unionHashes.size,
    inlineStyles: inlineStyleCount,
    inlineHandlers: handlerCount,
    assetsChecked: assetUrls.size,
    cssChecked: cssUrls.length,
    jsBundlesScanned: jsFiles.length,
    violations,
    notes,
  };
  if (JSON_OUT) {
    console.log(JSON.stringify(summary, null, 2));
  } else {
    console.log(
      `CSP soak sweep: ${summary.pagesOk}/${summary.pagesSwept} pages served, ` +
      `${inlineScriptCount} inline scripts (${unionHashes.size} distinct hashes), ` +
      `${inlineStyleCount} inline styles, ${handlerCount} inline handlers, ` +
      `${assetUrls.size} assets, ${cssUrls.length} CSS, ${jsFiles.length} JS bundles`,
    );
    for (const n of notes) console.log(`  note [${n.class}] ${n.where}: ${n.detail}`);
    for (const v of violations) console.log(`  VIOLATION [${v.class}] ${v.page}: ${v.detail}`);
    console.log(violations.length
      ? `FAIL: ${violations.length} violation(s)`
      : "OK: no CSP report-only violations");
  }
  process.exit(violations.length ? 1 : 0);
}

main().catch((e) => {
  console.error(`sweep failed: ${e.stack ?? e}`);
  process.exit(2);
});
