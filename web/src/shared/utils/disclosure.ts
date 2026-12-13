import type { KeyboardEvent } from "react";

/**
 * Keyboard handler for disclosure headers rendered as clickable divs
 * (role="button" + tabIndex={0} + aria-expanded): Enter/Space toggles,
 * matching native button activation. Space is prevented from scrolling.
 */
export function disclosureKeyDown(onToggle: () => void) {
  return (e: KeyboardEvent) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      onToggle();
    }
  };
}
