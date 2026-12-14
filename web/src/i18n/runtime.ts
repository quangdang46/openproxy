"use client";

import { DEFAULT_LOCALE, LOCALE_COOKIE, normalizeLocale } from "./config";
import { nextTrackedText } from "./trackedText";
import {
  TRANSLATABLE_ATTRIBUTES,
  nextTrackedAttribute,
  type TrackedAttribute,
} from "./trackedAttributes";

let translationMap: Record<string, string> = {};
let currentLocale = DEFAULT_LOCALE;
let reloadCallbacks: Array<() => void> = [];
let observer: MutationObserver | null = null;

// Read locale from cookie
function getLocaleFromCookie(): string {
  if (typeof document === "undefined") return DEFAULT_LOCALE;
  const cookie = document.cookie
    .split(";")
    .find((c) => c.trim().startsWith(`${LOCALE_COOKIE}=`));
  const value = cookie ? decodeURIComponent(cookie.split("=")[1]) : DEFAULT_LOCALE;
  return normalizeLocale(value);
}

// Load translation map
async function loadTranslations(locale: string): Promise<void> {
  if (locale === "en") {
    translationMap = {};
    return;
  }
  
  try {
    const response = await fetch(`/i18n/literals/${locale}.json`);
    translationMap = await response.json();
  } catch (err) {
    console.error("Failed to load translations:", err);
    translationMap = {};
  }
}

// Translate text - exported for use in components.
// Full-sentence keys may carry positional placeholders ("Wait {0}s",
// "Manage your {0} providers"): pass the dynamic values as extra
// arguments and they are substituted into the translated sentence,
// so each locale controls word order instead of the call site
// concatenating translated fragments around the values. The locale
// files must keep the same {n} placeholders as the English key
// (check-i18n.mjs enforces placeholder parity for core keys); a
// placeholder with no matching argument is left as-is.
export function translate(
  text: string,
  ...values: Array<string | number>
): string {
  if (!text || typeof text !== "string") return text;
  const trimmed = text.trim();
  if (!trimmed) return text;
  const translated =
    currentLocale === "en" ? trimmed : translationMap[trimmed];
  if (!translated && values.length === 0) return text;
  let result = translated ?? trimmed;
  if (values.length > 0) {
    result = result.replace(/\{(\d+)\}/g, (match, index: string) => {
      const value = values[Number(index)];
      return value === undefined ? match : String(value);
    });
  }
  if (currentLocale === "en" && values.length === 0) return text;
  // Preserve surrounding whitespace: an inline text node like
  // " Providers " must not lose its spacing when translated.
  const leading = text.slice(0, text.length - text.trimStart().length);
  const trailing = text.slice(text.trimEnd().length);
  return leading + result + trailing;
}

// Get current locale - exported for use in components
export function getCurrentLocale(): string {
  return currentLocale;
}

// Register callback for locale changes
export function onLocaleChange(callback: () => void): () => void {
  reloadCallbacks.push(callback);
  return () => {
    reloadCallbacks = reloadCallbacks.filter(cb => cb !== callback);
  };
}

// Skip if the element or any ancestor has data-i18n-skip attribute
function hasI18nSkip(element: Element | null): boolean {
  let current: Element | null = element;
  while (current) {
    if (current.hasAttribute && current.hasAttribute("data-i18n-skip")) {
      return true;
    }
    current = current.parentElement;
  }
  return false;
}

// Process translatable attributes (placeholder, title, aria-label,
// alt, ...) on one element, with the same original/applied tracking
// as text nodes so locale switches restore/re-translate and in-place
// app updates are adopted instead of reverted. `value` is never
// touched: it is user/data, not copy.
function processAttributes(element: Element): void {
  if (hasI18nSkip(element)) return;
  const trackedElement = element as Element & {
    _i18nAttributes?: Record<string, TrackedAttribute>;
  };
  const tracked = (trackedElement._i18nAttributes ??= {});
  for (const name of TRANSLATABLE_ATTRIBUTES) {
    const next = nextTrackedAttribute(
      tracked[name],
      element.getAttribute(name),
      translate,
    );
    if (!next) {
      delete tracked[name];
      continue;
    }
    tracked[name] = {
      originalText: next.originalText,
      appliedText: next.appliedText,
    };
    // Only update if different: our own setAttribute echoes back as
    // an attributes mutation, and the no-op check is what makes
    // that terminate instead of looping.
    if (next.value !== element.getAttribute(name)) {
      element.setAttribute(name, next.value);
    }
  }
}

