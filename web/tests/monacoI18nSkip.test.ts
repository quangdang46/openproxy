/**
 * Monaco i18n-skip guard (round 42).
 *
 * The runtime translator (web/src/i18n/runtime.ts) walks every text
 * node / translatable attribute under <body> and keeps watching via
 * MutationObserver. Monaco renders the user's document plus its own
 * UI (find widget, suggest/hover, context menu, aria labels) inside
 * the @monaco-editor/react wrapper <section>, and it mounts lazily
 * (TranslatorPageClient lazy-imports MonacoEditor), i.e. after the
 * initial i18n pass. Without an opt-out, any editor line or label
 * matching a literal-map key would be rewritten in place and the
 * observer would fight Monaco's re-renders on every keystroke.
 *
 * MonacoEditor.tsx therefore forces data-i18n-skip="true" onto the
 * wrapper via wrapperProps (the runtime's existing opt-out:
 * hasI18nSkip covers text and attributes, init pass, added nodes,
 * and in-place characterData/attribute mutations).
 *
 * Behavioral half runs the real runtime against a minimal fake DOM
 * (no jsdom in this repo, same approach as
 * i18nRuntimeAttributes.test.ts): a Monaco-shaped container whose
 * content deliberately matches translation keys is added after init,
 * mutated in place, and put through a locale switch — it must stay
 * byte-identical while a control heading outside it translates.
 * Source half pins the wiring so the skip cannot silently regress
 * and no second, unskipped @monaco-editor/react import sneaks in.
 *
 * Run with: node --test web/tests/monacoI18nSkip.test.ts
 */
import { test } from "node:test";
import { register } from "node:module";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const WEB = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SRC = path.join(WEB, "src");

// --- minimal fake DOM ---------------------------------------------------
class FakeText {
  nodeType = 3;
  parentElement: FakeElement | null = null;
  nodeValue: string;
  constructor(nodeValue: string) {
    this.nodeValue = nodeValue;
  }
}

class FakeElement {
  nodeType = 1;
  childNodes: Array<FakeElement | FakeText> = [];
  parentElement: FakeElement | null = null;
  attrs = new Map<string, string>();
  tagName: string;
  constructor(tagName: string) {
    this.tagName = tagName;
  }
  appendChild<T extends FakeElement | FakeText>(child: T): T {
    child.parentElement = this;
    this.childNodes.push(child);
    return child;
  }
  hasAttribute(name: string) {
    return this.attrs.has(name);
  }
  getAttribute(name: string) {
    return this.attrs.get(name) ?? null;
  }
  setAttribute(name: string, value: string) {
    this.attrs.set(name, value);
  }
  querySelectorAll(selector: string): FakeElement[] {
    const wanted = selector
      .split(",")
      .map((part) => part.trim().replace(/^\[|\]$/g, ""));
    const out: FakeElement[] = [];
    const walk = (el: FakeElement) => {
      for (const child of el.childNodes) {
        if (child instanceof FakeElement) {
          if (wanted.some((name) => child.hasAttribute(name))) out.push(child);
          walk(child);
        }
      }
    };
    walk(this);
    return out;
  }
}

function el(
  tag: string,
  attrs: Record<string, string> = {},
  children: Array<FakeElement | FakeText> = [],
): FakeElement {
  const node = new FakeElement(tag);
  for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value);
  for (const child of children) node.appendChild(child);
  return node;
}
const text = (value: string) => new FakeText(value);

const MAPS: Record<string, Record<string, string>> = {
  es: {
    Providers: "Proveedores",
    "Total Models": "Total de modelos",
    "Clear search": "Borrar búsqueda",
    "Message AI": "Mensaje a la IA",
    "Move up": "Mover hacia arriba",
    Delete: "Eliminar",
  },
  fr: {
    Providers: "Fournisseurs",
    "Total Models": "Total des modèles",
    "Clear search": "Effacer la recherche",
    "Message AI": "Message à l'IA",
    "Move up": "Monter",
    Delete: "Supprimer",
  },
};

// Control outside the editor: proves the translation pass is active.
const body = el("BODY");
const heading = el("H1", {}, [text("Providers")]);
body.appendChild(heading);

// Monaco-shaped DOM as @monaco-editor/react + monaco-editor render
// it: wrapper <section> (carries wrapperProps) > .monaco-editor >
// view lines (user document), find widget, aria textarea. Every
// string deliberately matches a literal-map key.
const editorLine = text("Providers");
const findInput = el("INPUT", {
  placeholder: "Clear search",
  "aria-label": "Message AI",
});
const findButton = el("BUTTON", { title: "Move up" }, [text("Delete")]);
const ariaTextarea = el("TEXTAREA", { "aria-label": "Providers" });
const monacoSection = el("SECTION", { "data-i18n-skip": "true" }, [
  el("DIV", { class: "monaco-editor" }, [
    el("DIV", { class: "view-lines" }, [
      el("DIV", { class: "view-line" }, [el("SPAN", {}, [editorLine])]),
    ]),
    el("DIV", { class: "find-widget" }, [findInput, findButton]),
    ariaTextarea,
  ]),
]);

