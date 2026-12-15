"use client";

import { useState, useEffect, useRef, useCallback } from "react";
import type { ChangeEvent, MutableRefObject, ReactNode, MouseEvent } from "react";
import { Card, Button, Input, Modal, CardSkeleton, LoadError, Toggle } from "@/shared/components";
import { ConfirmModal } from "@/shared/components/Modal";
import { useNotificationStore } from "@/store/notificationStore";
import { useSettingsStore } from "@/store/settingsStore";
import { useCopyToClipboard } from "@/shared/hooks/useCopyToClipboard";
import CacheStatsCard from "@/components/CacheStatsCard";
import KeyAccessControls, { type KeyAccess } from "@/components/KeyAccessControls";
import { CAVEMAN_LEVELS, WENYAN_LOCALES } from "@/shared/constants/caveman";
import { getCurrentLocale, onLocaleChange, translate } from "@/i18n/runtime";

interface TunnelBenefit {
  icon: string;
  title: string;
  desc: string;
}

interface ApiKey {
  id: string;
  name: string;
  key: string;
  createdAt: string;
  isActive?: boolean;
  monthlyBudgetUsd?: number | null;
  access?: KeyAccess;
}

interface Status {
  type: "success" | "warning" | "error" | "info";
  message: string;
}

interface SecurityAction {
  label: string;
  href: string;
}

interface EndpointRowProps {
  label: string;
  url: string;
  copyId: string;
  copied: string | null;
  onCopy: (url: string, id: string) => void;
  badge?: string;
  actions?: ReactNode;
}

interface StatusAlertProps {
  status: Status;
  className?: string;
}

interface TooltipProps {
  text: string;
}

interface SecurityWarningProps {
  message: string;
  action?: SecurityAction;
}

interface APIPageClientProps {
  machineId: string;
}

const TUNNEL_BENEFITS: TunnelBenefit[] = [
  { icon: "public", title: "Access Anywhere", desc: "Use your API from any network" },
  { icon: "group", title: "Share Endpoint", desc: "Share URL with team members" },
  { icon: "code", title: "Use in Cursor/Cline", desc: "Connect AI tools remotely" },
  { icon: "lock", title: "Encrypted", desc: "End-to-end TLS via Cloudflare" },
];

const TUNNEL_PING_INTERVAL_MS = 2000;
const TUNNEL_PING_MAX_MS = 300000;
const STATUS_POLL_INTERVAL_MS = 5000;
/** Only flip UI to "reconnecting" after N consecutive probe misses (avoids flicker). */
const REACHABLE_MISS_THRESHOLD = 5;
const CLIENT_PING_FAST_MS = 10000;
const CLIENT_PING_TIMEOUT_MS = 5000;

/** Browser-side health probe against a tunnel/tailscale base URL. */
async function clientPingUrl(url: string): Promise<boolean> {
  if (!url) return false;
  try {
    const res = await fetch(`${url.replace(/\/$/, "")}/api/health`, {
      mode: "cors",
      cache: "no-store",
      signal: AbortSignal.timeout(CLIENT_PING_TIMEOUT_MS),
    });
    return res.ok;
  } catch {
    return false;
  }
}

/** Race multiple URLs: resolve true as soon as any one passes. */
async function clientPingAny(...urls: Array<string | undefined | null>): Promise<boolean> {
  const checks = urls.filter((u): u is string => !!u).map(clientPingUrl);
  if (!checks.length) return false;
  return new Promise((resolve) => {
    let pending = checks.length;
    checks.forEach((p) =>
      p.then((ok) => {
        if (ok) resolve(true);
        else if (--pending === 0) resolve(false);
      }),
    );
  });
}

