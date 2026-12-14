/**
 * i18n runtime audit (round 41): node types beyond text nodes.
 *
 * The runtime translator (web/src/i18n/runtime.ts) only walked text
 * nodes and only observed childList mutations, so:
 *  - placeholder / title / aria-label / alt attributes were never
 *    translated (180+206+299+45 usages in web/src; many values are
 *    already literal-map keys, e.g. "Clear search", "Message AI"),
 *  - an in-place text update by the framework (React reuses the
 *    node) was not re-translated until the next route/locale reload
 *    pass, because characterData was not observed,
 *  - an in-place attribute update likewise stayed in English.
 *
 * This runs the real runtime against a minimal fake DOM (no jsdom in
 * this repo, same approach as ariaLiveRegions.test.ts): init in
 * Spanish, simulate MutationObserver records for added nodes /
 * characterData / attribute changes, then switch es -> en -> fr and
 * prove originals are restored / re-translated from the stored
 * English (no double translation, no stale revert of app updates).
 * `value` must never be translated: it is user/data, not copy.
 *
 * Run with: node --test web/tests/i18nRuntimeAttributes.test.ts
 */
import { test } from "node:test";
import { register } from "node:module";
import assert from "node:assert/strict";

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
  removeAttribute(name: string) {
    this.attrs.delete(name);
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
    Generated: "Generado",
    "All Providers": "Todos los proveedores",
    Delete: "Eliminar",
    "Wait {0}s": "Espera {0}s",
    "Manage your {0} providers": "Gestiona tus proveedores de {0}",
  },
  fr: {
    Providers: "Fournisseurs",
    "Total Models": "Total des modèles",
    "Clear search": "Effacer la recherche",
    "Message AI": "Message à l'IA",
    "Move up": "Monter",
    Generated: "Généré",
    "All Providers": "Tous les fournisseurs",
    Delete: "Supprimer",
  },
};

const body = el("BODY");
const heading = el("H1", {}, [text("Providers")]);
const search = el("INPUT", {
  placeholder: "Message AI",
  "aria-label": "Clear search",
  value: "Providers", // user/data: must never be translated
});
const moveBtn = el("BUTTON", { title: "Move up" }, [text("Delete")]);
const img = el("IMG", { alt: "Generated" });
const select = el("SELECT", {}, [
  el("OPTION", { value: "all" }, [text("All Providers")]),
]);
const skipped = el("DIV", { "data-i18n-skip": "true" }, [
  el("INPUT", { placeholder: "Message AI" }),
  text("Providers"),
]);
body.appendChild(heading);
body.appendChild(search);
body.appendChild(moveBtn);
body.appendChild(img);
body.appendChild(select);
body.appendChild(skipped);

let cookie = "locale=es";
let observerCallback: ((mutations: unknown[]) => void) | null = null;
let observeOptions: Record<string, unknown> | null = null;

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
  observe(_target: unknown, options: Record<string, unknown>) {
    observeOptions = options;
  }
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

test("init translates attributes, option text, and respects data-i18n-skip", () => {
  assert.equal((heading.childNodes[0] as FakeText).nodeValue, "Proveedores");
  assert.equal(search.getAttribute("placeholder"), "Mensaje a la IA");
  assert.equal(search.getAttribute("aria-label"), "Borrar búsqueda");
  assert.equal(moveBtn.getAttribute("title"), "Mover hacia arriba");
  assert.equal(img.getAttribute("alt"), "Generado");
  const option = select.childNodes[0] as FakeElement;
  assert.equal((option.childNodes[0] as FakeText).nodeValue, "Todos los proveedores");
  assert.equal(option.getAttribute("value"), "all");
  // value is user/data, never copy:
  assert.equal(search.getAttribute("value"), "Providers");
  // skipped subtree untouched, attributes included:
  const skippedInput = skipped.childNodes[0] as FakeElement;
  assert.equal(skippedInput.getAttribute("placeholder"), "Message AI");
  assert.equal((skipped.childNodes[1] as FakeText).nodeValue, "Providers");
});

test("translate preserves surrounding whitespace", () => {
  // Still Spanish here (init locale).
  assert.equal(runtime.translate(" Providers "), " Proveedores ");
  assert.equal(runtime.translate("Providers"), "Proveedores");
});