let cookie = "locale=es";
let observerCallback: ((mutations: unknown[]) => void) | null = null;

(globalThis as any).window = globalThis;
(globalThis as any).Node = { TEXT_NODE: 3, ELEMENT_NODE: 1 };
(globalThis as any).NodeFilter = { SHOW_TEXT: 4 };
(globalThis as any).document = {
  body,
  get cookie() {
    return cookie;
  },
  createTreeWalker(root: FakeElement) {
    const nodes: FakeText[] = [];
    const walk = (node: FakeElement) => {
      for (const child of node.childNodes) {
        if (child instanceof FakeText) nodes.push(child);
        else walk(child);
      }
    };
    walk(root);
    let i = 0;
    return { nextNode: () => nodes[i++] ?? null };
  },
};
(globalThis as any).MutationObserver = class {
  constructor(callback: (mutations: unknown[]) => void) {
    observerCallback = callback;
  }
  observe() {}
};
(globalThis as any).fetch = async (url: string) => {
  const locale = url.split("/").pop()!.replace(".json", "");
  return { json: async () => MAPS[locale] ?? {} };
};

// runtime.ts uses extensionless bundler imports ("./config"); teach
// node's resolver to append .ts so the real module loads under
// `node --test` (no jsdom/bundler in the unit suite).
register(
  "data:text/javascript," +
    encodeURIComponent(`
      export async function resolve(specifier, context, next) {
        if (specifier.startsWith(".") && !specifier.split("/").pop().includes(".")) {
          try { return await next(specifier + ".ts", context); } catch {}
        }
        return next(specifier, context);
      }
    `),
);
const runtime = await import("../src/i18n/runtime.ts");
await runtime.initRuntimeI18n();

function fire(mutations: unknown[]) {
  assert.ok(observerCallback, "observer registered");
  observerCallback!(mutations);
}

function assertMonacoUntouched(line: string, buttonTitle: string) {
  assert.equal(editorLine.nodeValue, line, "editor document line untouched");
  assert.equal(findInput.getAttribute("placeholder"), "Clear search");
  assert.equal(findInput.getAttribute("aria-label"), "Message AI");
  assert.equal(findButton.getAttribute("title"), buttonTitle);
  assert.equal((findButton.childNodes[0] as FakeText).nodeValue, "Delete");
  assert.equal(ariaTextarea.getAttribute("aria-label"), "Providers");
}

test("lazily mounted Monaco container is skipped, control still translates", () => {
  assert.equal(
    (heading.childNodes[0] as FakeText).nodeValue,
    "Proveedores",
    "control heading translated: pass is active",
  );
  // Monaco mounts after init (lazy import): added-node path.
  body.appendChild(monacoSection);
  fire([{ type: "childList", addedNodes: [monacoSection] }]);
  assertMonacoUntouched("Providers", "Move up");
});

test("in-place Monaco mutations (typing, widget updates) are skipped", () => {
  // Monaco re-renders the line in place as the user types.
  editorLine.nodeValue = "Total Models";
  fire([{ type: "characterData", target: editorLine }]);
  // Find widget retitles its button in place.
  findButton.setAttribute("title", "Delete");
  fire([{ type: "attributes", target: findButton, attributeName: "title" }]);
  assertMonacoUntouched("Total Models", "Delete");
});

test("locale switch re-processes body but leaves Monaco untouched", async () => {
  cookie = "locale=fr";
  await runtime.reloadTranslations();
  assert.equal(
    (heading.childNodes[0] as FakeText).nodeValue,
    "Fournisseurs",
    "control re-translated on locale switch",
  );
  assertMonacoUntouched("Total Models", "Delete");
});

test("MonacoEditor forces data-i18n-skip on the editor wrapper", () => {
  const src = readFileSync(path.join(SRC, "components/MonacoEditor.tsx"), "utf8");
  assert.match(
    src,
    /wrapperProps=\{\{\s*\.\.\.props\.wrapperProps,\s*"data-i18n-skip":\s*"true"\s*\}\}/,
    "skip forced after caller wrapperProps so it cannot be dropped",
  );
  assert.doesNotMatch(
    src,
    /export default Editor;/,
    "raw @monaco-editor/react Editor must not be re-exported unskipped",
  );
});

test("no other source file imports @monaco-editor/react unskipped", () => {
  const offenders: string[] = [];
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (/\.(ts|tsx|astro)$/.test(entry.name)) {
        if (readFileSync(full, "utf8").includes("@monaco-editor/react")) {
          offenders.push(path.relative(SRC, full));
        }
      }
    }
  };
  walk(SRC);
  assert.deepEqual(offenders, ["components/MonacoEditor.tsx"]);
});
