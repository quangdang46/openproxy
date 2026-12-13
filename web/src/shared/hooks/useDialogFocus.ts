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
 */

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

// Panels of currently-open dialogs, innermost last.
const openStack: HTMLElement[] = [];

function focusableIn(panel: HTMLElement): HTMLElement[] {
  return Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
    (el) => el.offsetParent !== null || el === document.activeElement,
  );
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
      if (previouslyFocused && document.contains(previouslyFocused)) {
        previouslyFocused.focus();
      }
    };
  }, [isOpen]);

  return panelRef;
}