export default function APIPageClient({ machineId }: APIPageClientProps) {
  const [keys, setKeys] = useState<ApiKey[]>([]);
  const [loading, setLoading] = useState<boolean>(true);
  // Failed mount fetches used to render as real state: keys = [] showed
  // "No API keys yet" and settings defaults showed as the saved values.
  const [keysLoadError, setKeysLoadError] = useState<string | null>(null);
  const [settingsLoadError, setSettingsLoadError] = useState<string | null>(null);
  const [showAddModal, setShowAddModal] = useState<boolean>(false);
  const [newKeyName, setNewKeyName] = useState<string>("");
  const [newKeyBudget, setNewKeyBudget] = useState<string>("");
  const [createdKey, setCreatedKey] = useState<string | null>(null);

  const [requireApiKey, setRequireApiKey] = useState<boolean>(false);
  const [requireLogin, setRequireLogin] = useState<boolean>(true);
  const [hasPassword, setHasPassword] = useState<boolean>(true);
  // True when the dashboard is opened via a non-loopback host (LAN / tunnel).
  const [isRemoteHost, setIsRemoteHost] = useState<boolean>(false);
  const [tunnelDashboardAccess, setTunnelDashboardAccess] = useState<boolean>(false);
  const [rtkEnabled, setRtkEnabledState] = useState<boolean>(true);
  const [cavemanEnabled, setCavemanEnabled] = useState<boolean>(false);
  const [cavemanLevel, setCavemanLevel] = useState<string>("full");
  const [locale, setLocale] = useState<string>("en");

  // Cloudflare Tunnel state
  const [tunnelChecking, setTunnelChecking] = useState<boolean>(true);
  const [tunnelEnabled, setTunnelEnabled] = useState<boolean>(false);
  const [tunnelReachable, setTunnelReachable] = useState<boolean>(false);
  // Once true, subsequent unreachable periods show "reconnecting" not "checking".
  const [tunnelEverReachable, setTunnelEverReachable] = useState<boolean>(false);
  const [tunnelUrl, setTunnelUrl] = useState<string>("");
  const [tunnelPublicUrl, setTunnelPublicUrl] = useState<string>("");
  const [tunnelLoading, setTunnelLoading] = useState<boolean>(false);
  const [tunnelProgress, setTunnelProgress] = useState<string>("");
  const [tunnelStatus, setTunnelStatus] = useState<Status | null>(null);
  const [showEnableTunnelModal, setShowEnableTunnelModal] = useState<boolean>(false);
  const [showDisableTunnelModal, setShowDisableTunnelModal] = useState<boolean>(false);

  // Tailscale state
  const [tsEnabled, setTsEnabled] = useState<boolean>(false);
  const [tsReachable, setTsReachable] = useState<boolean>(false);
  const [tsEverReachable, setTsEverReachable] = useState<boolean>(false);
  const [tsUrl, setTsUrl] = useState<string>("");
  const [tsLoading, setTsLoading] = useState<boolean>(false);
  const [tsProgress, setTsProgress] = useState<string>("");
  const [tsStatus, setTsStatus] = useState<Status | null>(null);
  const [tsInstalled, setTsInstalled] = useState<boolean | null>(null); // null=checking, true/false
  const [tsInstalling, setTsInstalling] = useState<boolean>(false);
  const [tsInstallLog, setTsInstallLog] = useState<string[]>([]);
  const [tsSudoPassword, setTsSudoPassword] = useState<string>("");
  const [tsConnecting, setTsConnecting] = useState<boolean>(false);
  // Persisted auth URL for re-opening login/connection popup (9router parity).
  const [tsAuthUrl, setTsAuthUrl] = useState<string>("");
  const [tsAuthLabel, setTsAuthLabel] = useState<string>("");
  const [showTsModal, setShowTsModal] = useState<boolean>(false);
  const [showDisableTsModal, setShowDisableTsModal] = useState<boolean>(false);
  const tsLogRef = useRef<HTMLDivElement>(null);

  // Debounce reachable=false: only flip UI after N consecutive misses.
  const tunnelMissRef = useRef(0);
  const tsMissRef = useRef(0);
  const tunnelClientReachableRef = useRef(false);
  const tsClientReachableRef = useRef(false);

  // API key visibility toggle state
  const [visibleKeys, setVisibleKeys] = useState<Set<string>>(new Set());

  // Delete / pause confirmation targets (ConfirmModal replaces the old
  // browser confirm() and matches the rest of the dashboard chrome).
  const [deleteKeyTarget, setDeleteKeyTarget] = useState<ApiKey | null>(null);
  const [pauseKeyTarget, setPauseKeyTarget] = useState<ApiKey | null>(null);
  // "Restrict access" confirmation — enabling it can lock a key out of
  // everything until entries are added, so it asks first (9router parity).
  const [restrictKeyTarget, setRestrictKeyTarget] = useState<ApiKey | null>(null);

  const notify = useNotificationStore();
  const { copied, copy } = useCopyToClipboard();

  // Auto-scroll install log
  useEffect(() => {
    if (tsLogRef.current) tsLogRef.current.scrollTop = tsLogRef.current.scrollHeight;
  }, [tsInstallLog]);

  // Miss-debounce helper: only flip reachable=false after N consecutive misses.
  const updateReachable = useCallback(
    (
      clientRef: MutableRefObject<boolean>,
      missRef: MutableRefObject<number>,
      setter: (v: boolean) => void,
      everSetter?: (v: boolean) => void,
    ) => {
      if (clientRef.current) {
        missRef.current = 0;
        setter(true);
        everSetter?.(true);
      } else {
        missRef.current += 1;
        if (missRef.current >= REACHABLE_MISS_THRESHOLD) setter(false);
      }
    },
    [],
  );

  // Trust user intent (settingsEnabled): UI stays "enabled" while watchdog restarts process
  const syncTunnelStatus = useCallback(async (): Promise<void> => {
    try {
      const statusRes = await fetch("/api/tunnel/status", { cache: "no-store" });
      if (!statusRes.ok) return;
      const data = await statusRes.json();
      const tEnabled = data.tunnel?.settingsEnabled ?? data.tunnel?.enabled ?? false;
      const tUrl = data.tunnel?.tunnelUrl || "";
      const tPublicUrl = data.tunnel?.publicUrl || "";
      setTunnelUrl(tUrl);
      setTunnelPublicUrl(tPublicUrl);
      setTunnelEnabled(tEnabled);
      updateReachable(
        tunnelClientReachableRef,
        tunnelMissRef,
        setTunnelReachable,
        setTunnelEverReachable,
      );

      const tsEn = data.tailscale?.settingsEnabled ?? data.tailscale?.enabled ?? false;
      const tsUrlVal = data.tailscale?.tunnelUrl || "";
      setTsUrl(tsUrlVal);
      setTsEnabled(tsEn);
      updateReachable(
        tsClientReachableRef,
        tsMissRef,
        setTsReachable,
        setTsEverReachable,
      );
    } catch { /* ignore poll errors */ }
  }, [updateReachable]);

  const isWenyanLocale = WENYAN_LOCALES.includes(locale);
  const visibleCavemanLevels = isWenyanLocale
    ? CAVEMAN_LEVELS
    : CAVEMAN_LEVELS.filter((lvl) => !lvl.wenyan);

  useEffect(() => {
    fetchData();
    loadSettings();
  }, []);

  useEffect(() => {
    setLocale(getCurrentLocale() || navigator.language || "en");
    return onLocaleChange(() => {
      setLocale(getCurrentLocale() || navigator.language || "en");
    });
  }, []);

  // A 文言文 level saved under a Chinese locale has to fall back rather than
  // render as an unselected button once the locale changes.
  useEffect(() => {
    const current = CAVEMAN_LEVELS.find((lvl) => lvl.id === cavemanLevel);
    if (current?.wenyan && !isWenyanLocale) {
      setCavemanLevel("ultra");
      patchSetting({ cavemanLevel: "ultra" });
    }
  }, [isWenyanLocale, cavemanLevel]);

  // Detect non-loopback access so we can warn when API key is not required.
  useEffect(() => {
    if (typeof window === "undefined") return;
    const host = (window.location.hostname || "").toLowerCase();
    const loopback =
      host === "localhost" ||
      host === "127.0.0.1" ||
      host === "[::1]" ||
      host === "::1" ||
      host.endsWith(".localhost");
    setIsRemoteHost(!loopback);
  }, []);

  // Status poll: only while degraded (not yet reachable). Stop once healthy to avoid spam.
  useEffect(() => {
    const anyEnabled = tunnelEnabled || tsEnabled;
    if (!anyEnabled) return;
    const tunnelHealthy = !tunnelEnabled || tunnelReachable;
    const tsHealthy = !tsEnabled || tsReachable;
    const allHealthy = tunnelHealthy && tsHealthy;
    const onVisible = () => {
      if (!document.hidden) void syncTunnelStatus();
    };
    document.addEventListener("visibilitychange", onVisible);
    if (allHealthy) {
      return () => document.removeEventListener("visibilitychange", onVisible);
    }
    const timer = setInterval(() => {
      if (!document.hidden) void syncTunnelStatus();
    }, STATUS_POLL_INTERVAL_MS);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [tunnelEnabled, tsEnabled, tunnelReachable, tsReachable, syncTunnelStatus]);

  // Browser-side periodic ping with miss-threshold debounce.
  // Adaptive: slow when healthy, fast when degraded; pause when tab hidden.
  useEffect(() => {
    const probeBoth = async () => {
      if (document.hidden) return;
      if (tunnelEnabled && (tunnelUrl || tunnelPublicUrl)) {
        const ok = await clientPingAny(tunnelPublicUrl, tunnelUrl);
        tunnelClientReachableRef.current = ok;
        if (ok) {
          tunnelMissRef.current = 0;
          setTunnelReachable(true);
          setTunnelEverReachable(true);
          setTunnelStatus((prev) =>
            prev?.type === "warning" && prev.message.includes("reconnecting") ? null : prev,
          );
        } else {
          tunnelMissRef.current += 1;
          if (tunnelMissRef.current >= REACHABLE_MISS_THRESHOLD) {
            setTunnelReachable(false);
            setTunnelStatus({ type: "warning", message: "Tunnel reconnecting..." });
          }
        }
      } else {
        tunnelClientReachableRef.current = false;
      }
      if (tsEnabled && tsUrl) {
        const ok = await clientPingUrl(tsUrl);
        tsClientReachableRef.current = ok;
        if (ok) {
          tsMissRef.current = 0;
          setTsReachable(true);
          setTsEverReachable(true);
          setTsStatus((prev) =>
            prev?.type === "warning" && prev.message.includes("reconnecting") ? null : prev,
          );
        } else {
          tsMissRef.current += 1;
          if (tsMissRef.current >= REACHABLE_MISS_THRESHOLD) {
            setTsReachable(false);
            setTsStatus({ type: "warning", message: "Tailscale reconnecting..." });
          }
        }
      } else {
        tsClientReachableRef.current = false;
      }
    };
    const anyEnabled =
      (tunnelEnabled && (tunnelUrl || tunnelPublicUrl)) || (tsEnabled && tsUrl);
    if (!anyEnabled) return;
    void probeBoth();
    const tunnelHealthy = !tunnelEnabled || tunnelReachable;
    const tsHealthy = !tsEnabled || tsReachable;
    if (tunnelHealthy && tsHealthy) return;
    const id = setInterval(() => {
      void probeBoth();
    }, CLIENT_PING_FAST_MS);
    return () => clearInterval(id);
  }, [
    tunnelEnabled,
    tunnelUrl,
    tunnelPublicUrl,
    tsEnabled,
    tsUrl,
    tunnelReachable,
    tsReachable,
  ]);

  const loadSettings = async (): Promise<void> => {
    setTunnelChecking(true);
    try {
      const [settingsData, statusRes] = await Promise.all([
        useSettingsStore.getState().fetchSettings(),
        fetch("/api/tunnel/status", { cache: "no-store" }),
      ]);
      if (!settingsData) {
        setSettingsLoadError("An error occurred. Please try again.");
      } else {
        setSettingsLoadError(null);
        const data = settingsData;
        setRequireApiKey(data.requireApiKey ?? true);
        setRequireLogin(data.requireLogin !== false);
        setHasPassword(data.hasPassword || false);
        setTunnelDashboardAccess(data.tunnelDashboardAccess || false);
        setRtkEnabledState(data.rtkEnabled !== false);
        setCavemanEnabled(!!data.cavemanEnabled);
        setCavemanLevel(data.cavemanLevel || "full");
      }
      if (!statusRes.ok) {
        setSettingsLoadError(`${translate("Failed to load tunnel status")} (${statusRes.status}).`);
      }
      if (statusRes.ok) {
        const data = await statusRes.json();
        const tEnabled = data.tunnel?.settingsEnabled ?? data.tunnel?.enabled ?? false;
        const tUrl = data.tunnel?.tunnelUrl || "";
        const tPublicUrl = data.tunnel?.publicUrl || "";
        setTunnelUrl(tUrl);
        setTunnelPublicUrl(tPublicUrl);
        // Trust user intent: stays enabled while watchdog restores process
        setTunnelEnabled(tEnabled);

        const tsEn = data.tailscale?.settingsEnabled ?? data.tailscale?.enabled ?? false;
        const tsUrlVal = data.tailscale?.tunnelUrl || "";
        setTsUrl(tsUrlVal);
        setTsEnabled(tsEn);
      }
    } catch (error) {
      console.log("Error loading settings:", error);
      setSettingsLoadError("An error occurred. Please try again.");
    } finally {
      setTunnelChecking(false);
    }
  };

  const handleTunnelDashboardAccess = async (value: boolean): Promise<void> => {
    try {
      const res = await fetch("/api/settings", {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ tunnelDashboardAccess: value }),
      });
      if (res.ok) setTunnelDashboardAccess(value);
      else notify.error("Failed to apply settings");
    } catch (error) {
      console.log("Error updating tunnelDashboardAccess:", error);
      notify.error("Failed to apply settings");
    }
  };

  const handleRequireApiKey = async (value: boolean): Promise<void> => {
    try {
      const res = await fetch("/api/settings", {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ requireApiKey: value }),
      });
      if (res.ok) setRequireApiKey(value);
      else notify.error("Failed to apply settings");
    } catch (error) {
      console.log("Error updating requireApiKey:", error);
      notify.error("Failed to apply settings");
    }
  };

  const handleRtkEnabled = async (value: boolean): Promise<void> => {
    try {
      const res = await fetch("/api/settings", {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ rtkEnabled: value }),
      });
      if (res.ok) setRtkEnabledState(value);
      else notify.error("Failed to apply settings");
    } catch (error) {
      console.log("Error updating rtkEnabled:", error);
      notify.error("Failed to apply settings");
    }
  };

  const patchSetting = async (patch: Record<string, unknown>): Promise<boolean> => {
    try {
      const res = await fetch("/api/settings", {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(patch),
      });
      if (!res.ok) throw new Error(`${translate("settings PATCH")} ${res.status}`);
      return true;
    } catch (error) {
      console.log("Error updating setting:", error);
      notify.error("Failed to apply settings");
      return false;
    }
  };

  const handleCavemanEnabled = (value: boolean): void => {
    const previous = cavemanEnabled;
    setCavemanEnabled(value);
    void patchSetting({ cavemanEnabled: value }).then((ok) => {
      if (!ok) setCavemanEnabled(previous);
    });
  };

  const handleCavemanLevel = (level: string): void => {
    const previous = cavemanLevel;
    setCavemanLevel(level);
    void patchSetting({ cavemanLevel: level }).then((ok) => {
      if (!ok) setCavemanLevel(previous);
    });
  };

  const fetchData = async (): Promise<void> => {
    try {
      const keysRes = await fetch("/api/keys");
      // Check status before .json(): a 401 returns an HTML login page,
      // and keys = [] would render as "No API keys yet".
      if (!keysRes.ok) throw new Error(`${translate("Failed to load API keys")} (${keysRes.status}).`);
      const keysData = await keysRes.json();
      if (keysRes.ok) {
        setKeysLoadError(null);
        let keys = keysData.keys || [];
        // 9router parity: auto-provision a default key for first-time users so
        // the endpoint works out of the box.
        if (keys.length === 0) {
          try {
            const createRes = await fetch("/api/keys", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({ name: "Default Key" }),
            });
            if (createRes.ok) {
              const refetch = await fetch("/api/keys");
              const refetchData = await refetch.json();
              if (refetch.ok) keys = refetchData.keys || [];
            }
          } catch {
            /* fall through to empty render */
          }
        }
        setKeys(keys);
      }
    } catch (error) {
      console.log("Error fetching data:", error);
      setKeysLoadError(
        error instanceof Error ? error.message : "An error occurred. Please try again.",
      );
    } finally {
      setLoading(false);
    }
  };

  // ──── Cloudflare Tunnel handlers
  // Ping tunnel health until reachable, also check backend status to detect process die
  const pingTunnelHealth = async (url: string): Promise<boolean> => {
    setTunnelLoading(true);
    setTunnelProgress("Waiting for tunnel ready...");
    const healthUrl = `${url}/api/health`;
    const start = Date.now();
    while (Date.now() - start < TUNNEL_PING_MAX_MS) {
      await new Promise((r) => setTimeout(r, TUNNEL_PING_INTERVAL_MS));
      try {
        const ping = await fetch(healthUrl, { mode: "no-cors", cache: "no-store" });
        if (ping.ok || ping.type === "opaque") {
          setTunnelEnabled(true);
          setTunnelLoading(false);
          setTunnelProgress("");
          return true;
        }
      } catch { /* not ready yet */ }
      // Every 5 pings (~10s), check if backend process still alive
      if ((Date.now() - start) % 10000 < TUNNEL_PING_INTERVAL_MS) {
        try {
          const statusRes = await fetch("/api/tunnel/status");
          if (statusRes.ok) {
            const status = await statusRes.json();
            if (!status.tunnel?.enabled) {
              setTunnelStatus({ type: "error", message: "Tunnel process stopped unexpectedly." });
              setTunnelLoading(false);
              setTunnelProgress("");
              return false;
            }
          }
        } catch { /* ignore */ }
      }
    }
    setTunnelStatus({ type: "error", message: "Tunnel created but not reachable. Please try again." });
    setTunnelLoading(false);
    setTunnelProgress("");
    return false;
  };

  const handleEnableTunnel = async (): Promise<void> => {
    setShowEnableTunnelModal(false);
    setTunnelLoading(true);
    setTunnelStatus(null);
    setTunnelProgress("Creating tunnel...");

    // Poll download progress while enable request is pending
    let polling = true;
    const pollProgress = async (): Promise<void> => {
      while (polling) {
        try {
          const r = await fetch("/api/tunnel/status");
          if (r.ok) {
            const s = await r.json();
            if (s.download?.downloading) {
              setTunnelProgress(translate("Downloading cloudflared... {0}%", s.download.progress));
            } else if (polling) {
              setTunnelProgress("Creating tunnel...");
            }
          }
        } catch { /* ignore */ }
        await new Promise((r) => setTimeout(r, 1000));
      }
    };
    pollProgress();

    try {
      const res = await fetch("/api/tunnel/enable", { method: "POST" });
      polling = false;
      const data = await res.json();
      if (!res.ok) {
        setTunnelStatus({ type: "error", message: data.error || "Failed to enable tunnel" });
        return;
      }

      const url = data.publicUrl || data.tunnelUrl;
      if (!url) {
        setTunnelStatus({ type: "error", message: "No tunnel URL returned" });
        return;
      }

      setTunnelUrl(data.tunnelUrl || "");
      setTunnelPublicUrl(data.publicUrl || "");
      await pingTunnelHealth(url);
    } catch (error) {
      setTunnelStatus({ type: "error", message: (error as Error).message });
    } finally {
      polling = false;
      setTunnelLoading(false);
      setTunnelProgress("");
    }
  };

  const handleDisableTunnel = async (): Promise<void> => {
    setTunnelLoading(true);
    setTunnelStatus(null);
    try {
      const res = await fetch("/api/tunnel/disable", { method: "POST" });
      const data = await res.json();
      if (res.ok) {
        setTunnelEnabled(false);
        setTunnelUrl("");
        setTunnelPublicUrl("");
        setShowDisableTunnelModal(false);
        setTunnelStatus({ type: "success", message: "Tunnel disabled" });
      } else {
        setTunnelStatus({ type: "error", message: data.error || "Failed to disable tunnel" });
      }
    } catch (error) {
      setTunnelStatus({ type: "error", message: (error as Error).message });
    } finally {
      setTunnelLoading(false);
    }
  };

  // ──── Tailscale handlers
  const checkTailscaleInstalled = async (): Promise<{ installed: boolean }> => {
    setTsInstalled(null);
    try {
      const res = await fetch("/api/tunnel/tailscale-check");
      if (res.ok) {
        const data = await res.json();
        setTsInstalled(data.installed);
        return data;
      }
    } catch { /* ignore */ }
    setTsInstalled(false);
    return { installed: false };
  };

  const handleInstallTailscale = async (): Promise<void> => {
    setTsInstalling(true);
    setTsStatus(null);
    setTsInstallLog([]);
    try {
      const res = await fetch("/api/tunnel/tailscale-install", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ sudoPassword: tsSudoPassword }),
      });
      setTsSudoPassword("");

      const reader = res.body?.getReader();
      if (!reader) {
        throw new Error("No response body");
      }
      const decoder = new TextDecoder();
      let buffer = "";

      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        const parts = buffer.split("\n\n");
        buffer = parts.pop() || "";
        for (const part of parts) {
          const lines = part.split("\n");
          let event = "progress";
          let data: { message?: string; error?: string } | null = null;
          for (const line of lines) {
            if (line.startsWith("event: ")) event = line.slice(7).trim();
            if (line.startsWith("data: ")) {
              try { data = JSON.parse(line.slice(6)); } catch { /* skip */ }
            }
          }
          if (!data) continue;
          if (event === "progress" && data.message) {
            setTsInstallLog((prev) => [...prev.slice(-50), data.message]);
          } else if (event === "done") {
            setTsInstalled(true);
            setTsInstalling(false);
            return;
          } else if (event === "error") {
            setTsStatus({ type: "error", message: data.error || "Install failed" });
          }
        }
      }
    } catch (e) {
      setTsStatus({ type: "error", message: (e as Error).message });
    } finally {
      setTsInstalling(false);
    }
  };

  // Ping Tailscale health until reachable
  const pingTsHealth = async (url: string): Promise<boolean> => {
    setTsProgress("Waiting for Tailscale ready...");
    const healthUrl = `${url}/api/health`;
    const start = Date.now();
    while (Date.now() - start < TUNNEL_PING_MAX_MS) {
      await new Promise((r) => setTimeout(r, TUNNEL_PING_INTERVAL_MS));
      try {
        const ping = await fetch(healthUrl, { mode: "no-cors", cache: "no-store" });
        if (ping.ok || ping.type === "opaque") return true;
      } catch { /* not ready yet */ }
    }
    return false;
  };

  // The user has to complete Tailscale's own OAuth/Funnel consent in a browser
  // window, so the connect flow parks here until they do. Both the URL and the
  // label travel together: the window is usually pre-opened and redirected, but
  // the user still needs a button to re-open it if the popup was blocked.
  const requestUserAuth = (url: string, label: string): void => {
    setTsAuthUrl(url);
    setTsAuthLabel(label);
  };
  const clearUserAuth = (): void => {
    setTsAuthUrl("");
    setTsAuthLabel("");
  };

  const handleConnectTailscale = async (preOpenedTab: Window | null): Promise<void> => {
    const tab = preOpenedTab || null;
    setShowTsModal(false);
    setTsConnecting(true);
    setTsLoading(true);
    setTsStatus(null);
    setTsProgress("Connecting...");
    try {
      const res = await fetch("/api/tunnel/tailscale-enable", { method: "POST" });
      const data = await res.json();

      if (res.ok && data.success) {
        if (tab) tab.close();
        setTsUrl(data.tunnelUrl || "");
        const reachable = await pingTsHealth(data.tunnelUrl);
        if (reachable) {
          setTsEnabled(true);
          setTsStatus(null);
        } else {
          setTsEnabled(true);
          setTsStatus({ type: "warning", message: "Connected but not reachable yet." });
        }
        return;
      }

      // Needs login: redirect pre-opened tab or open new
      if (data.needsLogin && data.authUrl) {
        requestUserAuth(data.authUrl, "Open Login Page");
        if (tab) tab.location.href = data.authUrl;
        else window.open(data.authUrl, "tailscale_auth", "width=600,height=700");
        setTsProgress('Login required — click "Open Login Page" to continue');
        for (let i = 0; i < 40; i++) {
          await new Promise((r) => setTimeout(r, 3000));
          try {
            const r2 = await fetch("/api/tunnel/tailscale-check");
            if (r2.ok) {
              const check = await r2.json();
              if (check.loggedIn) {
                setTsProgress("Starting funnel...");
                const res2 = await fetch("/api/tunnel/tailscale-enable", { method: "POST" });
                const data2 = await res2.json();
                if (res2.ok && data2.success) {
                  if (tab) tab.close();
                  setTsUrl(data2.tunnelUrl || "");
                  const ok2 = await pingTsHealth(data2.tunnelUrl);
                  if (ok2) {
                    setTsEnabled(true);
                    setTsStatus(null);
                  } else {
                    setTsEnabled(true);
                    setTsStatus({ type: "warning", message: "Connected but not reachable yet." });
                  }
                } else if (data2.funnelNotEnabled && data2.enableUrl) {
                  await pollFunnelEnable(data2.enableUrl, tab);
                } else {
                  setTsStatus({ type: "error", message: data2.error || "Failed to start funnel" });
                }
                return;
              }
            }
          } catch { /* retry */ }
        }
        setTsStatus({ type: "error", message: "Login timed out. Please try again." });
        return;
      }

      // Funnel not enabled: redirect pre-opened tab
      if (data.funnelNotEnabled && data.enableUrl) {
        requestUserAuth(data.enableUrl, "Open Funnel Settings");
        await pollFunnelEnable(data.enableUrl, tab);
        return;
      }

      if (tab) tab.close();
      setTsStatus({ type: "error", message: data.error || "Failed to connect" });
    } catch (error) {
      if (tab) tab.close();
      setTsStatus({ type: "error", message: (error as Error).message });
    } finally {
      setTsLoading(false);
      setTsConnecting(false);
      setTsProgress("");
      clearUserAuth();
    }
  };

  const pollFunnelEnable = async (enableUrl: string, tab: Window | null): Promise<void> => {
    requestUserAuth(enableUrl, "Open Funnel Settings");
    if (tab) tab.location.href = enableUrl;
    else window.open(enableUrl, "tailscale_auth", "width=600,height=700");
    setTsProgress('Click "Open Funnel Settings" to enable Funnel...');
    for (let i = 0; i < 40; i++) {
      await new Promise((r) => setTimeout(r, 3000));
      try {
        const res = await fetch("/api/tunnel/tailscale-enable", { method: "POST" });
        const data = await res.json();
        if (res.ok && data.success) {
          if (tab) tab.close();
          setTsUrl(data.tunnelUrl || "");
          const ok3 = await pingTsHealth(data.tunnelUrl);
          if (ok3) {
            setTsEnabled(true);
            setTsStatus(null);
          } else {
            setTsEnabled(true);
            setTsStatus({ type: "warning", message: "Connected but not reachable yet." });
          }
          return;
        }
        if (data.funnelNotEnabled) continue;
        if (data.error) {
          setTsStatus({ type: "error", message: data.error });
          return;
        }
      } catch { /* retry */ }
    }
    setTsStatus({ type: "error", message: "Timed out waiting for Funnel to be enabled." });
  };

  const handleDisableTailscale = async (): Promise<void> => {
    setTsLoading(true);
    setTsStatus(null);
    try {
      const res = await fetch("/api/tunnel/tailscale-disable", { method: "POST" });
      const data = await res.json();
      if (res.ok) {
        setTsEnabled(false);
        setTsUrl("");
        setShowDisableTsModal(false);
        setTsStatus({ type: "success", message: "Tailscale disabled" });
      } else {
        setTsStatus({ type: "error", message: data.error || "Failed to disable Tailscale" });
      }
    } catch (e) {
      setTsStatus({ type: "error", message: (e as Error).message });
    } finally {
      setTsLoading(false);
    }
  };

  const isLoginUnsafe = !requireLogin || !hasPassword;

  const handleOpenTsModal = async (): Promise<void> => {
    if (isLoginUnsafe) {
      setTsStatus({
        type: "error",
        message:
          "Security required: enable Require Login and set a strong password in Settings before exposing Tailscale/Funnel.",
      });
      return;
    }
    if (!requireApiKey) {
      setTsStatus({
        type: "error",
        message: 'Security required: Enable "Require API key" before activating Tailscale.',
      });
      return;
    }
    setTsStatus(null);
    setTsInstallLog([]);
    setShowTsModal(true);
    await checkTailscaleInstalled();
  };

  const handleCreateKey = async (): Promise<void> => {
    if (!newKeyName.trim()) return;

    const budget = parseFloat(newKeyBudget);
    const body: Record<string, unknown> = { name: newKeyName };
    if (!Number.isNaN(budget) && budget > 0) {
      body.monthlyBudgetUsd = budget;
    }

    try {
      const res = await fetch("/api/keys", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      const data = await res.json();

      if (res.ok) {
        setCreatedKey(data.key);
        await fetchData();
        setNewKeyName("");
        setNewKeyBudget("");
        setShowAddModal(false);
      } else {
        notify.error(data?.error || "An error occurred. Please try again.");
      }
    } catch (error) {
      console.log("Error creating key:", error);
      notify.error("An error occurred. Please try again.");
    }
  };

  const deleteKey = async (id: string): Promise<void> => {
    try {
      const res = await fetch(`/api/keys/${id}`, { method: "DELETE" });
      if (res.ok) {
        setKeys((prev) => prev.filter((k) => k.id !== id));
        // Clean up visibility state
        setVisibleKeys((prev) => {
          const next = new Set(prev);
          next.delete(id);
          return next;
        });
        notify.success("API key deleted");
      } else {
        notify.error("Failed to delete API key");
      }
    } catch (error) {
      console.log("Error deleting key:", error);
      notify.error("Failed to delete API key");
    }
  };

  const handleToggleKey = async (id: string, isActive: boolean): Promise<void> => {
    try {
      const res = await fetch(`/api/keys/${id}`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ isActive }),
      });
      if (res.ok) {
        setKeys(prev => prev.map(k => k.id === id ? { ...k, isActive } : k));
      }
    } catch (error) {
      console.log("Error toggling key:", error);
    }
  };

  // Save a key's access (restricted flag + allow list) — PUT /api/keys/{id}
  // with `{ access }`, same as 9router EndpointPageClient.js:679-695.
  const handleUpdateKeyAccess = async (id: string, access: KeyAccess): Promise<void> => {
    try {
      const res = await fetch(`/api/keys/${id}`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ access }),
      });
      const data = await res.json().catch(() => ({}));
      if (res.ok && data.key) {
        setKeys((prev) =>
          prev.map((k) =>
            k.id === id ? { ...k, access: data.key.access } : k,
          ),
        );
      } else {
        console.log("Error updating key access:", data.error || res.status);
        notify.error(data.error || "Failed to update key access");
      }
    } catch (error) {
      console.log("Error updating key access:", error);
      notify.error("Failed to update key access");
    }
  };

  const maskKey = (fullKey: string): string => {
    if (!fullKey) return "";
    return fullKey.length > 8 ? fullKey.slice(0, 8) + "..." : fullKey;
  };

  const toggleKeyVisibility = (keyId: string): void => {
    setVisibleKeys(prev => {
      const next = new Set(prev);
      if (next.has(keyId)) next.delete(keyId);
      else next.add(keyId);
      return next;
    });
  };

  const [baseUrl, setBaseUrl] = useState<string>("/v1");

  // Hydration fix: Only access window on client side
  useEffect(() => {
    if (typeof window !== "undefined") {
      setBaseUrl(`${window.location.origin}/v1`);
    }
  }, []);

  if (loading) {
    return (
      <div className="flex flex-col gap-8">
        <CardSkeleton />
        <CardSkeleton />
      </div>
    );
  }

  const currentEndpoint = baseUrl;

  return (
    <div className="flex flex-col gap-8">
      {settingsLoadError && (
        <LoadError message={settingsLoadError} onRetry={() => void loadSettings()} />
      )}
      {/* Endpoint Card */}
      <Card>
        <h2 className="text-lg font-semibold mb-4 flex items-center gap-2">
          <span aria-hidden="true" className="material-symbols-outlined text-primary">api</span>
          API Endpoint
        </h2>

        {/* Endpoint rows */}
        <div className="flex flex-col gap-2">
          {/* Local */}
          <EndpointRow
            label="Local"
            url={currentEndpoint}
            copyId="local_url"
            copied={copied}
            onCopy={copy}
          />
          {/* Cloudflare Tunnel */}
          <div className="flex items-center gap-2">
            <span className={`text-xs font-mono px-1.5 py-0.5 rounded shrink-0 min-w-[88px] text-center ${
              tunnelEnabled ? "bg-primary/10 text-primary" : "bg-surface-2 text-text-muted"
            }`}>Tunnel</span>
            {tunnelEnabled && !tunnelLoading && tunnelReachable ? (
              <>
                <Input value={`${tunnelPublicUrl || tunnelUrl}/v1`} readOnly className="flex-1 font-mono text-sm" />
                <button aria-label="Copy"
                  onClick={() => copy(`${tunnelPublicUrl || tunnelUrl}/v1`, "tunnel_url")}
                  className="p-2 hover:bg-black/5 dark:hover:bg-white/5 rounded text-text-muted hover:text-primary transition-colors shrink-0"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">{copied === "tunnel_url" ? "check" : "content_copy"}</span>
                </button>
                <button
                  onClick={() => setShowDisableTunnelModal(true)}
                  className="p-2 hover:bg-red-500/10 rounded text-red-700 dark:text-red-400 transition-colors shrink-0"
                  title="Disable Tunnel"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">power_settings_new</span>
                </button>
              </>
            ) : tunnelEnabled && !tunnelLoading && !tunnelReachable ? (
              <>
                <div className="flex-1 flex items-center gap-2 px-3 py-1.5 rounded border border-amber-300/60 dark:border-amber-700/50 bg-amber-500/5 text-sm text-amber-800 dark:text-amber-400">
                  <span aria-hidden="true" className="material-symbols-outlined animate-spin text-sm">progress_activity</span>
                  {tunnelEverReachable ? "Tunnel reconnecting..." : "Checking tunnel..."}
                </div>
                <button
                  onClick={() => setShowDisableTunnelModal(true)}
                  className="p-2 hover:bg-red-500/10 rounded text-red-700 dark:text-red-400 transition-colors shrink-0"
                  title="Disable Tunnel"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">power_settings_new</span>
                </button>
              </>
            ) : tunnelLoading ? (
              <>
                <div className="flex-1 flex items-center gap-2 px-3 py-1.5 rounded border border-border bg-input text-sm text-text-muted">
                  <span aria-hidden="true" className="material-symbols-outlined animate-spin text-sm">progress_activity</span>
                  {tunnelProgress || "Creating tunnel..."}
                </div>
                <button
                  onClick={() => { setTunnelLoading(false); setTunnelProgress(""); }}
                  className="p-2 hover:bg-red-500/10 rounded text-red-700 dark:text-red-400 transition-colors shrink-0"
                  title="Stop"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">power_settings_new</span>
                </button>
              </>
            ) : tunnelStatus?.type === "error" ? (
              <>
                <div className="flex-1 flex items-center gap-2 px-3 py-1.5 rounded border border-red-300 dark:border-red-800 bg-red-500/5 text-sm text-red-700 dark:text-red-400">
                  <span aria-hidden="true" className="material-symbols-outlined text-sm">error</span>
                  {tunnelStatus.message}
                </div>
                <Button size="sm" icon="cloud_upload" onClick={() => setShowEnableTunnelModal(true)}>Enable</Button>
              </>
            ) : tunnelChecking ? (
              <>
                <div className="flex-1 flex items-center gap-2 px-3 py-1.5 rounded border border-border bg-input text-sm text-text-muted">
                  <span aria-hidden="true" className="material-symbols-outlined animate-spin text-sm">progress_activity</span>
                  Checking...
                </div>
                <button
                  onClick={() => setTunnelChecking(false)}
                  className="p-2 hover:bg-red-500/10 rounded text-red-700 dark:text-red-400 transition-colors shrink-0"
                  title="Stop"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">power_settings_new</span>
                </button>
              </>
            ) : (
              <Button
                size="sm"
                icon="cloud_upload"
                onClick={() => {
                  if (isLoginUnsafe) {
                    setTunnelStatus({
                      type: "error",
                      message:
                        "Security required: enable Require Login and set a strong password in Settings before activating the tunnel.",
                    });
                    return;
                  }
                  if (!requireApiKey) {
                    setTunnelStatus({ type: "error", message: "Security required: Enable \"Require API key\" before activating the tunnel." });
                    return;
                  }
                  setShowEnableTunnelModal(true);
                }}
              >
                Enable
              </Button>
            )}
          </div>
          {/* Tailscale */}
          <div className="flex items-center gap-2">
            <span className={`text-xs font-mono px-1.5 py-0.5 rounded shrink-0 min-w-[88px] text-center ${
              tsEnabled ? "bg-primary/10 text-primary" : "bg-surface-2 text-text-muted"
            }`}>Tailscale</span>
            {tsEnabled && !tsLoading && !tsConnecting && tsReachable ? (
              <>
                <Input value={`${tsUrl}/v1`} readOnly className="flex-1 font-mono text-sm" />
                <button aria-label="Copy"
                  onClick={() => copy(`${tsUrl}/v1`, "ts_url")}
                  className="p-2 hover:bg-black/5 dark:hover:bg-white/5 rounded text-text-muted hover:text-primary transition-colors shrink-0"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">{copied === "ts_url" ? "check" : "content_copy"}</span>
                </button>
                <button
                  onClick={() => setShowDisableTsModal(true)}
                  className="p-2 hover:bg-red-500/10 rounded text-red-700 dark:text-red-400 transition-colors shrink-0"
                  title="Disable Tailscale"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">power_settings_new</span>
                </button>
              </>
            ) : tsEnabled && !tsLoading && !tsConnecting && !tsReachable ? (
              <>
                <div className="flex-1 flex items-center gap-2 px-3 py-1.5 rounded border border-amber-300/60 dark:border-amber-700/50 bg-amber-500/5 text-sm text-amber-800 dark:text-amber-400">
                  <span aria-hidden="true" className="material-symbols-outlined animate-spin text-sm">progress_activity</span>
                  {tsEverReachable ? "Tailscale reconnecting..." : "Checking Tailscale..."}
                </div>
                <button
                  onClick={() => { setShowDisableTsModal(true); clearUserAuth(); }}
                  className="p-2 hover:bg-red-500/10 rounded text-red-700 dark:text-red-400 transition-colors shrink-0"
                  title="Disable Tailscale"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">power_settings_new</span>
                </button>
              </>
            ) : (tsLoading || tsConnecting) ? (
              <>
                <div className="flex-1 flex items-center gap-2 px-3 py-1.5 rounded border border-border bg-input text-sm text-text-muted">
                  <span aria-hidden="true" className="material-symbols-outlined animate-spin text-sm">progress_activity</span>
                  {tsProgress || "Connecting..."}
                </div>
                {tsAuthUrl && (
                  <Button
                    size="sm"
                    variant="secondary"
                    icon="open_in_new"
                    onClick={() => window.open(tsAuthUrl, "tailscale_auth", "width=600,height=700,noopener,noreferrer")}
                    title="Re-open auth window"
                  >
                    {tsAuthLabel || "Open"}
                  </Button>
                )}
                <button
                  onClick={() => { setTsLoading(false); setTsConnecting(false); setTsProgress(""); clearUserAuth(); }}
                  className="p-2 hover:bg-red-500/10 rounded text-red-700 dark:text-red-400 transition-colors shrink-0"
                  title="Stop"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">power_settings_new</span>
                </button>
              </>
            ) : tsStatus?.type === "error" ? (
              <>
                <div className="flex-1 flex items-center gap-2 px-3 py-1.5 rounded border border-red-300 dark:border-red-800 bg-red-500/5 text-sm text-red-700 dark:text-red-400">
                  <span aria-hidden="true" className="material-symbols-outlined text-sm">error</span>
                  {tsStatus.message}
                </div>
                <Button size="sm" icon="vpn_lock" onClick={handleOpenTsModal}>Enable</Button>
              </>
            ) : (
              <Button
                size="sm"
                icon="vpn_lock"
                onClick={handleOpenTsModal}
                className="bg-linear-to-r from-indigo-500 to-purple-500 hover:from-indigo-600 hover:to-purple-600 text-white!"
              >
                Enable
              </Button>
            )}
          </div>
        </div>

        {/* Security warnings: pre-enable login unsafe, remote host, active tunnel/ts */}
        {(isLoginUnsafe || isRemoteHost || tunnelEnabled || tsEnabled) && (
          <div className="mt-4 flex flex-col gap-2">
            {isLoginUnsafe && !tunnelEnabled && !tsEnabled && (
              <SecurityWarning
                message={
                  !requireLogin
                    ? "Require login is disabled — enable it and set a password before exposing a tunnel or Tailscale Funnel."
                    : "Dashboard password is not set — set a strong password in Settings before exposing a public endpoint."
                }
                action={{ label: "Open Settings", href: "/dashboard/profile" }}
              />
            )}
            {isRemoteHost && !requireApiKey && (
              <SecurityWarning
                message="Endpoint is exposed without an API key."
                action={{ label: "Enable", href: "#require-api-key" }}
              />
            )}
            {(tunnelEnabled || tsEnabled) && !requireApiKey && !isRemoteHost && (
              <SecurityWarning
                message="Require API key is disabled — your endpoint is publicly accessible without authentication."
                action={{ label: "Enable", href: "#require-api-key" }}
              />
            )}
            {(tunnelEnabled || tsEnabled) && isLoginUnsafe && (
              <SecurityWarning
                message={
                  !requireLogin
                    ? "Require login is disabled — anyone can access your dashboard via tunnel."
                    : "Dashboard uses the default password — set a strong one in Settings."
                }
                action={{ label: "Open Settings", href: "/dashboard/profile" }}
              />
            )}
          </div>
        )}

        {/* Tunnel dashboard access option */}
        {(tunnelEnabled || tsEnabled) && (
          <div className="mt-4 pt-4 border-t border-border flex items-center gap-3">
            <Toggle
              checked={tunnelDashboardAccess}
              aria-label="Allow dashboard access via tunnel"
              onChange={() => handleTunnelDashboardAccess(!tunnelDashboardAccess)}
            />
            <div className="flex items-center gap-1.5">
              <p className="font-medium text-sm">Allow dashboard access via tunnel</p>
              <Tooltip text="When enabled, the dashboard can be accessed through your tunnel or Tailscale URL (login still required). When disabled, dashboard access via tunnel/Tailscale is completely blocked." />
            </div>
          </div>
        )}
      </Card>

      {/* Response Cache hit-rate */}
      <CacheStatsCard />

      {/* Token Saver (RTK + Caveman) */}
      <Card id="rtk">
        <div className="flex items-center justify-between mb-2">
          <h2 className="text-lg font-semibold flex items-center gap-2">
            <span aria-hidden="true" className="material-symbols-outlined text-primary">bolt</span>
            Token Saver
          </h2>
        </div>
        <div className="flex items-center justify-between pt-2 pb-4 border-b border-border gap-4">
          <div className="min-w-0 flex-1">
            <p className="font-medium">
              Compress tool output{" "}
              <a
                href="https://github.com/rtk-ai/rtk"
                target="_blank"
                rel="noreferrer"
                className="text-xs font-normal text-primary underline hover:opacity-80"
              >
                (RTK)
              </a>
            </p>
            <p className="text-sm text-text-muted">
              git/grep/ls/tree/logs → 60-90% fewer input tokens
            </p>
          </div>
          <Toggle
            checked={rtkEnabled}
            aria-label="Compress tool output (RTK)"
            onChange={() => handleRtkEnabled(!rtkEnabled)}
          />
        </div>
        <div className="flex items-center justify-between pt-4 gap-4 flex-wrap">
          <div className="min-w-0 flex-1">
            <p className="font-medium">
              Compress LLM output{" "}
              <a
                href="https://github.com/JuliusBrussee/caveman"
                target="_blank"
                rel="noreferrer"
                className="text-xs font-normal text-primary underline hover:opacity-80"
              >
                (Caveman)
              </a>
            </p>
            <p className="text-sm text-text-muted">
              Terse-style system prompt → ~65% fewer output tokens (up to 87%)
            </p>
          </div>
          <div className="flex items-center gap-3 shrink-0">
            {cavemanEnabled && (
              <div className="flex items-center gap-1.5">
                {visibleCavemanLevels.map((lvl) => (
                  <button
                    key={lvl.id}
                    onClick={() => handleCavemanLevel(lvl.id)}
                    className={`px-3 py-1.5 rounded text-xs font-medium border transition-colors ${
                      cavemanLevel === lvl.id
                        ? "bg-primary text-white border-primary"
                        : "bg-transparent border-border text-text-muted hover:bg-surface-2"
                    }`}
                    title={lvl.desc}
                  >
                    {lvl.label}
                  </button>
                ))}
              </div>
            )}
            <Toggle
              checked={cavemanEnabled}
              aria-label="Compress LLM output (Caveman)"
              onChange={() => handleCavemanEnabled(!cavemanEnabled)}
            />
          </div>
        </div>
      </Card>

      {/* API Keys */}
      <Card id="require-api-key">
        <div className="flex items-center justify-between mb-4">
          <h2 className="text-lg font-semibold flex items-center gap-2">
            <span aria-hidden="true" className="material-symbols-outlined text-primary">vpn_key</span>
            API Keys
          </h2>
          <Button icon="add" onClick={() => setShowAddModal(true)}>
            Create Key
          </Button>
        </div>

        <div className="flex items-center justify-between pb-4 mb-4 border-b border-border">
          <div>
            <p className="font-medium">Require API key</p>
            <p className="text-sm text-text-muted">
              Requests without a valid key will be rejected
            </p>
          </div>
          <Toggle
            checked={requireApiKey}
            aria-label="Require API key"
            onChange={() => handleRequireApiKey(!requireApiKey)}
          />
        </div>

        {keysLoadError && (
          <div className="pb-4">
            <LoadError message={keysLoadError} onRetry={() => void fetchData()} />
          </div>
        )}
        {keys.length === 0 && keysLoadError ? null : keys.length === 0 ? (
          <div className="text-center py-12">
            <div className="inline-flex items-center justify-center w-16 h-16 rounded-full bg-primary/10 text-primary mb-4">
              <span aria-hidden="true" className="material-symbols-outlined text-[32px]">vpn_key</span>
            </div>
            <p className="text-text-main font-medium mb-1">No API keys yet</p>
            <p className="text-sm text-text-muted mb-4">Create your first API key to get started</p>
            <Button icon="add" onClick={() => setShowAddModal(true)}>
              Create Key
            </Button>
          </div>
        ) : (
          <div className="flex flex-col">
            {keys.map((key) => (
              <div
                key={key.id}
                className={`group flex items-center justify-between py-3 border-b border-black/[0.03] dark:border-white/[0.03] last:border-b-0 ${key.isActive === false ? "opacity-60" : ""}`}
              >
                <div className="flex-1 min-w-0">
                  <p className="text-sm font-medium">{key.name}</p>
                  <div className="flex items-center gap-2 mt-1">
                    <code className="text-xs text-text-muted font-mono">
                      {visibleKeys.has(key.id) ? key.key : maskKey(key.key)}
                    </code>
                    <button
                      onClick={() => toggleKeyVisibility(key.id)}
                      className="p-1 hover:bg-black/5 dark:hover:bg-white/5 rounded text-text-muted hover:text-primary opacity-0 group-hover:opacity-100 focus-visible:opacity-100 group-focus-within:opacity-100 transition-all"
                      title={visibleKeys.has(key.id) ? "Hide key" : "Show key"}
                    >
                      <span aria-hidden="true" className="material-symbols-outlined text-[14px]">
                        {visibleKeys.has(key.id) ? "visibility_off" : "visibility"}
                      </span>
                    </button>
                    <button aria-label="Copy"
                      onClick={() => copy(key.key, key.id)}
                      className="p-1 hover:bg-black/5 dark:hover:bg-white/5 rounded text-text-muted hover:text-primary opacity-0 group-hover:opacity-100 focus-visible:opacity-100 group-focus-within:opacity-100 transition-all"
                    >
                      <span aria-hidden="true" className="material-symbols-outlined text-[14px]">
                        {copied === key.id ? "check" : "content_copy"}
                      </span>
                    </button>
                  </div>
                  <p className="text-xs text-text-muted mt-1">
                    Created {new Date(key.createdAt).toLocaleDateString()}
                    {typeof key.monthlyBudgetUsd === "number" && (
                      <> · Budget ${key.monthlyBudgetUsd.toFixed(2)}/mo</>
                    )}
                  </p>
                  {key.isActive === false && (
                    <p className="text-xs text-orange-800 dark:text-orange-400 mt-1">Paused</p>
                  )}
                  <KeyAccessControls
                    apiKey={key}
                    onChange={(access) => handleUpdateKeyAccess(key.id, access)}
                    onRequestRestrict={() => setRestrictKeyTarget(key)}
                  />
                </div>
                <div className="flex items-center gap-2">
                  <Toggle
                    size="sm"
                    checked={key.isActive ?? true}
                    onChange={(checked: boolean) => {
                      if (key.isActive && !checked) {
                        setPauseKeyTarget(key);
                      } else {
                        handleToggleKey(key.id, checked);
                      }
                    }}
                    title={key.isActive ? "Pause key" : "Resume key"}
                  />
                  <button aria-label="Delete API key"
                    onClick={() => setDeleteKeyTarget(key)}
                    className="p-2 hover:bg-red-500/10 rounded text-red-700 dark:text-red-400 opacity-0 group-hover:opacity-100 focus-visible:opacity-100 group-focus-within:opacity-100 transition-all"
                  >
                    <span aria-hidden="true" className="material-symbols-outlined text-[18px]">delete</span>
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </Card>

      {/* Add Key Modal */}
      <Modal
        isOpen={showAddModal}
        title="Create API Key"
        onClose={() => {
          setShowAddModal(false);
          setNewKeyName("");
          setNewKeyBudget("");
        }}
      >
        <div className="flex flex-col gap-4">
          <Input
            label="Key Name"
            value={newKeyName}
            onChange={(e: ChangeEvent<HTMLInputElement>) => setNewKeyName(e.target.value)}
            placeholder="Production Key"
          />
          <Input
            label="Monthly Budget (USD, optional)"
            type="number"
            min="0"
            step="0.01"
            value={newKeyBudget}
            onChange={(e: ChangeEvent<HTMLInputElement>) => setNewKeyBudget(e.target.value)}
            placeholder="e.g. 10.00"
          />
          <div className="flex gap-2">
            <Button onClick={handleCreateKey} fullWidth disabled={!newKeyName.trim()}>
              Create
            </Button>
            <Button
              onClick={() => {
                setShowAddModal(false);
                setNewKeyName("");
              }}
              variant="ghost"
              fullWidth
            >
              Cancel
            </Button>
          </div>
        </div>
      </Modal>

      {/* Created Key Modal */}
      <Modal
        isOpen={!!createdKey}
        title="API Key Created"
        onClose={() => setCreatedKey(null)}
      >
        <div className="flex flex-col gap-4">
          <div className="bg-yellow-50 dark:bg-yellow-900/20 border border-yellow-200 dark:border-yellow-800 rounded-lg p-4">
            <p className="text-sm text-yellow-800 dark:text-yellow-200 mb-2 font-medium">
              Save this key now!
            </p>
            <p className="text-sm text-yellow-800 dark:text-yellow-300">
              Store this key securely. You can view or copy it later from the API Keys list.
            </p>
          </div>
          <div className="flex gap-2">
            <Input
              value={createdKey || ""}
              readOnly
              className="flex-1 font-mono text-sm"
            />
            <Button
              variant="secondary"
              icon={copied === "created_key" ? "check" : "content_copy"}
              onClick={() => copy(createdKey || "", "created_key")}
            >
              {copied === "created_key" ? "Copied!" : "Copy"}
            </Button>
          </div>
          <Button onClick={() => setCreatedKey(null)} fullWidth>
            Done
          </Button>
        </div>
      </Modal>

      {/* Enable Tunnel Modal */}
      <Modal
        isOpen={showEnableTunnelModal}
        title="Enable Tunnel"
        onClose={() => setShowEnableTunnelModal(false)}
      >
        <div className="flex flex-col gap-4">
          <div className="bg-surface-2 border border-border-subtle rounded-lg p-4">
            <div className="flex items-start gap-3">
              <span aria-hidden="true" className="material-symbols-outlined text-primary">cloud_upload</span>
              <div>
                <p className="text-sm text-text-main font-medium mb-1">
                  Cloudflare Tunnel
                </p>
                <p className="text-sm text-text-muted">
                  Expose your local OpenProxy to the internet. No port forwarding, no static IP needed. Share endpoint URL with your team or use it in Cursor, Cline, and other AI tools from anywhere.
                </p>
              </div>
            </div>
          </div>

          <div className="grid grid-cols-2 gap-3">
            {TUNNEL_BENEFITS.map((benefit) => (
              <div key={benefit.title} className="flex flex-col items-center text-center p-3 rounded-lg bg-sidebar/50">
                <span aria-hidden="true" className="material-symbols-outlined text-xl text-primary mb-1">{benefit.icon}</span>
                <p className="text-xs font-semibold">{benefit.title}</p>
                <p className="text-xs text-text-muted">{benefit.desc}</p>
              </div>
            ))}
          </div>

          <p className="text-xs text-text-muted">
            Requires outbound port 7844 (TCP/UDP). Connection may take 10-30s.
          </p>

          <div className="flex gap-2">
            <Button onClick={handleEnableTunnel} fullWidth>
              Start Tunnel
            </Button>
            <Button onClick={() => setShowEnableTunnelModal(false)} variant="ghost" fullWidth>Cancel</Button>
          </div>
        </div>
      </Modal>

      {/* Disable Cloudflare Tunnel Modal */}
      <Modal
        isOpen={showDisableTunnelModal}
        title="Disable Tunnel"
        onClose={() => !tunnelLoading && setShowDisableTunnelModal(false)}
      >
        <div className="flex flex-col gap-4">
          <p className="text-sm text-text-muted">The Cloudflare tunnel will be disconnected. Remote access via tunnel URL will stop working.</p>
          <div className="flex gap-2">
            <Button onClick={handleDisableTunnel} fullWidth disabled={tunnelLoading} variant="danger">
              {tunnelLoading ? "Disabling..." : "Disable"}
            </Button>
            <Button onClick={() => setShowDisableTunnelModal(false)} variant="ghost" fullWidth disabled={tunnelLoading}>Cancel</Button>
          </div>
        </div>
      </Modal>

      {/* Tailscale Modal */}
      <Modal
        isOpen={showTsModal}
        title="Tailscale Funnel"
        onClose={() => { if (!tsInstalling) { setShowTsModal(false); setTsSudoPassword(""); setTsStatus(null); } }}
      >
        <div className="flex flex-col gap-4">
          {/* Checking state */}
          {tsInstalled === null && (
            <p className="text-sm text-text-muted flex items-center gap-2">
              <span aria-hidden="true" className="material-symbols-outlined animate-spin text-sm">progress_activity</span>
              Checking...
            </p>
          )}

          {/* Not installed */}
          {tsInstalled === false && !tsInstalling && (
            <div className="flex flex-col gap-3">
              <p className="text-sm text-text-muted">Tailscale is not installed. Install it to enable Funnel.</p>
              <div className="flex gap-2">
                <Button onClick={handleInstallTailscale} fullWidth>
                  Install Tailscale
                </Button>
                <Button onClick={() => setShowTsModal(false)} variant="ghost" fullWidth>Cancel</Button>
              </div>
            </div>
          )}

          {/* Installing with progress log */}
          {tsInstalling && (
            <div className="flex flex-col gap-2">
              <div className="flex items-center gap-2 text-sm text-text-muted">
                <span aria-hidden="true" className="material-symbols-outlined animate-spin text-sm">progress_activity</span>
                Installing Tailscale...
              </div>
              {tsInstallLog.length > 0 && (
                <div ref={tsLogRef} className="bg-black/5 dark:bg-white/5 rounded p-2 max-h-40 overflow-y-auto font-mono text-xs text-text-muted">
                  {tsInstallLog.map((line, i) => (
                    <div key={i}>{line}</div>
                  ))}
                </div>
              )}
            </div>
          )}

          {/* Installed: show Connect button */}
          {tsInstalled === true && !tsInstalling && (
            <div className="flex flex-col gap-3">
              <div className="flex items-center gap-2 text-sm text-green-800 dark:text-green-400">
                <span aria-hidden="true" className="material-symbols-outlined text-[16px]">check_circle</span>
                Tailscale installed
              </div>
              <div className="flex gap-2">
                <Button
                  onClick={() => {
                    const tab = window.open("", "tailscale_auth", "width=600,height=700");
                    if (tab) tab.document.write(`<p style='font-family:sans-serif;text-align:center;margin-top:40px'>${translate("Connecting to Tailscale...")}</p>`);
                    handleConnectTailscale(tab);
                  }}
                  fullWidth
                >
                  Connect
                </Button>
                <Button onClick={() => setShowTsModal(false)} variant="ghost" fullWidth>Cancel</Button>
              </div>
            </div>
          )}

          {tsStatus && <StatusAlert status={tsStatus} />}
        </div>
      </Modal>

      {/* Disable Tailscale Modal */}
      <Modal
        isOpen={showDisableTsModal}
        title="Disable Tailscale"
        onClose={() => !tsLoading && setShowDisableTsModal(false)}
      >
        <div className="flex flex-col gap-4">
          <p className="text-sm text-text-muted">Tailscale Funnel will be stopped. Remote access via Tailscale URL will stop working.</p>
          <div className="flex gap-2">
            <Button onClick={handleDisableTailscale} fullWidth disabled={tsLoading} variant="danger">
              {tsLoading ? "Disabling..." : "Disable"}
            </Button>
            <Button onClick={() => setShowDisableTsModal(false)} variant="ghost" fullWidth disabled={tsLoading}>Cancel</Button>
          </div>
        </div>
      </Modal>

      <ConfirmModal
        isOpen={!!deleteKeyTarget}
        onClose={() => setDeleteKeyTarget(null)}
        onConfirm={async () => {
          if (!deleteKeyTarget) return;
          await deleteKey(deleteKeyTarget.id);
          setDeleteKeyTarget(null);
        }}
        title="Delete API key"
        message={deleteKeyTarget ? <>Delete API key <code>{deleteKeyTarget.name}</code>? This cannot be undone.</> : null}
        confirmText="Delete"
        variant="danger"
      />

      <ConfirmModal
        isOpen={!!restrictKeyTarget}
        onClose={() => setRestrictKeyTarget(null)}
        onConfirm={async () => {
          if (!restrictKeyTarget) return;
          await handleUpdateKeyAccess(restrictKeyTarget.id, {
            restricted: true,
            allow: restrictKeyTarget.access?.allow || [],
          });
          setRestrictKeyTarget(null);
        }}
        title="Restrict API Key"
        message={
          restrictKeyTarget ? (
            <span className="whitespace-pre-line">
              {translate("Restrict API key \"{0}\"?\n\nIt will only be able to call the combos and models you add. Until you add one, it can call nothing.", restrictKeyTarget.name)}
            </span>
          ) : null
        }
        confirmText="Restrict"
      />

      <ConfirmModal
        isOpen={!!pauseKeyTarget}
        onClose={() => setPauseKeyTarget(null)}
        onConfirm={async () => {
          if (!pauseKeyTarget) return;
          await handleToggleKey(pauseKeyTarget.id, false);
          setPauseKeyTarget(null);
        }}
        title="Pause API key"
        message={pauseKeyTarget ? <>Pause API key <code>{pauseKeyTarget.name}</code>? This key will stop working immediately but can be resumed later.</> : null}
        confirmText="Pause"
        variant="danger"
      />
    </div>
  );
}

/** Reusable endpoint row component */
function EndpointRow({ label, url, copyId, copied, onCopy, badge, actions }: EndpointRowProps): ReactNode {
  return (
    <div className="flex items-center gap-2">
      <span className={`text-xs font-mono px-1.5 py-0.5 rounded shrink-0 min-w-[88px] text-center ${
          (badge === "CF" || badge === "TS") ? "bg-primary/10 text-primary" : "bg-surface-2 text-text-muted"
        }`}>{label}</span>
      <Input value={url} readOnly className="flex-1 font-mono text-sm" />
      <button aria-label="Copy"
        onClick={() => onCopy(url, copyId)}
        className="p-2 hover:bg-black/5 dark:hover:bg-white/5 rounded text-text-muted hover:text-primary transition-colors shrink-0"
      >
        <span aria-hidden="true" className="material-symbols-outlined text-[18px]">{copied === copyId ? "check" : "content_copy"}</span>
      </button>
      {actions}
    </div>
  );
}

/** Reusable status alert */
function StatusAlert({ status, className = "" }: StatusAlertProps): ReactNode {
  // Render URLs in message as clickable links
  const renderMessage = (msg: string): ReactNode => {
    const parts = msg.split(/(https?:\/\/[^\s]+)/g);
    return parts.map((part, i) =>
      /^https?:\/\//.test(part)
        ? <a key={i} href={part} target="_blank" rel="noreferrer" className="underline font-medium">{part}</a>
        : part
    );
  };

  return (
    <div className={`p-2 rounded text-sm ${className} ${status.type === "success" ? "bg-green-500/10 text-green-800 dark:text-green-400" :
        status.type === "warning" ? "bg-yellow-500/10 text-yellow-800 dark:text-yellow-400" :
        status.type === "info" ? "bg-blue-500/10 text-blue-700 dark:text-blue-400" :
          "bg-red-500/10 text-red-700 dark:text-red-400"
      }`}>
      {renderMessage(status.message)}
    </div>
  );
}

/** Inline tooltip, Claude Code CLI style */
function Tooltip({ text }: TooltipProps): ReactNode {
  return (
    <span className="relative group inline-flex items-center">
      <span aria-hidden="true" className="material-symbols-outlined text-[14px] text-text-muted cursor-help">help</span>
      <span className="pointer-events-none absolute left-5 top-1/2 -translate-y-1/2 z-50 w-64 rounded bg-gray-900 dark:bg-gray-800 text-white text-xs px-2.5 py-1.5 opacity-0 group-hover:opacity-100 transition-opacity shadow-lg">
        {text}
      </span>
    </span>
  );
}

/** Security warning banner with optional action link */
function SecurityWarning({ message, action }: SecurityWarningProps): ReactNode {
  return (
    <div className="flex items-center gap-2 px-3 py-2 rounded-lg bg-amber-500/10 border border-amber-500/20 text-amber-800 dark:text-amber-400">
      <span aria-hidden="true" className="material-symbols-outlined text-[16px] shrink-0 mt-0.5">warning</span>
      <p className="text-xs flex-1">{message}</p>
      {action && (
        <a
          href={action.href}
          className="text-xs font-medium underline shrink-0 hover:opacity-80"
          onClick={action.href.startsWith("#") ? (e: MouseEvent<HTMLAnchorElement>) => {
            e.preventDefault();
            document.getElementById(action.href.slice(1))?.scrollIntoView({ behavior: "smooth" });
          } : undefined}
        >
          {action.label}
        </a>
      )}
    </div>
  );
}
