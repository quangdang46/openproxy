/**
 * Honest backend-error extraction for dashboard fetches.
 *
 * Rust honest-501 / gated routes answer with one of:
 *   { error: "..." }                    (501 not-wired, 400, 403, ...)
 *   { success: false, message: "..." }  (e.g. /api/version/update 403)
 * UI code must surface that text instead of treating any JSON body —
 * or a bare HTTP 200 with `success: false` — as success.
 */

export function backendErrorMessage(data: unknown, fallback: string): string {
  if (data && typeof data === "object") {
    const record = data as Record<string, unknown>;
    for (const key of ["error", "message"]) {
      const value = record[key];
      if (typeof value === "string" && value.trim()) return value.trim();
    }
  }
  return fallback;
}

/** True when a response must be shown as a failure, not a success. */
export function isBackendFailure(
  res: { ok: boolean },
  data: unknown,
): boolean {
  if (!res.ok) return true;
  return Boolean(
    data &&
      typeof data === "object" &&
      (data as Record<string, unknown>).success === false,
  );
}
