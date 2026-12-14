import { nextTrackedText, type TrackedTextNode } from "./trackedText";

/**
 * Attributes whose value is user-visible copy, translated with the
 * same literal map and original/applied tracking as text nodes
 * (round 41 audit: these were never translated — 180 placeholder,
 * 206 aria-label, 299 title and 45 alt usages in web/src, many
 * already literal-map keys such as "Clear search" / "Message AI";
 * values missing from the map fall back to English, exactly like
 * text nodes). `label` is the display text of <option>/<optgroup>
 * when present. `value` is deliberately absent: it is user/data
 * (input contents, option values), never copy, and translating it
 * would corrupt form state.
 */
export const TRANSLATABLE_ATTRIBUTES: readonly string[] = [
  "placeholder",
  "title",
  "aria-label",
  "aria-description",
  "alt",
  "label",
];

export type TrackedAttribute = TrackedTextNode;

/**
 * Decide what a tracked attribute should show on a re-processing
 * pass; null when the attribute is absent (tracking is cleared so a
 * later re-added value starts fresh). Otherwise identical semantics
 * to text nodes: a current value differing from the previously
 * applied translation is an in-place app update (React
 * setAttribute) and is adopted as the new original, while a locale
 * switch (current still the applied translation) re-translates the
 * stored original — so es -> en restores English and es -> fr never
 * double-translates.
 */
export function nextTrackedAttribute(
  tracked: TrackedAttribute | undefined,
  currentValue: string | null,
  translateText: (text: string) => string,
): (TrackedAttribute & { value: string }) | null {
  if (currentValue === null || currentValue === "") return null;
  return nextTrackedText(tracked, currentValue, translateText);
}
