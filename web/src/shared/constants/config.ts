import pkg from "../../../package.json" with { type: "json" };

// App configuration. `version` is the dashboard build version from
// web/package.json, which must equal the workspace product version
// in the root Cargo.toml [workspace.package] (single source of
// truth; CI enforces parity via .github/scripts/check-version.mjs).
// It is only the pre-fetch fallback: the displayed version is
// replaced at runtime by GET /api/version's currentVersion
// (fetchRuntimeVersion below), i.e. the running server binary.
export const APP_CONFIG = {
  name: "OpenProxy",
  description: "OpenProxy dashboard",
  version: pkg.version,
} as const;

interface RuntimeVersionInfo {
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
      return {
        currentVersion: normalizeVersion(data.currentVersion),
        latestVersion: normalizeVersion(data.latestVersion) || null,
        hasUpdate: data.hasUpdate === true,
      };
    })
    .catch(() => {
      if (runtimeVersionPromise === pending) runtimeVersionPromise = null;
      return null;
    });

  runtimeVersionPromise = pending;
  return pending;
}

// GitHub configuration
export const GITHUB_CONFIG = {
  changelogUrl:
    "https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/CHANGELOG.md",
  repoUrl: "https://github.com/quangdang46/openproxy",
  docsUrl: "https://github.com/quangdang46/openproxy#readme",
  licenseUrl: "https://github.com/quangdang46/openproxy/blob/main/LICENSE",
} as const;

// Updater configuration — binary install via install.sh (not npm)
export const UPDATER_CONFIG = {
  npmPackageName: "openproxy",
  installCmd:
    "curl -fsSL https://raw.githubusercontent.com/quangdang46/openproxy/main/install.sh | bash",
  installCmdLatest:
    "curl -fsSL https://raw.githubusercontent.com/quangdang46/openproxy/main/install.sh | bash",
  exitDelayMs: 500,
  statusPort: 4625,
  statusPollIntervalMs: 1000,
  statusLogTailLines: 8,
  installRetries: 3,
  installRetryDelayMs: 5000,
  lingerAfterDoneMs: 30000,
  waitForExitMinMs: 3000,
  waitForExitMaxMs: 15000,
  waitForExitCheckMs: 500,
  appPort: 4623,
} as const;

// Theme configuration
export const THEME_CONFIG = {
  storageKey: "theme",
  defaultTheme: "system" as const, // "light" | "dark" | "system"
};

export const CONSOLE_LOG_CONFIG = {
  maxLines: 200,
  pollIntervalMs: 1000,
} as const;

// Re-export from providers.ts for backward compatibility
export {
  OAUTH_PROVIDERS,
  APIKEY_PROVIDERS,
} from "./providers";

/**
 * Quota auto-ping settings contract (9router parity).
 * Persistence: PATCH /api/settings { claudeAutoPing | codexAutoPing }.
 * Scheduler: Rust POST /api/quota/auto-ping/tick (+ boot interval).
 * Full OAuth warm-ping (synthetic 1-token request) is residual.
 */
export const QUOTA_AUTOPING_CONFIG = {
  tickIntervalMs: 60_000,
  pingLeadMs: 5_000,
  providers: {
    claude: {
      settingsKey: "claudeAutoPing",
      quotaKey: "session (5h)",
      pingModel: "claude-haiku-4-5-20251001",
    },
    codex: {
      settingsKey: "codexAutoPing",
      quotaKey: "session",
      pingModel: "gpt-5.5",
    },
  },
} as const;

export const AUTO_PING_SETTINGS_KEYS = {
  claude: "claudeAutoPing",
  codex: "codexAutoPing",
} as const;
