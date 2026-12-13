import pkg from "../../../package.json" with { type: "json" };

// App configuration. `version` is the dashboard build version from
// web/package.json, which must equal the workspace product version
// in the root Cargo.toml [workspace.package] (single source of
// truth; CI enforces parity via .github/scripts/check-version.mjs).
// It is only the pre-fetch fallback: the displayed version is
// replaced at runtime by GET /api/version's currentVersion
// (fetchRuntimeVersion, re-exported below), i.e. the running server binary.
export const APP_CONFIG = {
  name: "OpenProxy",
  description: "OpenProxy dashboard",
  version: pkg.version,
} as const;

// Runtime version fetch (GET /api/version) lives in
// shared/utils/runtimeVersion.ts; re-exported here for existing
// importers.
export {
  fetchRuntimeVersion,
  fetchRuntimeVersionWithRetry,
  RUNTIME_VERSION_MAX_ATTEMPTS,
  RUNTIME_VERSION_RETRY_DELAY_MS,
} from "../utils/runtimeVersion";
export type {
  RuntimeVersionInfo,
  RuntimeVersionRetryOptions,
} from "../utils/runtimeVersion";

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

export const AUTO_PING_SETTINGS_KEYS = {
  claude: "claudeAutoPing",
  codex: "codexAutoPing",
} as const;
