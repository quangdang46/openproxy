/**
 * Helper functions for calling the OpenProxy Rust backend API from the
 * Astro/React dashboard. Prefer relative `/api/*` URLs in the browser so
 * session cookies and the active host/port always match.
 */

import { translate } from "@/i18n/runtime";

function apiBase(): string {
  if (typeof window !== "undefined") {
    // Same-origin relative paths — preserves dashboard session cookie.
    return "";
  }
  return (
    process.env.NEXT_PUBLIC_BASE_URL ??
    process.env.BASE_URL ??
    "http://127.0.0.1:4623"
  );
}

function apiUrl(path: string): string {
  const base = apiBase();
  if (!base) return path;
  return `${base.replace(/\/$/, "")}${path}`;
}

async function apiFetch(path: string, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers);
  if (init.body && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }
  return fetch(apiUrl(path), {
    ...init,
    headers,
    credentials: "same-origin",
  });
}

interface Settings {
  tunnelEnabled?: boolean;
  tailscaleEnabled?: boolean;
  cloudEnabled?: boolean;
  mitmEnabled?: boolean;
  claudeAutoPing?: AutoPingConfig;
  codexAutoPing?: AutoPingConfig;
  [key: string]: unknown;
}

interface AutoPingConfig {
  enabled?: boolean;
  connections?: Record<string, boolean>;
}

interface TunnelStatus {
  enabled?: boolean;
  url?: string;
  tunnel?: { running?: boolean; enabled?: boolean; tunnelUrl?: string };
  tailscale?: { running?: boolean; enabled?: boolean; tunnelUrl?: string };
  [key: string]: unknown;
}

interface MitmConfig {
  enabled: boolean;
  port?: number;
  [key: string]: unknown;
}

/**
 * Get settings from the Rust backend
 */
export async function getSettings(): Promise<Settings> {
  const response = await apiFetch("/api/settings");
  if (!response.ok) {
    throw new Error(`${translate("Failed to get settings")}: ${response.statusText}`);
  }
  return await response.json();
}

/**
 * Update settings in the Rust backend (partial PATCH).
 */
export async function updateSettings(settings: Partial<Settings>): Promise<Settings> {
  const response = await apiFetch("/api/settings", {
    method: "PATCH",
    body: JSON.stringify(settings),
  });
  if (!response.ok) {
    throw new Error(`${translate("Failed to update settings")}: ${response.statusText}`);
  }
  return await response.json();
}

/**
 * Enable tunnel
 */
export async function enableTunnel(): Promise<Record<string, unknown>> {
  const response = await apiFetch("/api/tunnel/enable", { method: "POST" });
  if (!response.ok) {
    throw new Error(`${translate("Failed to enable tunnel")}: ${response.statusText}`);
  }
  return await response.json();
}

/**
 * Get tunnel status
 */
export async function getTunnelStatus(): Promise<TunnelStatus> {
  const response = await apiFetch("/api/tunnel/status");
  if (!response.ok) {
    throw new Error(`${translate("Failed to get tunnel status")}: ${response.statusText}`);
  }
  return await response.json();
}

/**
 * Enable Tailscale
 */
export async function enableTailscale(): Promise<Record<string, unknown>> {
  const response = await apiFetch("/api/tunnel/tailscale-enable", {
    method: "POST",
  });
  if (!response.ok) {
    throw new Error(`${translate("Failed to enable Tailscale")}: ${response.statusText}`);
  }
  return await response.json();
}

/**
 * Get MITM config
 */
export async function getMitmConfig(): Promise<MitmConfig> {
  const response = await apiFetch("/api/mitm-config");
  if (!response.ok) {
    if (response.status === 401) return { enabled: false };
    throw new Error(`${translate("Failed to get MITM config")}: ${response.statusText}`);
  }
  return await response.json();
}

/**
 * Start MITM proxy
 */
export async function startMitm(): Promise<Record<string, unknown>> {
  const response = await apiFetch("/api/mitm/start", { method: "POST" });
  if (!response.ok) {
    throw new Error(`${translate("Failed to start MITM")}: ${response.statusText}`);
  }
  return await response.json();
}

/**
 * Trigger one quota auto-ping scheduler tick on the Rust backend.
 * Foundation endpoint — full warm-ping may still be partial.
 */
export async function runQuotaAutoPingTick(): Promise<Record<string, unknown>> {
  const response = await apiFetch("/api/quota/auto-ping/tick", { method: "POST" });
  if (!response.ok) {
    throw new Error(`${translate("Failed to run auto-ping tick")}: ${response.statusText}`);
  }
  return await response.json();
}
