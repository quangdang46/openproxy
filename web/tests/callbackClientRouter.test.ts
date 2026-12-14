/**
 * Callback ClientRouter guard (round 39): CSP latent issue from
 * the round-38 soak sweep (docs/csp-rollout.md finding 3).
 *
 * Astro processes a plain `<script>` in a page into an inline
 * *module* script in the built HTML. After a ClientRouter soft
 * navigation whose destination has an unseen inline module, the
 * router inserts `<script type="module"
 * src="data:application/javascript,">` to flush module
 * execution. CSP `script-src` allows `data:` in neither the
 * phase-1 nor the phase-2 (inline-script hash) report-only
 * policy, so that insertion would report today and be blocked
 * once phase 2 is enforced. Adding `data:` to `script-src` is
 * not an acceptable fix (it would allow any injected `data:`
 * script).
 *
 * The callback page is the only page with a processed inline
 * script, and it is an OAuth popup that is always a full load,
 * so it opts out of ClientRouter (`clientRouter={false}` in
 * Layout.astro). Without the router's
 * `astro-view-transitions-enabled` meta on the destination,
 * Astro's router delegates to a full page load, the callback
 * module runs under its own document policy (its hash is in
 * the phase-2 set), and no `data:` script is inserted.
 *
 * Source pins, following the ariaLiveRegions guard pattern:
 * the opt-out cannot silently regress, the router stays on by
 * default for every other page, and any future page that gains
 * a processed inline script must opt out the same way (or make
 * the script `is:inline`, which stays a classic inline script
 * covered by its phase-2 hash).
 *
 * Run with: node --test web/tests/callbackClientRouter.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const WEB = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SRC = path.join(WEB, "src");

function read(rel: string): string {
  return readFileSync(path.join(SRC, rel), "utf8");
}

function astroPages(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...astroPages(full));
    else if (entry.name.endsWith(".astro")) out.push(full);
  }
  return out;
}

/**
 * Opening tags of processed inline scripts: `<script>` without
 * `is:inline` (Astro leaves those as classic inline scripts)
 * and without `src` (external chunk, covered by 'self').
 * Comment mentions of `<script>` are not tags with a body, so
 * require the tag to be followed by script content, not prose:
 * in practice page comments write `<script>` inline in a
 * sentence, while a real block starts a line (modulo indent).
 */
function processedInlineScripts(src: string): string[] {
  const tags: string[] = [];
  for (const m of src.matchAll(/^[ \t]*<script\b([^>]*)>/gm)) {
    const attrs = m[1];
    if (/\bis:inline\b/.test(attrs)) continue;
    if (/\bsrc\s*=/.test(attrs)) continue;
    tags.push(m[0].trim());
  }
  return tags;
}

test("callback page opts out of ClientRouter", () => {
  const callback = read("pages/callback.astro");
  assert.match(
    callback,
    /<Layout\b[^>]*\bclientRouter=\{false\}/,
    "callback.astro must render <Layout clientRouter={false}>: " +
      "its inline module script plus ClientRouter is the CSP " +
      "data:-module latent issue",
  );
  // The premise: the callback relay logic really is a processed
  // inline script (inline module in the built page). If this
  // ever becomes is:inline/external, revisit the opt-out
  // deliberately instead of letting this guard go stale.
  assert.ok(
    processedInlineScripts(callback).length > 0,
    "callback.astro no longer has a processed inline script; " +
      "revisit the ClientRouter opt-out and this guard",
  );
});

test("Layout gates ClientRouter on the prop, on by default", () => {
  const layout = read("layouts/Layout.astro");
  assert.match(
    layout,
    /clientRouter\s*=\s*true/,
    "Layout must default clientRouter to true so every other " +
      "page keeps soft navigation",
  );
  assert.match(
    layout,
    /\{\s*clientRouter\s*&&\s*<ClientRouter\s*\/>\s*\}/,
    "Layout must render <ClientRouter /> only when the " +
      "clientRouter prop is on (an unconditional router " +
      "reintroduces the callback CSP issue)",
  );
  assert.equal(
    layout.match(/<ClientRouter\b/g)?.length,
    1,
    "exactly one ClientRouter render site in Layout",
  );
});

test("no other page opts out, and processed-script pages must", () => {
  for (const file of astroPages(path.join(SRC, "pages"))) {
    const rel = path.relative(SRC, file);
    const src = readFileSync(file, "utf8");
    const optsOut = /\bclientRouter=\{false\}/.test(src);
    if (rel !== path.join("pages", "callback.astro")) {
      assert.ok(
        !optsOut,
        `${rel} opts out of ClientRouter; only the callback ` +
          "page may (soft navigation is the dashboard default)",
      );
    }
    if (processedInlineScripts(src).length > 0) {
      assert.ok(
        optsOut,
        `${rel} has a processed inline script (inline module ` +
          "in the built page) but keeps ClientRouter: soft " +
          "navigation to it would insert the router's data: " +
          "module flush script, which CSP script-src blocks. " +
          "Opt out with clientRouter={false} or use is:inline.",
      );
    }
  }
});
