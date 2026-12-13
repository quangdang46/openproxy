/**
 * Aria residuals guard (round 30): inline role=alert, clipboard live
 * region, drawer/modal inert background.
 *
 * Behavioral half runs the real inertBackground/announceCopy against a
 * minimal fake DOM (no jsdom in this repo): background siblings flip
 * inert and restore, live-region/overlay siblings are exempt, stacked
 * dialogs compose, and the clipboard announcer is a single polite
 * role=status node that re-announces repeat copies.
 *
 * Source half pins the sweep so it cannot silently regress: every
 * cli-tool message banner announces (status/alert by type), every
 * inline `{error && …}` / `{xError && …}` region carries role=alert
 * (or is the LoadError component, which does), direct clipboard
 * writes announce, and the mobile nav drawer keeps its modal-dialog
 * semantics + inert wiring.
 *
 * Run with: node --test web/tests/ariaLiveRegions.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const WEB = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SRC = path.join(WEB, "src");

// --- minimal fake DOM -------------------------------------------------
class FakeElement {
  children: FakeElement[] = [];
  parentElement: FakeElement | null = null;
  inert = false;
  textContent = "";
  style: Record<string, string> = {};
  attrs = new Map<string, string>();
  tagName: string;
  constructor(tagName = "DIV") {
    this.tagName = tagName;
  }
  appendChild(child: FakeElement) {
    child.parentElement = this;
    this.children.push(child);
    return child;
  }
  setAttribute(name: string, value: string) {
    this.attrs.set(name, value);
  }
  hasAttribute(name: string) {
    return this.attrs.has(name);
  }
  contains(node: unknown): boolean {
    if (node === this) return true;
    return this.children.some((c) => c.contains(node));
  }
}

const body = new FakeElement("BODY");
(globalThis as any).HTMLElement = FakeElement;
(globalThis as any).document = {
  body,
  createElement: (tag: string) => new FakeElement(tag.toUpperCase()),
  contains: (node: unknown) => body.contains(node),
};

// Import after the DOM globals exist (modules touch document lazily,
// but keep the order honest).
const { inertBackground } = await import(
  "../src/shared/hooks/useDialogFocus.ts"
);
const { announceCopy } = await import(
  "../src/shared/hooks/useCopyToClipboard.ts"
);

function el(parent: FakeElement, attrs: Record<string, string> = {}) {
  const node = new FakeElement();
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  parent.appendChild(node);
  return node;
}

test("inertBackground inerts ancestors' siblings and restores only its own", () => {
  const app = el(body);
  const main = el(app);
  const toast = el(app, { "data-live-region": "true" });
  const wrapper = el(main); // dialog wrapper (overlay + panel)
  const pageContent = el(main);
  const alreadyInert = el(app);
  alreadyInert.inert = true; // flipped by an outer dialog

  const restore = inertBackground(wrapper as any);
  assert.equal(pageContent.inert, true, "page sibling of wrapper inert");
  assert.equal(main.inert, false, "ancestor itself untouched");
  assert.equal(wrapper.inert, false, "dialog root untouched");
  assert.equal(toast.inert, false, "live region exempt");
  // app is body's child: its siblings (announcer etc.) flip too, but
  // nothing inside the dialog does.
  restore();
  assert.equal(pageContent.inert, false, "restored on close");
  assert.equal(alreadyInert.inert, true, "pre-inert element not restored");
  alreadyInert.inert = false;
});

test("inertBackground exempts the click-to-close overlay sibling", () => {
  const root = el(body);
  const overlay = el(root, { "data-dialog-overlay": "true" });
  const drawer = el(root);
  const main = el(root);
  const restore = inertBackground(drawer as any);
  assert.equal(main.inert, true);
  assert.equal(overlay.inert, false, "overlay must stay clickable");
  restore();
  assert.equal(main.inert, false);
});

test("stacked dialogs compose: inner restore keeps outer inert", () => {
  const root = el(body);
  const page = el(root);
  const outerPanel = el(root);
  const outerContent = el(outerPanel);
  const innerWrapper = el(outerPanel);

  const restoreOuter = inertBackground(outerPanel as any);
  assert.equal(page.inert, true);
  const restoreInner = inertBackground(innerWrapper as any);
  assert.equal(outerContent.inert, true, "outer content inert under inner");
  restoreInner();
  assert.equal(outerContent.inert, false);
  assert.equal(page.inert, true, "page still inert under outer dialog");
  restoreOuter();
  assert.equal(page.inert, false);
});

test("announceCopy: one polite status node, repeat copies re-announce", async () => {
  const before = body.children.length;
  announceCopy();
  const nodes = body.children.slice(before);
  assert.equal(nodes.length, 1, "announcer appended once");
  const node = nodes[0];
  assert.equal(node.attrs.get("role"), "status");
  assert.equal(node.attrs.get("aria-live"), "polite");
  assert.equal(node.attrs.get("data-live-region"), "true");
  await new Promise((r) => setTimeout(r, 60));
  assert.equal(node.textContent, "Copied");

  announceCopy();
  assert.equal(body.children.length, before + 1, "node reused, not duplicated");
  assert.equal(node.textContent, "", "cleared first so repeat re-announces");
  await new Promise((r) => setTimeout(r, 60));
  assert.equal(node.textContent, "Copied");

  announceCopy("Copy failed");
  await new Promise((r) => setTimeout(r, 60));
  assert.equal(node.textContent, "Copy failed");
});

// --- source guards ------------------------------------------------------
function tsxFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...tsxFiles(full));
    else if (entry.name.endsWith(".tsx")) out.push(full);
  }
  return out;
}

test("every inline error region announces via role=alert or LoadError", () => {
  const offenders: string[] = [];
  for (const file of tsxFiles(SRC)) {
    const lines = readFileSync(file, "utf8").split("\n");
    lines.forEach((line, i) => {
      const rel = `${path.relative(WEB, file)}:${i + 1}`;
      if (/\{\w*[Ee]rror && <(p|div|span) /.test(line) && !line.includes("role=")) {
        offenders.push(`${rel}: ${line.trim()}`);
      }
      if (/^\{\w*[Ee]rror && \($/.test(line.trim())) {
        const next = lines.slice(i + 1, i + 3).join("\n");
        if (!next.includes("role=") && !next.includes("LoadError")) {
          offenders.push(`${rel}: ${line.trim()} -> ${lines[i + 1]?.trim()}`);
        }
      }
    });
  }
  assert.deepEqual(offenders, []);
});

test("cli-tool message banners announce success as status, error as alert", () => {
  let banners = 0;
  for (const file of tsxFiles(path.join(SRC, "components", "cli-tools"))) {
    const src = readFileSync(file, "utf8");
    if (!src.includes("{message && (")) continue;
    banners += 1;
    assert.ok(
      src.includes('role={message.type === "success" ? "status" : "alert"}'),
      `${path.basename(file)} message banner missing live role`,
    );
  }
  assert.ok(banners >= 14, `expected >=14 message banners, found ${banners}`);
});

test("direct clipboard writes announce (hook is the only silent path)", () => {
  for (const file of tsxFiles(SRC)) {
    const src = readFileSync(file, "utf8");
    if (src.includes("navigator.clipboard.writeText")) {
      assert.ok(
        src.includes("announceCopy"),
        `${path.relative(WEB, file)} writes clipboard without announcing`,
      );
    }
  }
  const hook = readFileSync(
    path.join(SRC, "shared", "hooks", "useCopyToClipboard.ts"),
    "utf8",
  );
  assert.ok(hook.includes('announceCopy("Copy failed")'), "failure announced");
});

test("mobile nav drawer is a modal dialog with inert background", () => {
  const layout = readFileSync(
    path.join(SRC, "shared", "components", "layouts", "DashboardLayout.tsx"),
    "utf8",
  );
  assert.ok(layout.includes('role={sidebarOpen ? "dialog" : undefined}'));
  assert.ok(layout.includes('aria-modal={sidebarOpen ? "true" : undefined}'));
  assert.ok(layout.includes("inertBackground(mobileSidebarRef.current)"));
  assert.ok(layout.includes('data-live-region="true"'), "toast stack exempt");
  assert.ok(layout.includes('data-dialog-overlay="true"'), "overlay exempt");
  const focus = readFileSync(
    path.join(SRC, "shared", "hooks", "useDialogFocus.ts"),
    "utf8",
  );
  assert.ok(
    focus.includes("inertBackground(panel.parentElement ?? panel)"),
    "modals/drawers inert their background via useDialogFocus",
  );
});