test("translate substitutes {n} placeholders into the full sentence", () => {
  // Still Spanish here (init locale). Round-49 full-sentence keys:
  // the locale controls word order around the dynamic values.
  assert.equal(runtime.translate("Wait {0}s", 5), "Espera 5s");
  assert.equal(
    runtime.translate("Manage your {0} providers", "Video"),
    "Gestiona tus proveedores de Video",
  );
  // Missing translation still substitutes into the English key,
  // and a placeholder without an argument is left as-is.
  assert.equal(runtime.translate("Jump to {0}", "OpenAI"), "Jump to OpenAI");
  assert.equal(runtime.translate("Wait {0}s"), "Espera {0}s");
});

test("observer watches characterData and translatable attributes", () => {
  assert.equal(observeOptions?.childList, true);
  assert.equal(observeOptions?.subtree, true);
  assert.equal(observeOptions?.characterData, true);
  assert.equal(observeOptions?.attributes, true);
  const filter = observeOptions?.attributeFilter as string[];
  for (const name of ["placeholder", "title", "aria-label", "alt"]) {
    assert.ok(filter.includes(name), `attributeFilter includes ${name}`);
  }
  assert.ok(!filter.includes("value"), "value is not observed/translated");
});

test("dynamically added subtree: text and attributes translated", () => {
  const added = el("DIV", { title: "Move up" }, [
    el("INPUT", { placeholder: "Message AI" }),
    text("Providers"),
  ]);
  body.appendChild(added);
  fire([{ type: "childList", addedNodes: [added] }]);
  assert.equal(added.getAttribute("title"), "Mover hacia arriba");
  assert.equal(
    (added.childNodes[0] as FakeElement).getAttribute("placeholder"),
    "Mensaje a la IA",
  );
  assert.equal((added.childNodes[1] as FakeText).nodeValue, "Proveedores");
});

test("in-place framework updates are adopted and translated, not left English", () => {
  // React rewrites the heading text node and the button title in place.
  const headingText = heading.childNodes[0] as FakeText;
  headingText.nodeValue = "Total Models";
  fire([{ type: "characterData", target: headingText }]);
  assert.equal(headingText.nodeValue, "Total de modelos");

  moveBtn.setAttribute("title", "Delete");
  fire([{ type: "attributes", target: moveBtn, attributeName: "title" }]);
  assert.equal(moveBtn.getAttribute("title"), "Eliminar");

  // Our own writes echo back as mutations: must be a no-op (no loop,
  // no double translation of the already-translated value).
  fire([{ type: "characterData", target: headingText }]);
  fire([{ type: "attributes", target: moveBtn, attributeName: "title" }]);
  assert.equal(headingText.nodeValue, "Total de modelos");
  assert.equal(moveBtn.getAttribute("title"), "Eliminar");
});

test("locale switch back to English restores originals everywhere", async () => {
  cookie = "locale=en";
  await runtime.reloadTranslations();
  assert.equal(
    (heading.childNodes[0] as FakeText).nodeValue,
    "Total Models",
    "adopted in-place update is the original, not the stale first text",
  );
  assert.equal(search.getAttribute("placeholder"), "Message AI");
  assert.equal(search.getAttribute("aria-label"), "Clear search");
  assert.equal(moveBtn.getAttribute("title"), "Delete");
  assert.equal(img.getAttribute("alt"), "Generated");
  const option = select.childNodes[0] as FakeElement;
  assert.equal((option.childNodes[0] as FakeText).nodeValue, "All Providers");
  assert.equal(search.getAttribute("value"), "Providers");
});

test("switching es -> fr re-translates the stored original (no double translation)", async () => {
  cookie = "locale=es";
  await runtime.reloadTranslations();
  assert.equal(search.getAttribute("placeholder"), "Mensaje a la IA");
  cookie = "locale=fr";
  await runtime.reloadTranslations();
  assert.equal(search.getAttribute("placeholder"), "Message à l'IA");
  assert.equal(
    (heading.childNodes[0] as FakeText).nodeValue,
    "Total des modèles",
  );
  assert.equal(moveBtn.getAttribute("title"), "Supprimer");
  // And back again, repeatedly:
  cookie = "locale=en";
  await runtime.reloadTranslations();
  assert.equal(search.getAttribute("placeholder"), "Message AI");
  cookie = "locale=es";
  await runtime.reloadTranslations();
  assert.equal(search.getAttribute("placeholder"), "Mensaje a la IA");
});

test("removed attribute clears tracking; re-added English translates again", () => {
  img.removeAttribute("alt");
  fire([{ type: "attributes", target: img, attributeName: "alt" }]);
  assert.equal(img.getAttribute("alt"), null);
  img.setAttribute("alt", "Generated");
  fire([{ type: "attributes", target: img, attributeName: "alt" }]);
  assert.equal(img.getAttribute("alt"), "Generado");
});
