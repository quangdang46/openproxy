/**
 * Runtime binary version metadata from `GET /api/version`
 * (currentVersion / latestVersion / hasUpdate), used by the
 * Sidebar update banner and the profile page. Kept in its own
 * module (re-exported from shared/constants/config) so it can be
 * unit-tested under node --test without the config module's
 * bundler-only imports.
 */

export interface RuntimeVersionInfo {
  currentVersion: string;
  latestVersion: string | null;
  hasUpdate: boolean;
}

let runtimeVersionPromise: Promise<RuntimeVersionInfo | null> | null = null;

function normalizeVersion(value: unknown): string {
  return typeof value === "string" ? value.trim().replace(/^v/i, "") : "";
}

/**
 * Fetches runtime binary version metadata from `/api/version` once per page session.
 * Resets the cached promise on error or non-OK responses so later mounts can retry.
 * Also resets it when `latestVersion` is still null: the server
 * serves that while its background update check is pending (first
 * seconds after startup, before the warm-up lands) or has failed
 * (offline / opted out), and caching it for the whole session
 * would hide the update banner until a full page reload. A known
 * `latestVersion` stays cached for the session.
 */
export function fetchRuntimeVersion(): Promise<RuntimeVersionInfo | null> {
  if (runtimeVersionPromise) {
    return runtimeVersionPromise;
  }

  const pending = fetch("/api/version")
    .then(async (res): Promise<RuntimeVersionInfo | null> => {
      if (!res.ok) {
        if (runtimeVersionPromise === pending) runtimeVersionPromise = null;
        return null;
      }
      const data = (await res.json()) as {
        currentVersion?: unknown;
        latestVersion?: unknown;
        hasUpdate?: unknown;
      } | null;
      if (!data || typeof data !== "object") {
        if (runtimeVersionPromise === pending) runtimeVersionPromise = null;
        return null;
      }
      const info: RuntimeVersionInfo = {
        currentVersion: normalizeVersion(data.currentVersion),
        latestVersion: normalizeVersion(data.latestVersion) || null,
        hasUpdate: data.hasUpdate === true,
      };
      if (!info.latestVersion && runtimeVersionPromise === pending) {
        runtimeVersionPromise = null;
      }
      return info;
    })
    .catch(() => {
      if (runtimeVersionPromise === pending) runtimeVersionPromise = null;
      return null;
    });

  runtimeVersionPromise = pending;
  return pending;
}

/** Total `/api/version` attempts (first try + retries) while the
 * server's latest-version check is still unknown. The server
 * warms the check at startup and bounds one refresh to 4s, so
 * 6 attempts 1.5s apart cover a dashboard opened in the first
 * seconds after boot; after that (offline / opted out) polling
 * stops silently — no error is surfaced. */
export const RUNTIME_VERSION_MAX_ATTEMPTS = 6;
export const RUNTIME_VERSION_RETRY_DELAY_MS = 1500;

export interface RuntimeVersionRetryOptions {
  maxAttempts?: number;
  delayMs?: number;
  /** Injectable for tests; defaults to fetchRuntimeVersion. */
  fetchOnce?: () => Promise<RuntimeVersionInfo | null>;
  /** Injectable for tests; defaults to setTimeout. */
  sleep?: (ms: number) => Promise<void>;
  /** Called with every attempt's result, so callers can show the
   * current version / update banner as soon as either is known
   * instead of waiting for the retry loop to finish. */
  onResult?: (info: RuntimeVersionInfo | null) => void;
  /** Return false to stop retrying (e.g. component unmounted). */
  shouldContinue?: () => boolean;
}

/**
 * fetchRuntimeVersion with bounded retries while `latestVersion`
 * is unknown (null result, or the server's background check has
 * not landed yet). This is what lets the Sidebar update banner
 * appear on first load when the dashboard is opened right after
 * server startup, instead of only after a navigation/reload.
 * Resolves with the last attempt's result; never rejects.
 */
export async function fetchRuntimeVersionWithRetry(
  options: RuntimeVersionRetryOptions = {},
): Promise<RuntimeVersionInfo | null> {
  const maxAttempts = options.maxAttempts ?? RUNTIME_VERSION_MAX_ATTEMPTS;
  const delayMs = options.delayMs ?? RUNTIME_VERSION_RETRY_DELAY_MS;
  const fetchOnce = options.fetchOnce ?? fetchRuntimeVersion;
  const sleep =
    options.sleep ??
    ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)));

  let last: RuntimeVersionInfo | null = null;
  for (let attempt = 1; attempt <= maxAttempts; attempt++) {
    last = await fetchOnce().catch(() => null);
    options.onResult?.(last);
    if (last?.latestVersion) return last;
    if (attempt >= maxAttempts || options.shouldContinue?.() === false) {
      return last;
    }
    await sleep(delayMs);
    if (options.shouldContinue?.() === false) return last;
  }
  return last;
}
