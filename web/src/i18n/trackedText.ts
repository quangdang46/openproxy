export interface TrackedTextNode {
  originalText: string;
  appliedText: string;
}

/**
 * Decide what a tracked text node should show on a re-processing pass.
 *
 * `appliedText` is what the previous pass left in the DOM. If the
 * node's current value differs from it, the app updated the node in
 * place since then (React reuses text nodes: the pricing stat goes
 * "…" -> "112" on the same node), so the current value is the new
 * original and must be adopted, never reverted. Reverting to the
 * stale original froze the pricing stat at "…" forever (round-39
 * E2E flake, reproduced ~1-in-8 profile->pricing navigations): the
 * overview/chips rendered from the same fetch summed to 112 while
 * the stat cards stayed "…", and React never rewrites a node it
 * believes already holds "112". A locale switch is the opposite
 * case — current value still equals `appliedText` (the old
 * translation) — so the stored original is preserved and
 * re-translated.
 */
export function nextTrackedText(
  tracked: TrackedTextNode | undefined,
  currentText: string,
  translateText: (text: string) => string,
): TrackedTextNode & { value: string } {
  const originalText =
    !tracked || currentText !== tracked.appliedText
      ? currentText
      : tracked.originalText;
  const value = translateText(originalText);
  return { originalText, appliedText: value, value };
}
