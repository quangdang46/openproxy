"use client";

import { useEffect, useRef } from "react";

/**
 * Shared modal-dialog keyboard behavior: initial focus, Tab trap, Escape
 * to close, focus restore, and body scroll lock.
 *
 * Before this hook, Modal/Drawer handled Escape only (focus stayed on the
 * trigger behind the overlay and Tab walked the page underneath), and the
 * standalone Changelog/Pricing/Language/Promo modals had no Escape at all.
 * None of them exposed role="dialog"/aria-modal.
 *
 * Usage: attach the returned ref to the dialog panel and give the panel
 * role="dialog" aria-modal="true" (plus aria-labelledby/aria-label).
 * Nested dialogs (e.g. ConfirmModal inside PricingModal) stack: only the
 * topmost dialog traps Tab and answers Escape.
 *
 * While open, everything outside the dialog is also made inert (see
 * inertBackground): aria-modal alone does not stop screen-reader
 * virtual-cursor browsing or pointer hits on the page underneath in
 * every browser, and the Tab trap only covers keyboard focus.
 */

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

// Panels of currently-open dialogs, innermost last.
const openStack: HTMLElement[] = [];

export function focusableIn(panel: HTMLElement): HTMLElement[] {
  return Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
    (el) => el.offsetParent !== null || el === document.activeElement,
  );
}

/**
 * Make everything outside `root` inert; returns a restore function.
 *
 * Walks from `root` up to <body>, inerting each ancestor's other
 * children. Only elements this call actually flipped are restored, so
 * stacked dialogs compose: an inner dialog inerting the outer panel's
 * content does not un-inert the page when it closes, and vice versa.
 *
 * Exempt siblings, which must stay live above/behind a modal:
 * - [data-live-region]: toast stack and the clipboard announcer —
 *   inerting them would swallow the very announcements (action errors,
 *   "Copied") a modal produces.
 * - [data-dialog-overlay]: the click-to-close backdrop. Callers pass
 *   the dialog wrapper as root (panel's parent) so the overlay inside
 *   it is untouched anyway; the mobile nav drawer passes itself as
 *   root with its overlay as a sibling, hence the marker.
 */
export function inertBackground(root: HTMLElement): () => void {
  const flipped: HTMLElement[] = [];
  let node: HTMLElement | null = root;
  while (node && node !== document.body) {
    const parent: HTMLElement | null = node.parentElement;
    if (!parent) break;
    for (const sibling of Array.from(parent.children)) {
      if (sibling === node || !(sibling instanceof HTMLElement)) continue;
      if (sibling.inert) continue;
      if (sibling.hasAttribute("data-live-region")) continue;
      if (sibling.hasAttribute("data-dialog-overlay")) continue;
      sibling.inert = true;
      flipped.push(sibling);
    }
    node = parent;
  }
  return () => {
    for (const el of flipped) el.inert = false;
  };
}

export function useDialogFocus<T extends HTMLElement = HTMLDivElement>(
  isOpen: boolean,
  onClose: () => void,
) {
  const panelRef = useRef<T | null>(null);
  // Latest onClose without re-running the effect (callers pass inline
  // closures; re-running would steal focus back on every render).
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    if (!isOpen) return;
    const panel = panelRef.current;
    if (!panel) return;

    const previouslyFocused =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;

    openStack.push(panel);
    const prevOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    // Inert from the wrapper (panel + overlay) outward, so the
    // overlay's click-to-close keeps working. Inerting the trigger
    // drops focus to <body>; initial focus below lands it in-panel.
    const restoreBackground = inertBackground(panel.parentElement ?? panel);

    // Initial focus: explicit autofocus, else first form field, else first
    // focusable, else the panel itself (needs tabIndex={-1}).
    const initial =
      panel.querySelector<HTMLElement>("[autofocus]") ??
      panel.querySelector<HTMLElement>(
        'input:not([disabled]), select:not([disabled]), textarea:not([disabled])',
      ) ??
      focusableIn(panel)[0] ??
      panel;
    initial.focus();

    const onKeyDown = (e: KeyboardEvent) => {
      if (openStack[openStack.length - 1] !== panel) return;
      if (e.key === "Escape") {
        e.preventDefault();
        onCloseRef.current();
        return;
      }
      if (e.key !== "Tab") return;
      const items = focusableIn(panel);
      if (items.length === 0) {
        e.preventDefault();
        panel.focus();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      const active = document.activeElement;
      if (e.shiftKey && (active === first || active === panel)) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && active === last) {
        e.preventDefault();
        first.focus();
      } else if (!panel.contains(active)) {
        // Focus escaped (e.g. browser chrome round-trip): pull it back in.
        e.preventDefault();
        (e.shiftKey ? last : first).focus();
      }
    };
    document.addEventListener("keydown", onKeyDown);

    return () => {
      document.removeEventListener("keydown", onKeyDown);
      const idx = openStack.indexOf(panel);
      if (idx !== -1) openStack.splice(idx, 1);
      if (openStack.length === 0) {
        document.body.style.overflow = prevOverflow;
      }
      // Un-inert before restoring focus: focus() on an inert element
      // is a no-op, and the trigger lives in the inert background.
      restoreBackground();
      if (previouslyFocused && document.contains(previouslyFocused)) {
        previouslyFocused.focus();
      }
    };
  }, [isOpen]);

  return panelRef;
}