// Process text node
function processTextNode(node: Text): void {
  if (!node.nodeValue || !node.nodeValue.trim()) return;
  
  // Skip if parent is script, style, code, or structural elements
  const parent = node.parentElement;
  if (!parent) return;
  
  if (hasI18nSkip(parent)) return;

  const tagName = parent.tagName?.toLowerCase();
  
  // Skip elements that don't allow text nodes
  const skipTags: string[] = [
    "script", "style", "code", "pre",
    "colgroup", "table", "thead", "tbody", "tfoot", "tr",
    "select", "datalist", "optgroup"
  ];
  
  if (skipTags.includes(tagName)) return;
  
  const trackedNode = node as Text & {
    _originalText?: string;
    _appliedText?: string;
  };
  const tracked =
    trackedNode._originalText === undefined ||
    trackedNode._appliedText === undefined
      ? undefined
      : {
          originalText: trackedNode._originalText,
          appliedText: trackedNode._appliedText,
        };
  const next = nextTrackedText(tracked, node.nodeValue, translate);
  trackedNode._originalText = next.originalText;
  trackedNode._appliedText = next.appliedText;

  // Only update if different to avoid unnecessary DOM mutations
  if (next.value !== node.nodeValue) {
    node.nodeValue = next.value;
  }
}

// Process all text nodes in element
function processElement(element: Element): void {
  if (!element) return;
  
  const walker = document.createTreeWalker(
    element,
    NodeFilter.SHOW_TEXT,
    null,
    false
  );
  
  let node: Node | null;
  const nodesToProcess: Node[] = [];
  
  // Collect all nodes first to avoid live collection issues
  while ((node = walker.nextNode())) {
    nodesToProcess.push(node);
  }
  
  // Process collected nodes
  nodesToProcess.forEach((node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      processTextNode(node as Text);
    }
  });

  // Attributes on the root itself and every descendant carrying one
  // (querySelectorAll covers descendants only, hence the root call).
  processAttributes(element);
  const selector = TRANSLATABLE_ATTRIBUTES.map((name) => `[${name}]`).join(",");
  element.querySelectorAll(selector).forEach((descendant) => {
    processAttributes(descendant);
  });
}

// Initialize runtime i18n
export async function initRuntimeI18n(): Promise<void> {
  if (typeof window === "undefined") return;
  
  currentLocale = getLocaleFromCookie();
  await loadTranslations(currentLocale);
  
  // Process existing DOM
  processElement(document.body);
  
  // Watch for new nodes, in-place text updates (characterData:
  // React rewrites the same text node, e.g. a label or stat changing
  // after fetch — without this the new English stayed untranslated
  // until the next route/locale reload pass) and in-place attribute
  // updates (placeholder/title/... set by the framework). Our own
  // writes echo back as mutations but re-processing is a no-op:
  // current value equals the applied translation, so nothing is
  // rewritten and the cycle terminates.
  if (observer) return;
  observer = new MutationObserver((mutations) => {
    mutations.forEach((mutation) => {
      if (mutation.type === "characterData") {
        processTextNode(mutation.target as Text);
        return;
      }
      if (mutation.type === "attributes") {
        processAttributes(mutation.target as Element);
        return;
      }
      mutation.addedNodes.forEach((node) => {
        if (node.nodeType === Node.ELEMENT_NODE) {
          processElement(node as Element);
        } else if (node.nodeType === Node.TEXT_NODE) {
          processTextNode(node as Text);
        }
      });
    });
  });

  observer.observe(document.body, {
    childList: true,
    subtree: true,
    characterData: true,
    attributes: true,
    attributeFilter: [...TRANSLATABLE_ATTRIBUTES],
  });
}

// Reload translations when locale changes
export async function reloadTranslations(): Promise<void> {
  currentLocale = getLocaleFromCookie();
  await loadTranslations(currentLocale);
  
  // Notify all registered callbacks
  reloadCallbacks.forEach(callback => callback());
  
  // Re-process entire DOM (will use stored original text)
  processElement(document.body);
}
