/**
 * Default-model sync for media Example cards.
 *
 * The model catalog loads asynchronously (GET /api/catalog), so a
 * card that initialises `selectedModel` from the catalog on first
 * render usually captures "" and — without a sync — keeps sending
 * the bare provider (or an empty model with Run disabled) even
 * after the options arrive, until the user re-selects manually.
 *
 * Returns the model id the selection should sync to, or null when
 * the current selection must be kept: an explicit user selection
 * (including a manually typed model, or clearing it) is never
 * overwritten, and a non-empty selection is left alone.
 */
export function defaultModelSelection(
  selectedModel: string,
  models: Array<{ id: string }>,
  userTouched: boolean,
): string | null {
  if (userTouched || selectedModel) return null;
  return models[0]?.id || null;
}
