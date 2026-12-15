"use client";

import { useState, useEffect, useCallback, useMemo, useRef } from "react";
import { translate } from "@/i18n/runtime";
import ProviderIcon from "@/shared/components/ProviderIcon";
import QuotaTable from "./QuotaTable";
import Toggle from "@/shared/components/Toggle";
import {
  parseQuotaData,
  calculatePercentage,
  QUOTA_SORT_OPTIONS,
  ACCOUNT_FILTER_OPTIONS,
  ACCOUNT_PAGE_SIZE_OPTIONS,
  ACCOUNT_PAGE_SIZE_MAX,
  CONNECTIONS_PAGE_SIZE,
  CLAUDE_REFRESH_INTERVAL_MS,
  setQuotaCache,
  buildLoadingState,
  filterQuotaStateByConnections,
  filterQuotasByVisibility,
  getConnectionsEmptyMessage,
  getConnectionsPaginationSummary,
  getHiddenQuotaRows,
  getPageSizeLabel,
  getPaginationPageValue,
  getProviderOptions,
  getQuotaVisibilityKey,
  getSafePagination,
  getSafeTotals,
  getConnectionLabel as getSharedConnectionLabel,
  shouldResetPage,
  sortVisibleConnections as sortVisibleConnectionsSh,
  kiroMethodLabel,
  kiroRegion,
} from "./utils";
import type { ConnectionsPagination, ConnectionsTotals } from "./utils";
import { useCopyToClipboard } from "@/shared/hooks/useCopyToClipboard";
import { useSettingsStore } from "@/store/settingsStore";
import Card from "@/shared/components/Card";
import { EditConnectionModal } from "@/shared/components";
import { updateSettings as patchSettings } from "@/shared/utils/backendApi";
import { ConfirmModal } from "@/shared/components/Modal";
import Tooltip from "@/shared/components/Tooltip";
import { useNotificationStore } from "@/store/notificationStore";
import { USAGE_SUPPORTED_PROVIDERS, USAGE_APIKEY_PROVIDERS } from "@/shared/constants/providers";
import { AUTO_PING_SETTINGS_KEYS } from "@/shared/constants/config";
import AutoPingScheduleModal from "@/components/usage/AutoPingScheduleModal";
import { getScheduleSlotLabels, type PingSchedule } from "@/shared/services/quotaPingSchedule";
import { providerFilterFromSearch, urlWithProviderParam } from "@/shared/utils/providerFilterUrl";

interface Connection {
  id: string;
  provider: string;
  name?: string;
  email?: string;
  displayName?: string;
  authType?: string;
  isActive?: boolean;
  testStatus?: string;
  providerSpecificData?: {
    authMethod?: string;
    region?: string;
    profileArn?: string;
    [key: string]: any;
  };
}

interface QuotaDataEntry {
  quotas: any[];
  plan?: string;
  message?: string;
  raw?: any;
}

const REFRESH_INTERVAL_MS = 60000; // 60 seconds
const DEPLETED_QUOTA_THRESHOLD = 5; // percent
const AUTO_REFRESH_STORAGE_KEY = "quotaAutoRefresh";

// Connection is eligible for the quota page when it uses OAuth or is an apikey provider whitelisted for quota
const isUsageEligible = (conn: Connection) =>
  USAGE_SUPPORTED_PROVIDERS.includes(conn.provider) &&
  (conn.authType === "oauth" || USAGE_APIKEY_PROVIDERS.includes(conn.provider));

function getConnectionLabel(connection: Connection): string {
  // Shared helper returns null when empty; call sites expect "".
  return getSharedConnectionLabel(connection) || "";
}

function getConnectionSecondaryLabel(connection: Connection): string | null {
  if (
    connection.name?.trim() &&
    connection.email?.trim() &&
    connection.name.trim() !== connection.email.trim()
  ) {
    return connection.email.trim();
  }
  if (
    connection.name?.trim() &&
    connection.displayName?.trim() &&
    connection.name.trim() !== connection.displayName.trim()
  ) {
    return connection.displayName.trim();
  }
  return null;
}

function getResetCreditCount(quota?: QuotaDataEntry | null): number {
  // Both Codex reset credits and Claude "limit reset" grants surface as
  // `raw.resetCredits.availableCount`.
  const value = quota?.raw?.resetCredits?.availableCount;
  const count = typeof value === "number" ? value : Number(value);
  return Number.isFinite(count) ? Math.max(0, count) : 0;
}

const CLAUDE_RESET_LIMIT_NAMES: Record<string, string> = {
  five_hour: "session",
  seven_day: "weekly",
  seven_day_overage_included: "weekly",
  seven_day_opus: "Opus weekly",
  seven_day_sonnet: "Sonnet weekly",
};

function formatClaudeResetClears(clears?: string[] | null): string {
  const names = [...new Set((clears || []).map((c) => CLAUDE_RESET_LIMIT_NAMES[c]).filter(Boolean))];
  // Round 55: composed label, so translate the placeholder
  // sentence and each limit name (session/weekly/Opus weekly/
  // Sonnet weekly are core keys) instead of relying on the
  // runtime text-node exact match, which the composed string
  // can never hit.
  return names.length
    ? translate("{0} limits", names.map((name) => translate(name)).join(" + "))
    : translate("limits");
}

function claudeGrantStatus(grant: any): string {
  // Round 55: badge label; *Status helpers are not a guard
  // signal (enum-returning namesakes exist), so wrap in
  // translate() and let the translate tier pin these keys.
  if (grant.resetsLeft <= 0) return translate("used");
  if (grant.paused) return translate("paused");
  if (grant.endsAt && new Date(grant.endsAt).getTime() <= Date.now()) return translate("expired");
  if (grant.usableNow) return translate("usable now");
  if (grant.startsAt && new Date(grant.startsAt).getTime() > Date.now()) return translate("not started");
  return grant.useRequiresLimit ? translate("at limit only") : translate("unavailable");
}

interface AutoPingProviderConfig {
  enabled?: boolean;
  connections?: Record<string, boolean>;
  schedules?: Record<string, PingSchedule>;
}

function formatCreditDate(value?: string | null): string {
  if (!value) return "N/A";
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return "N/A";
  return date.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    year: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
}

function formatTimeRemaining(value?: string | null): string {
  if (!value) return "N/A";
  const diffMs = new Date(value).getTime() - Date.now();
  if (!Number.isFinite(diffMs)) return "N/A";
  if (diffMs <= 0) return "Expired";
  const totalHours = Math.ceil(diffMs / (60 * 60 * 1000));
  const days = Math.floor(totalHours / 24);
  const hours = totalHours % 24;
  return days > 0 ? `${days}d ${hours}h` : `${hours}h`;
}

interface CodexResetCredit {
  status?: string;
  grantedAt?: string | null;
  expiresAt?: string | null;
}

interface ProxyPool {
  id: string;
  name: string;
}

export default function ProviderLimits() {
  const [connections, setConnections] = useState<Connection[]>([]);
  const [quotaData, setQuotaData] = useState<Record<string, QuotaDataEntry>>({});
  const [loading, setLoading] = useState<Record<string, boolean>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [autoRefresh, setAutoRefresh] = useState<boolean>(() => {
    if (typeof window === "undefined") return true;
    const stored = window.localStorage.getItem(AUTO_REFRESH_STORAGE_KEY);
    return stored === null ? true : stored === "true";
  });
  const [lastUpdated, setLastUpdated] = useState<Date | null>(null);
  const [refreshingAll, setRefreshingAll] = useState<boolean>(false);
  const [countdown, setCountdown] = useState<number>(60);
  const [connectionsLoading, setConnectionsLoading] = useState<boolean>(true);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [deleteConfirmId, setDeleteConfirmId] = useState<string | null>(null);
  const notify = useNotificationStore();
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [resettingLimitId, setResettingLimitId] = useState<string | null>(null);
  const [resetConfirmState, setResetConfirmState] = useState<{
    connection: Connection;
    resetCreditCount: number;
  } | null>(null);
  const [resetCreditsState, setResetCreditsState] = useState<{
    connection: Connection;
    loading: boolean;
    error: string | null;
    // `kind: "claude"` carries grant rows; codex carries `credits`.
    data: any;
  } | null>(null);
  const [showEditModal, setShowEditModal] = useState<boolean>(false);
  const [selectedConnection, setSelectedConnection] = useState<Connection | null>(null);
  const [proxyPools, setProxyPools] = useState<ProxyPool[]>([]);
  // Initialize providerFilter from the URL ?provider= param so the page can
  // be bookmarked / deep-linked to a specific provider (9router #4217,
  // commit 65826d9). Astro has no useSearchParams, so window.location is read
  // directly (component is client:only).
  const [providerFilter, _setProviderFilter] = useState<string>(() =>
    providerFilterFromSearch(
      typeof window !== "undefined" ? window.location.search : "",
    ),
  );
  // Wrapper: keeps the URL in sync with the selected provider so the view
  // stays bookmarkable. Replaces the URL without adding to history — same
  // contract as upstream's router.replace wrapper.
  const setProviderFilter = useCallback((value: string) => {
    _setProviderFilter(value);
    if (typeof window === "undefined") return;
    try {
      window.history.replaceState(
        null,
        "",
        urlWithProviderParam(window.location.pathname, window.location.search, value),
      );
    } catch {
      /* non-fatal: URL sync is best-effort */
    }
  }, []);
  // Provider list for the dropdown comes from the server: it spans every eligible
  // connection, not just the rows on the current page.
  const [providerOptions, setProviderOptions] = useState<string[]>([]);
  const [accountFilter, setAccountFilter] = useState<string>("all");
  const [page, setPage] = useState<number>(1);
  const [pageSize, setPageSize] = useState<number>(CONNECTIONS_PAGE_SIZE);
  const [customPageSizeInput, setCustomPageSizeInput] = useState(
    String(CONNECTIONS_PAGE_SIZE),
  );
  const [pagination, setPagination] = useState<ConnectionsPagination>({
    page: 1,
    pageSize: CONNECTIONS_PAGE_SIZE,
    total: 0,
    totalPages: 1,
  });
  const [totals, setTotals] = useState<ConnectionsTotals>({
    eligibleConnections: 0,
    providerFilteredConnections: 0,
  });
  const [expiringFirst, setExpiringFirst] = useState<boolean>(false);
  const [providerMenuOpen, setProviderMenuOpen] = useState<boolean>(false);
  const [bulkToggling, setBulkToggling] = useState<boolean>(false);
  const [autoPingConfigs, setAutoPingConfigs] = useState<Record<string, AutoPingProviderConfig>>({ claude: {}, codex: {} });
  const [scheduleConnection, setScheduleConnection] = useState<Connection | null>(null);
  const [quotaVisibility, setQuotaVisibility] = useState<Record<string, { hidden?: string[] }>>({});
  const [quotaSortMode, setQuotaSortMode] = useState<string>("default");
  const tickCountRef = useRef(0);
  const { copied, copy } = useCopyToClipboard();

  const intervalRef = useRef<NodeJS.Timeout | null>(null);
  const countdownRef = useRef<NodeJS.Timeout | null>(null);

  // Fetch one page of provider connections. The server applies the usage-eligible
  // filter, the provider filter, the account-status filter and the page window,
  // so `connections` is already the final set to render.
  const fetchConnections = useCallback(
    async (targetPage: number = page) => {
      try {
        const params = new URLSearchParams({
          page: String(targetPage),
          pageSize: String(pageSize),
          accountStatus: accountFilter,
          sort: "priority",
        });
        if (providerFilter !== "all") {
          params.set("provider", providerFilter);
        }

        const response = await fetch(`/api/providers?${params.toString()}`);
        if (!response.ok) throw new Error("Failed to fetch connections");

        const data = await response.json();
        const connectionList = data.connections || [];
        setConnections(connectionList);
        setProviderOptions(getProviderOptions(data.providerOptions));
        setPagination(getSafePagination(data.pagination, pageSize));
        setTotals(getSafeTotals(data.totals, connectionList.length));
        // The server clamps a page past the end back to the last real page, so a
        // delete or a filter change can move the user without a click.
        setPage(getPaginationPageValue(data.pagination, targetPage));
        return connectionList;
      } catch (error) {
        console.error("Error fetching connections:", error);
        setConnections([]);
        setProviderOptions([]);
        setPagination({ page: 1, pageSize, total: 0, totalPages: 1 });
        setTotals({ eligibleConnections: 0, providerFilteredConnections: 0 });
        return [];
      }
    },
    [accountFilter, page, pageSize, providerFilter],
  );

  // Fetch quota for a specific connection
  const fetchQuota = useCallback(async (connectionId: string, provider: string, { force = false }: { force?: boolean } = {}) => {
    setLoading((prev) => ({ ...prev, [connectionId]: true }));
    setErrors((prev) => ({ ...prev, [connectionId]: "" }));

    try {
      console.log(
        `[ProviderLimits] Fetching quota for ${provider} (${connectionId})`,
      );
      const url = `/api/usage/${connectionId}${force ? "?force=1" : ""}`;
      const response = await fetch(url);

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({}));
        const errorMsg = errorData.error || response.statusText;

        // Handle different error types gracefully
        if (response.status === 404) {
          // Connection not found - skip silently
          console.warn(
            `[ProviderLimits] Connection not found for ${provider}, skipping`,
          );
          return;
        }

        if (response.status === 401) {
          // Auth error - show message instead of throwing
          console.warn(
            `[ProviderLimits] Auth error for ${provider}:`,
            errorMsg,
          );
          const quotaEntry = {
            quotas: [],
            message: errorMsg,
          };
          setQuotaData((prev) => ({
            ...prev,
            [connectionId]: quotaEntry,
          }));
          setQuotaCache(connectionId, quotaEntry);
          return;
        }

        throw new Error(`${translate("HTTP")} ${response.status}: ${errorMsg}`);
      }

      const data = await response.json();
      console.log(`[ProviderLimits] Got quota for ${provider}:`, data);

      // Parse quota data using provider-specific parser
      const parsedQuotas = parseQuotaData(provider, data);

      const quotaEntry = {
        quotas: parsedQuotas,
        plan: data.plan || null,
        message: data.message || null,
        raw: data,
      };

      setQuotaData((prev) => ({
        ...prev,
        [connectionId]: quotaEntry,
      }));
      setQuotaCache(connectionId, quotaEntry);
    } catch (error) {
      console.error(
        `[ProviderLimits] Error fetching quota for ${provider} (${connectionId}):`,
        error,
      );
      setErrors((prev) => ({
        ...prev,
        [connectionId]: (error as Error).message || "Failed to fetch quota",
      }));
    } finally {
      setLoading((prev) => ({ ...prev, [connectionId]: false }));
    }
  }, []);

  // Refresh quota for a specific provider
  const refreshProvider = useCallback(
    async (connectionId: string, provider: string) => {
      await fetchQuota(connectionId, provider, { force: true });
      setLastUpdated(new Date());
    },
    [fetchQuota],
  );

  const updateQuotaVisibility = useCallback(async (
    nextVisibility: Record<string, { hidden?: string[] }>,
    previousVisibility: Record<string, { hidden?: string[] }>,
  ) => {
    setQuotaVisibility(nextVisibility);
    try {
      await useSettingsStore.getState().patchSettings({ quotaVisibility: nextVisibility });
    } catch (error) {
      console.error("Error updating quota visibility:", error);
      setQuotaVisibility(previousVisibility);
    }
  }, []);

  const handleHideQuota = useCallback((provider: string, quota: any) => {
    const key = getQuotaVisibilityKey(quota);
    if (!provider || !key) return;

    const previous = quotaVisibility;
    const providerVisibility = previous[provider] || {};
    const hidden = new Set(providerVisibility.hidden || []);
    hidden.add(key);
    if (provider === "antigravity") {
      if (key === "gemini") {
        for (const k of hidden) {
          if (k.startsWith("gemini-") && !k.includes("image")) hidden.delete(k);
        }
      } else if (key === "claude") {
        for (const k of hidden) {
          if (k.startsWith("claude-")) hidden.delete(k);
        }
      }
    }
    const next = {
      ...previous,
      [provider]: {
        ...providerVisibility,
        hidden: [...hidden],
      },
    };
    updateQuotaVisibility(next, previous);
  }, [quotaVisibility, updateQuotaVisibility]);

  const handleShowQuota = useCallback((provider: string, quota: any) => {
    const key = getQuotaVisibilityKey(quota);
    if (!provider || !key) return;

    const previous = quotaVisibility;
    const providerVisibility = previous[provider] || {};
    const hidden = new Set(providerVisibility.hidden || []);
    hidden.delete(key);
    if (provider === "antigravity") {
      if (key === "gemini") {
        for (const k of hidden) {
          if (k.startsWith("gemini-") && !k.includes("image")) hidden.delete(k);
        }
      } else if (key === "claude") {
        for (const k of hidden) {
          if (k.startsWith("claude-")) hidden.delete(k);
        }
      }
    }
    const next = {
      ...previous,
      [provider]: {
        ...providerVisibility,
        hidden: [...hidden],
      },
    };
    updateQuotaVisibility(next, previous);
  }, [quotaVisibility, updateQuotaVisibility]);

  // Redeems a limit reset for Codex (reset credit) or Claude (free grant).
  const handleResetLimit = useCallback(
    async (connectionId: string, provider: string) => {
      if ((provider !== "codex" && provider !== "claude") || resettingLimitId) return;

      setResettingLimitId(connectionId);
      setErrors((prev) => {
        const next = { ...prev };
        delete next[connectionId];
        return next;
      });

      try {
        const response = provider === "claude"
          ? await fetch(`/api/usage/${connectionId}/claude-reset`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ grantId: quotaData[connectionId]?.raw?.resetCredits?.nextGrantId }),
          })
          : await fetch(
            `/api/usage/${connectionId}/codex-reset-credits`,
            { method: "POST" },
          );
        const result = await response.json().catch(() => ({}));

        if (!response.ok) {
          throw new Error(
            result.message ||
              result.error ||
              result.code ||
              (provider === "claude" ? "Failed to reset Claude limits" : "Failed to reset Codex limit"),
          );
        }

        notify.success(
          provider === "claude"
            ? "Claude limit reset used"
            : result.localOnly
              ? "Local Codex rate-limit state cleared"
              : "Codex rate-limit reset credit used",
        );
        await fetchQuota(connectionId, provider, { force: true });
        setLastUpdated(new Date());
      } catch (error) {
        const message =
          (error as Error).message ||
          (provider === "claude" ? "Failed to reset Claude limits" : "Failed to reset Codex limit");
        setErrors((prev) => ({ ...prev, [connectionId]: message }));
        notify.error(message);
      } finally {
        setResettingLimitId(null);
      }
    },
    [fetchQuota, notify, quotaData, resettingLimitId],
  );

  // Claude grants already arrive with the usage read; no extra fetch.
  const handleViewClaudeResets = useCallback(
    (connection: Connection, resetCredits: any) => {
      setResetCreditsState({
        connection,
        loading: false,
        error: null,
        data: { kind: "claude", ...resetCredits },
      });
    },
    [],
  );

  const handleViewCodexResetCredits = useCallback(
    async (connection: Connection) => {
      setResetCreditsState({
        connection,
        loading: true,
        error: null,
        data: null,
      });
      try {
        const response = await fetch(
          `/api/usage/${connection.id}/codex-reset-credits`,
          { cache: "no-store" },
        );
        const result = await response.json().catch(() => ({}));
        if (!response.ok) {
          throw new Error(
            result.error ||
              result.message ||
              "Failed to load Codex reset credits",
          );
        }
        const credits: CodexResetCredit[] = Array.isArray(result.credits)
          ? [...result.credits]
          : [];
        credits.sort((a, b) => {
          const aTime = a.expiresAt
            ? new Date(a.expiresAt).getTime()
            : Number.POSITIVE_INFINITY;
          const bTime = b.expiresAt
            ? new Date(b.expiresAt).getTime()
            : Number.POSITIVE_INFINITY;
          return aTime - bTime;
        });
        setResetCreditsState({
          connection,
          loading: false,
          error: null,
          data: {
            kind: "codex",
            availableCount: result.availableCount ?? 0,
            credits,
          },
        });
      } catch (error) {
        setResetCreditsState({
          connection,
          loading: false,
          error:
            (error as Error).message || "Failed to load Codex reset credits",
          data: null,
        });
      }
    },
    [],
  );

  const handleDeleteConnection = useCallback((id: string) => {
    setDeleteConfirmId(id);
  }, []);

  const confirmDeleteConnection = useCallback(async () => {
    const id = deleteConfirmId;
    if (!id) return;
    setDeletingId(id);
    try {
      const res = await fetch(`/api/providers/${id}`, { method: "DELETE" });
      if (res.ok) {
        setQuotaData((prev) => {
          const next = { ...prev };
          delete next[id];
          return next;
        });
        setLoading((prev) => {
          const next = { ...prev };
          delete next[id];
          return next;
        });
        setErrors((prev) => {
          const next = { ...prev };
          delete next[id];
          return next;
        });
        // Re-fetch connection list so filter/counts stay in sync without manual refresh.
        await fetchConnections();
        notify.success("Connection deleted");
      } else {
        notify.error("Failed to delete connection");
      }
    } catch (error) {
      console.error("Error deleting connection:", error);
      notify.error("Failed to delete connection");
    } finally {
      setDeletingId(null);
      setDeleteConfirmId(null);
    }
  }, [deleteConfirmId, notify, fetchConnections]);

  const handleToggleConnectionActive = useCallback(async (id: string, isActive: boolean) => {
    setTogglingId(id);
    try {
      const res = await fetch(`/api/providers/${id}`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ isActive }),
      });
      if (res.ok) {
        // Refresh connections list; re-fetch this connection's quota when still active.
        const conns = await fetchConnections();
        const conn = conns.find((c: Connection) => c.id === id);
        if (conn && isActive && isUsageEligible(conn)) {
          await fetchQuota(id, conn.provider);
          setLastUpdated(new Date());
        }
      }
    } catch (error) {
      console.error("Error updating connection status:", error);
    } finally {
      setTogglingId(null);
    }
  }, [fetchConnections, fetchQuota]);

  const handleUpdateConnection = useCallback(
    async (formData: Record<string, any>) => {
      if (!selectedConnection?.id) return;
      const connectionId = selectedConnection.id;
      const provider = selectedConnection.provider;
      try {
        const res = await fetch(`/api/providers/${connectionId}`, {
          method: "PUT",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(formData),
        });
        if (res.ok) {
          await fetchConnections();
          setShowEditModal(false);
          setSelectedConnection(null);
          if (USAGE_SUPPORTED_PROVIDERS.includes(provider)) {
            await fetchQuota(connectionId, provider);
          }
        }
      } catch (error) {
        console.error("Error saving connection:", error);
      }
    },
    [selectedConnection, fetchConnections, fetchQuota],
  );

  useEffect(() => {
    let cancelled = false;
    fetch("/api/proxy-pools?isActive=true", { cache: "no-store" })
      .then((res) => res.json())
      .then((data) => {
        if (!cancelled && data?.proxyPools) {
          setProxyPools(data.proxyPools);
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, []);

  // Refresh all providers
  const refreshAll = useCallback(async (force = false) => {
    if (refreshingAll) return;

    setRefreshingAll(true);
    setCountdown(60);

    // Throttle Claude: poll its quota every Nth auto-tick (manual force bypasses)
    const tick = (tickCountRef.current += 1);
    const claudeEvery = Math.round(CLAUDE_REFRESH_INTERVAL_MS / REFRESH_INTERVAL_MS);
    const shouldFetch = (conn: Connection) =>
      force || conn.provider !== "claude" || tick % claudeEvery === 0;

    try {
      const visibleConnections = await fetchConnections(page);

      setLoading(buildLoadingState(visibleConnections));
      setErrors((prev) =>
        filterQuotaStateByConnections(prev, visibleConnections),
      );
      setQuotaData((prev) =>
        filterQuotaStateByConnections(prev, visibleConnections),
      );

      await Promise.all(
        visibleConnections
          .filter(shouldFetch)
          .map((conn) => fetchQuota(conn.id, conn.provider, { force })),
      );

      setLastUpdated(new Date());
    } catch (error) {
      console.error("Error refreshing all providers:", error);
    } finally {
      setRefreshingAll(false);
    }
  }, [refreshingAll, fetchConnections, fetchQuota, page]);

  // Initial load: fetch connections first so cards render immediately, then fetch
  // quotas. Re-runs whenever a filter or the page changes, because
  // `fetchConnections` is rebuilt for those.
  useEffect(() => {
    const initializeData = async () => {
      setConnectionsLoading(true);
      const visibleConnections = await fetchConnections(page);
      setConnectionsLoading(false);

      // Always fetch fresh quota on mount, no cache display
      setLoading(buildLoadingState(visibleConnections));
      setErrors((prev) =>
        filterQuotaStateByConnections(prev, visibleConnections),
      );
      setQuotaData((prev) =>
        filterQuotaStateByConnections(prev, visibleConnections),
      );

      await Promise.all(
        visibleConnections.map((conn) => fetchQuota(conn.id, conn.provider)),
      );
      setLastUpdated(new Date());
    };

    initializeData();
  }, [fetchConnections, fetchQuota, page]);

  // Persist auto-refresh preference
  useEffect(() => {
    if (typeof window === "undefined") return;
    window.localStorage.setItem(AUTO_REFRESH_STORAGE_KEY, String(autoRefresh));
  }, [autoRefresh]);

  // Load auto-ping per-connection configs (reactive map + anchored schedules)
  // + quota visibility
  useEffect(() => {
    useSettingsStore.getState().fetchSettings()
      .then((s) => {
        setAutoPingConfigs({
          claude: (s as any)?.claudeAutoPing || {},
          codex: (s as any)?.codexAutoPing || {},
        });
        setQuotaVisibility((s as any)?.quotaVisibility || {});
      })
      .catch(() => {});
  }, []);

  // Auto-refresh interval
  useEffect(() => {
    if (!autoRefresh) {
      if (intervalRef.current) {
        clearInterval(intervalRef.current);
        intervalRef.current = null;
      }
      if (countdownRef.current) {
        clearInterval(countdownRef.current);
        countdownRef.current = null;
      }
      return;
    }

    // Main refresh interval
    intervalRef.current = setInterval(() => {
      refreshAll();
    }, REFRESH_INTERVAL_MS);

    // Countdown interval
    countdownRef.current = setInterval(() => {
      setCountdown((prev) => {
        if (prev <= 1) return 60;
        return prev - 1;
      });
    }, 1000);

    return () => {
      if (intervalRef.current) clearInterval(intervalRef.current);
      if (countdownRef.current) clearInterval(countdownRef.current);
    };
  }, [autoRefresh, refreshAll]);

  // Pause auto-refresh when tab is hidden (Page Visibility API)
  useEffect(() => {
    const handleVisibilityChange = () => {
      if (document.hidden) {
        if (intervalRef.current) {
          clearInterval(intervalRef.current);
          intervalRef.current = null;
        }
        if (countdownRef.current) {
          clearInterval(countdownRef.current);
          countdownRef.current = null;
        }
      } else if (autoRefresh) {
        // Resume auto-refresh when tab becomes visible
        intervalRef.current = setInterval(refreshAll, REFRESH_INTERVAL_MS);
        countdownRef.current = setInterval(() => {
          setCountdown((prev) => (prev <= 1 ? 60 : prev - 1));
        }, 1000);
      }
    };

    document.addEventListener("visibilitychange", handleVisibilityChange);
    return () => {
      document.removeEventListener("visibilitychange", handleVisibilityChange);
    };
  }, [autoRefresh, refreshAll]);

  // The server already scoped `connections` to usage-eligible connections that
  // match the provider + account-status filters, so no client-side filtering here.
  // Sort: codex remaining-% modes via shared helper, else USAGE_SUPPORTED_PROVIDERS
  // order with optional expiring-first (9router parity).
  const sortedConnections = useMemo(() => {
    const base = sortVisibleConnectionsSh(
      connections,
      quotaData,
      expiringFirst,
      providerFilter,
      quotaSortMode,
    );
    // Shared helper groups by provider; web keeps its SUPPORTED-providers
    // ordering on top for non-codex-sort modes.
    if (quotaSortMode !== "default" && providerFilter === "codex") return base;
    if (expiringFirst) return base;
    return [...connections].sort((a, b) => {
      const orderA = USAGE_SUPPORTED_PROVIDERS.indexOf(a.provider);
      const orderB = USAGE_SUPPORTED_PROVIDERS.indexOf(b.provider);
      if (orderA !== orderB) return orderA - orderB;
      return a.provider.localeCompare(b.provider);
    });
  }, [connections, quotaData, expiringFirst, providerFilter, quotaSortMode]);

  // Connection is depleted when any quota entry hit the threshold
  const isConnectionDepleted = (conn: Connection): boolean => {
    const quotas = quotaData[conn.id]?.quotas;
    if (!quotas?.length) return false;
    return quotas.some((q: any) => {
      if (!q.total || q.total <= 0) return false;
      return calculatePercentage(q.used, q.total) <= DEPLETED_QUOTA_THRESHOLD;
    });
  };

  const bulkSetActive = useCallback(
    async (targetIds: string[], isActive: boolean) => {
      if (!targetIds.length || bulkToggling) return;
      setBulkToggling(true);
      try {
        await Promise.all(
          targetIds.map((id) =>
            fetch(`/api/providers/${id}`, {
              method: "PUT",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({ isActive }),
            }),
          ),
        );
        setConnections((prev) =>
          prev.map((c) => (targetIds.includes(c.id) ? { ...c, isActive } : c)),
        );
      } catch (error) {
        console.error("Error bulk toggling connections:", error);
      } finally {
        setBulkToggling(false);
      }
    },
    [bulkToggling],
  );

  // Unified 3-way auto-ping save (Off / On reset / Schedule) — writes the whole
  // provider config `{connections, schedules}` like 9router's handleSaveAutoPing.
  const handleSaveAutoPing = useCallback(
    async (
      connectionId: string,
      provider: string,
      { reactive, schedule }: { reactive: boolean; schedule: PingSchedule },
    ) => {
      const settingsKey = AUTO_PING_SETTINGS_KEYS[provider as keyof typeof AUTO_PING_SETTINGS_KEYS];
      if (!settingsKey) return;

      const previous = autoPingConfigs;
      const prevCfg = autoPingConfigs[provider] || {};
      const nextProviderCfg: AutoPingProviderConfig = {
        ...prevCfg,
        connections: { ...(prevCfg.connections || {}), [connectionId]: reactive },
        schedules: { ...(prevCfg.schedules || {}), [connectionId]: schedule },
      };
      const nextConfigs = { ...autoPingConfigs, [provider]: nextProviderCfg };
      setAutoPingConfigs(nextConfigs);

      try {
        await patchSettings({ [settingsKey]: nextProviderCfg });
      } catch (error) {
        console.error("Error saving auto-ping config:", error);
        setAutoPingConfigs(previous);
        notify.error(
          error instanceof Error
            ? `${translate("Failed to save auto-ping setting")}: ${error.message}`
            : "Failed to save auto-ping setting.",
        );
      }
    },
    [autoPingConfigs, notify],
  );

  const handleDisableDepleted = () => {
    const ids = sortedConnections
      .filter((c) => (c.isActive ?? true) && isConnectionDepleted(c))
      .map((c) => c.id);
    bulkSetActive(ids, false);
  };

  const handleEnableAvailable = () => {
    const ids = sortedConnections
      .filter((c) => !(c.isActive ?? true) && !isConnectionDepleted(c))
      .map((c) => c.id);
    bulkSetActive(ids, true);
  };

  const selectedProviderLabel = providerFilter === "all" ? "All providers" : providerFilter;
  const hasEligibleConnections = totals.eligibleConnections > 0;
  const hasVisibleConnections = sortedConnections.length > 0;
  const emptyState = getConnectionsEmptyMessage(totals, providerFilter, accountFilter);
  const connectionsPageSummary = getConnectionsPaginationSummary(pagination);
  const isCustomPageSize = !(ACCOUNT_PAGE_SIZE_OPTIONS as readonly number[]).includes(pageSize);
  const pageSizeLabel = getPageSizeLabel(pageSize, isCustomPageSize);


  // Empty state — distinguishes "no providers at all" from "the current filters
  // match nothing" from "this page is empty".
  if (!connectionsLoading && !hasEligibleConnections) {
    return (
      <Card padding="lg">
        <div className="text-center py-12">
          <span aria-hidden="true" className="material-symbols-outlined text-[64px] text-text-muted opacity-20">
            cloud_off
          </span>
          <h3 className="mt-4 text-lg font-semibold text-text-primary">
            No Providers Connected
          </h3>
          <p className="mt-2 text-sm text-text-muted max-w-md mx-auto">
            Connect to providers with OAuth to track your API quota limits and
            usage.
          </p>
        </div>
      </Card>
    );
  }

  if (!connectionsLoading && !hasVisibleConnections) {
    return (
      <Card padding="lg">
        <div className="text-center py-12">
          <span aria-hidden="true" className="material-symbols-outlined text-[64px] text-text-muted opacity-20">
            {emptyState.icon}
          </span>
          <h3 className="mt-4 text-lg font-semibold text-text-primary">
            {emptyState.title}
          </h3>
          <p className="mt-2 text-sm text-text-muted max-w-md mx-auto">
            {emptyState.description}
          </p>
        </div>
      </Card>
    );
  }

  return (
    <div className="space-y-6">
      {/* Header Controls */}
      <div className="flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
        <div className="flex flex-col gap-1 sm:flex-row sm:items-center sm:gap-3">
          <h2 className="text-xl font-semibold text-text-primary">
            Provider Limits
          </h2>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          <div className="relative">
            <button
              type="button"
              onClick={() => setProviderMenuOpen((prev) => !prev)}
              className="flex h-8 items-center justify-between gap-1 rounded-lg border border-black/10 bg-black/[0.02] px-2 text-xs text-text-primary transition-colors hover:bg-black/5 dark:border-white/10 dark:bg-white/[0.03] dark:hover:bg-white/10"
              aria-haspopup="menu"
              aria-expanded={providerMenuOpen}
              title="Filter quota providers"
            >
              <span className="flex min-w-0 items-center gap-1.5">
                {providerFilter === "all" ? (
                  <span aria-hidden="true" className="material-symbols-outlined text-[14px] text-text-muted">apps</span>
                ) : (
                  <ProviderIcon
                    src={`/providers/${providerFilter}.png`}
                    alt={providerFilter}
                    size={18}
                    className="size-[18px] rounded object-contain"
                    fallbackText={providerFilter.slice(0, 2).toUpperCase()}
                    providerId={providerFilter}
                  />
                )}
                <span className="truncate capitalize hidden lg:inline">{selectedProviderLabel}</span>
              </span>
              <span aria-hidden="true" className="material-symbols-outlined text-[14px] text-text-muted">expand_more</span>
            </button>

            {providerMenuOpen && (
              <>
                <button
                  type="button"
                  className="fixed inset-0 z-30 bg-transparent"
                  aria-label="Close provider filter"
                  onClick={() => setProviderMenuOpen(false)}
                />
                <div className="absolute left-0 z-40 mt-2 w-64 overflow-hidden rounded-2xl border border-black/10 bg-surface/95 p-1.5 shadow-xl shadow-black/10 backdrop-blur dark:border-white/10 dark:bg-surface/95 sm:w-72">
                  <button
                    type="button"
                    onClick={() => { if (shouldResetPage(providerFilter, "all")) setPage(1); setProviderFilter("all"); setProviderMenuOpen(false); }}
                    className={`flex w-full items-center gap-3 rounded-xl px-3 py-2.5 text-left text-sm transition-colors ${providerFilter === "all" ? "bg-primary/10 text-primary" : "text-text-primary hover:bg-black/5 dark:hover:bg-white/10"}`}
                  >
                    <span aria-hidden="true" className="material-symbols-outlined text-[22px]">apps</span>
                    <span className="font-medium">All providers</span>
                    {providerFilter === "all" && <span aria-hidden="true" className="material-symbols-outlined ml-auto text-[20px]">check</span>}
                  </button>
                  <div className="my-1 h-px bg-black/10 dark:bg-white/10" />
                  <div className="max-h-72 overflow-y-auto pr-1">
                    {providerOptions.map((provider) => (
                      <button
                        key={provider}
                        type="button"
                        onClick={() => { if (shouldResetPage(providerFilter, provider)) setPage(1); setProviderFilter(provider); setProviderMenuOpen(false); }}
                        className={`flex w-full items-center gap-3 rounded-xl px-3 py-2.5 text-left text-sm transition-colors ${providerFilter === provider ? "bg-primary/10 text-primary" : "text-text-primary hover:bg-black/5 dark:hover:bg-white/10"}`}
                      >
                        <ProviderIcon
                          src={`/providers/${provider}.png`}
                          alt={provider}
                          size={24}
                          className="size-6 rounded-md object-contain"
                          fallbackText={provider.slice(0, 2).toUpperCase()}
                          providerId={provider}
                        />
                        <span className="font-medium capitalize">{provider}</span>
                        {providerFilter === provider && <span aria-hidden="true" className="material-symbols-outlined ml-auto text-[20px]">check</span>}
                      </button>
                    ))}
                  </div>
                </div>
              </>
            )}
          </div>
          <select
            value={accountFilter}
            onChange={(event) => {
              const nextValue = event.target.value;
              if (shouldResetPage(accountFilter, nextValue)) {
                setPage(1);
              }
              setAccountFilter(nextValue);
            }}
            className="h-8 rounded-lg border border-black/10 bg-black/[0.02] px-2 text-xs text-text-primary outline-none transition-colors hover:bg-black/5 dark:border-white/10 dark:bg-white/[0.03] dark:hover:bg-white/10"
            aria-label="Filter accounts by status"
          >
            {ACCOUNT_FILTER_OPTIONS.map((option) => (
              <option key={option.value} value={option.value}>
                {option.label}
              </option>
            ))}
          </select>
          {providerFilter === "codex" && (
            <select
              value={quotaSortMode}
              onChange={(event) => setQuotaSortMode(event.target.value)}
              className="h-8 rounded-lg border border-black/10 bg-black/[0.02] px-2 text-xs text-text-primary outline-none transition-colors hover:bg-black/5 dark:border-white/10 dark:bg-white/[0.03] dark:hover:bg-white/10"
              aria-label="Sort Codex quotas by remaining"
            >
              {QUOTA_SORT_OPTIONS.map((option) => (
                <option key={option.value} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
          )}
          <button
            type="button"
            onClick={() => setExpiringFirst((prev) => !prev)}
            aria-pressed={expiringFirst}
            className={`flex h-8 shrink-0 items-center gap-1 rounded-lg border px-2 text-xs transition-colors ${expiringFirst ? "border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-400" : "border-black/10 text-text-primary hover:bg-black/5 dark:border-white/10 dark:hover:bg-white/5"}`}
            title="Sort accounts by earliest quota reset time"
          >
            <span aria-hidden="true" className="material-symbols-outlined text-[14px]">hourglass_top</span>
            <span className="hidden sm:inline">Expiring first</span>
          </button>

          {/* Bulk: disable depleted */}
          <button
            type="button"
            onClick={handleDisableDepleted}
            disabled={bulkToggling}
            className="flex h-8 shrink-0 items-center gap-1 rounded-lg border border-red-500/30 px-2 text-xs text-red-700 dark:text-red-400 transition-colors hover:bg-red-500/10 disabled:opacity-50"
            title="Disable connections with depleted quota (within current filter)"
          >
            <span aria-hidden="true" className="material-symbols-outlined text-[14px]">block</span>
            <span className="hidden sm:inline">Turn off Empty</span>
          </button>

          {/* Bulk: enable available */}
          <button
            type="button"
            onClick={handleEnableAvailable}
            disabled={bulkToggling}
            className="flex h-8 shrink-0 items-center gap-1 rounded-lg border border-emerald-500/30 px-2 text-xs text-emerald-800 dark:text-emerald-400 transition-colors hover:bg-emerald-500/10 disabled:opacity-50"
            title="Enable connections that still have quota (within current filter)"
          >
            <span aria-hidden="true" className="material-symbols-outlined text-[14px]">check_circle</span>
            <span className="hidden sm:inline">Turn on Available</span>
          </button>

          {/* Auto-refresh toggle */}
          <button
            onClick={() => setAutoRefresh((prev) => !prev)}
            className="flex h-8 shrink-0 items-center gap-1 rounded-lg border border-black/10 px-2 text-xs transition-colors hover:bg-black/5 dark:border-white/10 dark:hover:bg-white/5"
            title={autoRefresh ? "Disable auto-refresh" : "Enable auto-refresh"}
          >
            <span aria-hidden="true"
              className={`material-symbols-outlined text-[14px] ${
                autoRefresh ? "text-primary" : "text-text-muted"
              }`}
            >
              {autoRefresh ? "toggle_on" : "toggle_off"}
            </span>
            <span className="hidden text-text-primary sm:inline">Auto-refresh</span>
            {autoRefresh && (
              <span className="text-[10px] text-text-muted tabular-nums">({countdown}s)</span>
            )}
          </button>

          {/* Refresh all button */}
          <button
            type="button"
            onClick={() => refreshAll(true)}
            disabled={refreshingAll}
            className="flex h-8 shrink-0 items-center gap-1 rounded-lg border border-black/10 px-2 text-xs text-text-primary transition-colors hover:bg-black/5 dark:border-white/10 dark:hover:bg-white/5 disabled:opacity-50"
            title="Refresh all"
          >
            <span aria-hidden="true" className={`material-symbols-outlined text-[14px] ${refreshingAll ? "animate-spin" : ""}`}>refresh</span>
          </button>
        </div>
      </div>

      {/* Provider cards: 2 columns, compact */}
      <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
        {sortedConnections.map((conn) => {
          const quota = quotaData[conn.id];
          const isLoading = loading[conn.id];
          const error = errors[conn.id];

          // Use table layout for all providers
          const isInactive = conn.isActive === false;
          const isCodex = conn.provider === "codex";
          const claudeReset = conn.provider === "claude" ? quota?.raw?.resetCredits : null;
          const resetLabel = isCodex ? "Codex reset credit" : "Claude limit reset";
          const resetCreditCount = getResetCreditCount(quota);
          const isResettingLimit = resettingLimitId === conn.id;
          const rowBusy =
            deletingId === conn.id ||
            togglingId === conn.id ||
            isResettingLimit;

          return (
            <Card
              key={conn.id}
              padding="none"
              className={`min-w-0 ${isInactive ? "opacity-60" : ""}`}
            >
              <div className="px-3 py-2 border-b border-black/10 dark:border-white/10">
                <div className="flex items-center justify-between gap-2">
                  <div className="flex items-center gap-2 min-w-0">
                    <div className="w-8 h-8 shrink-0 rounded-md flex items-center justify-center overflow-hidden">
                      <ProviderIcon
                        src={`/providers/${conn.provider}.png`}
                        alt={conn.provider}
                        size={32}
                        className="object-contain"
                        fallbackText={
                          conn.provider?.slice(0, 2).toUpperCase() || "PR"
                        }
                        providerId={conn.provider}
                      />
                    </div>
                    <div className="min-w-0">
                      <h3 className="text-sm font-semibold text-text-primary capitalize truncate">
                        {conn.provider}
                      </h3>
                      {(() => {
                        const label = getConnectionLabel(conn);
                        const secondary = getConnectionSecondaryLabel(conn);
                        if (!label && !secondary && conn.provider !== "kiro") return null;
                        return (
                          <>
                            {label && (
                              <p className="text-xs text-text-muted truncate">{label}</p>
                            )}
                            {secondary && (
                              <p className="text-[10px] text-text-muted/70 truncate">{secondary}</p>
                            )}
                            {conn.provider === "kiro" && (
                              <div className="mt-1 flex flex-wrap items-center gap-1">
                                <span className="rounded-full bg-brand-500/10 px-2 py-0.5 text-[10px] font-semibold text-brand-600 dark:text-brand-300">
                                  {kiroMethodLabel(conn)}
                                </span>
                                {kiroRegion(conn) && (
                                  <span className="rounded-full bg-blue-500/10 px-2 py-0.5 text-[10px] font-semibold text-blue-700 dark:text-blue-400">
                                    {kiroRegion(conn)}
                                  </span>
                                )}
                                {conn.providerSpecificData?.profileArn && (
                                  <button
                                    type="button"
                                    onClick={() => copy(conn.providerSpecificData!.profileArn!, conn.id)}
                                    title={conn.providerSpecificData.profileArn}
                                    className="inline-flex max-w-full items-center gap-1 rounded-full border border-border-subtle px-2 py-0.5 text-[10px] text-text-muted transition-colors hover:text-primary"
                                  >
                                    <span aria-hidden="true" className="material-symbols-outlined text-[12px]">
                                      {copied === conn.id ? "check" : "content_copy"}
                                    </span>
                                    <code className="truncate font-mono">
                                      {conn.providerSpecificData.profileArn}
                                    </code>
                                  </button>
                                )}
                              </div>
                            )}
                          </>
                        );
                      })()}
                    </div>
                  </div>

                  <div className="flex items-center gap-1 shrink-0">
                    {(isCodex || claudeReset) && (
                      <>
                        <Tooltip
                          text={
                            resetCreditCount > 0
                              ? claudeReset
                                ? `${translate("Use your reset now")} (${resetCreditCount} ${translate("left")}, ${translate("use by")} ${formatCreditDate(claudeReset.expiresAt)}) · ${translate("refills")} ${formatClaudeResetClears(claudeReset.clears)}`
                                : `${translate("Use one")} ${resetLabel}. ${translate("Available")}: ${resetCreditCount}`
                              : `${translate("No")} ${resetLabel}s ${translate("available")}`
                          }
                        >
                          <button
                            type="button"
                            onClick={() =>
                              setResetConfirmState({
                                connection: conn,
                                resetCreditCount,
                              })
                            }
                            disabled={
                              resetCreditCount <= 0 || isLoading || rowBusy
                            }
                            aria-label={
                              resetCreditCount > 0
                                ? `${translate("Use one")} ${resetLabel}. ${resetCreditCount} ${translate("available")}.`
                                : `${translate("No")} ${resetLabel}s ${translate("available")}`
                            }
                            className={`flex h-8 min-w-10 items-center justify-center gap-1 rounded-lg border px-2 text-[11px] font-medium tabular-nums transition-colors disabled:cursor-not-allowed disabled:opacity-60 ${
                              resetCreditCount > 0
                                ? "border-primary/30 bg-primary/5 text-primary hover:bg-primary/10"
                                : "border-black/10 bg-black/[0.02] text-text-muted dark:border-white/10 dark:bg-white/[0.03]"
                            }`}
                          >
                            <span aria-hidden="true"
                              className={`material-symbols-outlined text-[15px] ${isResettingLimit ? "animate-spin" : ""}`}
                            >
                              {isResettingLimit
                                ? "progress_activity"
                                : "restart_alt"}
                            </span>
                            <span>{resetCreditCount}</span>
                          </button>
                        </Tooltip>
                        <Tooltip text={isCodex ? "View Codex reset credit expiry" : "View Claude Code reset expiry"}>
                          <button
                            type="button"
                            onClick={() => (isCodex ? handleViewCodexResetCredits(conn) : handleViewClaudeResets(conn, claudeReset))}
                            disabled={isLoading || rowBusy}
                            aria-label={isCodex ? "View Codex reset credit expiry" : "View Claude Code reset expiry"}
                            className="flex h-8 w-8 items-center justify-center rounded-lg border border-black/10 text-text-muted transition-colors hover:bg-black/5 hover:text-primary disabled:cursor-not-allowed disabled:opacity-50 dark:border-white/10 dark:hover:bg-white/5"
                          >
                            <span aria-hidden="true" className="material-symbols-outlined text-[17px]">
                              schedule
                            </span>
                          </button>
                        </Tooltip>
                      </>
                    )}
                    {AUTO_PING_SETTINGS_KEYS[conn.provider as keyof typeof AUTO_PING_SETTINGS_KEYS] && conn.authType === "oauth" && (() => {
                      const cfg = autoPingConfigs[conn.provider] || {};
                      const isReactive = cfg.connections?.[conn.id] === true;
                      const schedule = cfg.schedules?.[conn.id];
                      const isSchedule = schedule?.enabled === true;
                      const isActive = isReactive || isSchedule;

                      const activeModes: string[] = [];
                      if (isReactive) activeModes.push("On reset");
                      if (isSchedule) {
                        const summary = getScheduleSlotLabels(schedule).join(" / ");
                        activeModes.push(`${translate("Scheduled")} (${summary || translate("active")})`);
                      }
                      const tooltipText = activeModes.length > 0
                        ? `${translate("Auto-ping")} ${translate("active")}: ${activeModes.join(" + ")}. ${translate("Click to configure.")}`
                        : conn.provider === "codex"
                          ? "Auto-starts the next 5h Codex window after reset or on schedule. Click to configure."
                          : "Auto-starts a new window on quota reset or fixed schedule. Click to configure.";

                      return (
                        <Tooltip text={tooltipText}>
                          <button
                            type="button"
                            onClick={() => setScheduleConnection(conn)}
                            aria-label="Configure auto-ping"
                            className={`flex h-8 w-8 items-center justify-center rounded-lg transition-colors hover:bg-black/5 dark:hover:bg-white/5 ${isActive ? "text-primary" : "text-text-muted"}`}
                          >
                            <span aria-hidden="true" className="material-symbols-outlined text-[18px]">bolt</span>
                          </button>
                        </Tooltip>
                      );
                    })()}
                    <Tooltip text="Refresh quota">
                      <button
                        type="button"
                        onClick={() => refreshProvider(conn.id, conn.provider)}
                        disabled={isLoading || rowBusy}
                        aria-label="Refresh quota"
                        className="flex h-8 w-8 items-center justify-center rounded-lg hover:bg-black/5 dark:hover:bg-white/5 transition-colors disabled:opacity-50"
                      >
                        <span aria-hidden="true"
                          className={`material-symbols-outlined text-[18px] text-text-muted ${isLoading ? "animate-spin" : ""}`}
                        >
                          refresh
                        </span>
                      </button>
                    </Tooltip>
                    <Tooltip text="Edit connection">
                      <button
                        type="button"
                        onClick={() => {
                          setSelectedConnection(conn);
                          setShowEditModal(true);
                        }}
                        disabled={rowBusy}
                        aria-label="Edit connection"
                        className="flex h-8 w-8 items-center justify-center rounded-lg hover:bg-black/5 dark:hover:bg-white/5 text-text-muted hover:text-primary transition-colors disabled:opacity-50"
                      >
                        <span aria-hidden="true" className="material-symbols-outlined text-[18px]">
                          edit
                        </span>
                      </button>
                    </Tooltip>
                    <Tooltip text="Delete connection">
                      <button
                        type="button"
                        onClick={() => handleDeleteConnection(conn.id)}
                        disabled={rowBusy}
                        aria-label="Delete connection"
                        className="flex h-8 w-8 items-center justify-center rounded-lg hover:bg-red-500/10 text-red-700 dark:text-red-400 transition-colors disabled:opacity-50"
                      >
                        <span aria-hidden="true"
                          className={`material-symbols-outlined text-[18px] ${deletingId === conn.id ? "animate-pulse" : ""}`}
                        >
                          delete
                        </span>
                      </button>
                    </Tooltip>
                    <div
                      className="inline-flex items-center pl-0.5"
                      title={
                        (conn.isActive ?? true)
                          ? "Disable connection"
                          : "Enable connection"
                      }
                    >
                      <Toggle
                        size="sm"
                        checked={conn.isActive ?? true}
                        disabled={rowBusy}
                        onChange={(nextActive: boolean) =>
                          handleToggleConnectionActive(conn.id, nextActive)
                        }
                      />
                    </div>
                  </div>
                </div>
              </div>

              <div className="px-2 py-1.5">
                {isLoading ? (
                  <div className="text-center py-5 text-text-muted">
                    <span aria-hidden="true" className="material-symbols-outlined text-[28px] animate-spin">
                      progress_activity
                    </span>
                  </div>
                ) : error ? (
                  <div className="text-center py-5">
                    <span aria-hidden="true" className="material-symbols-outlined text-[28px] text-red-700 dark:text-red-400">
                      error
                    </span>
                    <p className="mt-1.5 text-xs text-text-muted">{error}</p>
                  </div>
                ) : quota?.message ? (
                  <div className="text-center py-5">
                    <p className="text-xs text-text-muted">{quota.message}</p>
                  </div>
                ) : (
                  (() => {
                    const rawQuotas = quota?.quotas || [];
                    const visibleQuotas = filterQuotasByVisibility(conn.provider, rawQuotas, quotaVisibility);
                    const hiddenQuotaRows = getHiddenQuotaRows(conn.provider, rawQuotas, quotaVisibility);
                    return (
                      <>
                        <QuotaTable
                          quotas={visibleQuotas}
                          compact
                          sortMode="default"
                          showSortLabel={
                            conn.provider === "codex" && quotaSortMode !== "default"
                          }
                          onHideQuota={(quotaRow) => handleHideQuota(conn.provider, quotaRow)}
                        />
                        {quota?.message && !error && !isLoading && (
                          <p className="mt-2 px-1 text-[10px] leading-relaxed text-text-muted">
                            {quota.message}
                          </p>
                        )}
                        {hiddenQuotaRows.length > 0 && (
                          <div className="mt-2 flex min-w-0 items-center gap-1 border-t border-black/5 pt-2 text-[10px] text-text-muted dark:border-white/5">
                            <span aria-hidden="true" className="material-symbols-outlined shrink-0 text-[14px]">
                              visibility_off
                            </span>
                            <span className="shrink-0">Hidden:</span>
                            <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto whitespace-nowrap pb-2">
                              {hiddenQuotaRows.map((quotaRow: any) => (
                                <button
                                  key={getQuotaVisibilityKey(quotaRow)}
                                  type="button"
                                  onClick={() => handleShowQuota(conn.provider, quotaRow)}
                                  className="shrink-0 rounded-md border border-black/10 px-1.5 py-0.5 transition-colors hover:bg-black/5 hover:text-text-primary dark:border-white/10 dark:hover:bg-white/5"
                                  title="Show this quota row"
                                >
                                  {quotaRow.name}
                                </button>
                              ))}
                            </div>
                          </div>
                        )}
                      </>
                    );
                  })()
                )}
              </div>
            </Card>
          );
        })}
      </div>

      {/* Pagination */}
      <div className="rounded-xl border border-black/10 bg-black/[0.02] px-3 py-2 dark:border-white/10 dark:bg-white/[0.03]">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-xs text-text-muted">{connectionsPageSummary}</span>
          <div className="flex flex-wrap items-center gap-2">
            <select
              value={isCustomPageSize ? "custom" : String(pageSize)}
              onChange={(event) => {
                const nextValue = event.target.value;
                if (nextValue === "custom") return;
                const nextPageSize = Number.parseInt(nextValue, 10);
                if (Number.isFinite(nextPageSize)) {
                  setPage(1);
                  setPageSize(nextPageSize);
                  setCustomPageSizeInput(String(nextPageSize));
                }
              }}
              className="h-8 rounded-lg border border-black/10 bg-black/[0.02] px-2 text-xs text-text-primary outline-none transition-colors hover:bg-black/5 dark:border-white/10 dark:bg-white/[0.03] dark:hover:bg-white/10"
              aria-label="Accounts per page"
            >
              {ACCOUNT_PAGE_SIZE_OPTIONS.map((option) => (
                <option key={option} value={String(option)}>
                  {option} / page
                </option>
              ))}
              <option value="custom">{isCustomPageSize ? pageSizeLabel : "Custom"}</option>
            </select>
            <input
              type="number"
              min="1"
              max={String(ACCOUNT_PAGE_SIZE_MAX)}
              inputMode="numeric"
              value={customPageSizeInput}
              onChange={(event) => setCustomPageSizeInput(event.target.value)}
              onBlur={() => {
                const parsedValue = Number.parseInt(customPageSizeInput, 10);
                if (!Number.isFinite(parsedValue)) {
                  setCustomPageSizeInput(String(pageSize));
                  return;
                }
                const nextPageSize = Math.min(ACCOUNT_PAGE_SIZE_MAX, Math.max(1, parsedValue));
                setPage(1);
                setPageSize(nextPageSize);
                setCustomPageSizeInput(String(nextPageSize));
              }}
              onKeyDown={(event) => {
                if (event.key !== "Enter") return;
                const parsedValue = Number.parseInt(customPageSizeInput, 10);
                if (!Number.isFinite(parsedValue)) {
                  setCustomPageSizeInput(String(pageSize));
                  return;
                }
                const nextPageSize = Math.min(ACCOUNT_PAGE_SIZE_MAX, Math.max(1, parsedValue));
                setPage(1);
                setPageSize(nextPageSize);
                setCustomPageSizeInput(String(nextPageSize));
              }}
              className="h-8 w-20 rounded-lg border border-black/10 bg-black/[0.02] px-2 text-xs text-text-primary outline-none transition-colors hover:bg-black/5 dark:border-white/10 dark:bg-white/[0.03] dark:hover:bg-white/10"
              aria-label="Custom accounts per page"
              placeholder="Custom"
            />
            <span className="text-xs text-text-muted">
              Page {pagination.page} / {pagination.totalPages}
            </span>
          </div>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              onClick={() => setPage(1)}
              disabled={pagination.page <= 1 || connectionsLoading || refreshingAll}
              className="flex h-8 items-center rounded-lg border border-black/10 px-3 text-xs text-text-primary transition-colors hover:bg-black/5 disabled:cursor-not-allowed disabled:opacity-40 dark:border-white/10 dark:hover:bg-white/5"
            >
              First Page
            </button>
            <button
              type="button"
              onClick={() => setPage((currentPage) => Math.max(1, currentPage - 1))}
              disabled={pagination.page <= 1 || connectionsLoading || refreshingAll}
              className="flex h-8 w-8 items-center justify-center rounded-lg border border-black/10 text-text-primary transition-colors hover:bg-black/5 disabled:cursor-not-allowed disabled:opacity-40 dark:border-white/10 dark:hover:bg-white/5"
              aria-label="Previous accounts page"
            >
              <span aria-hidden="true" className="material-symbols-outlined text-[16px]">
                chevron_left
              </span>
            </button>
            <button
              type="button"
              onClick={() =>
                setPage((currentPage) => Math.min(pagination.totalPages, currentPage + 1))
              }
              disabled={pagination.page >= pagination.totalPages || connectionsLoading || refreshingAll}
              className="flex h-8 w-8 items-center justify-center rounded-lg border border-black/10 text-text-primary transition-colors hover:bg-black/5 disabled:cursor-not-allowed disabled:opacity-40 dark:border-white/10 dark:hover:bg-white/5"
              aria-label="Next accounts page"
            >
              <span aria-hidden="true" className="material-symbols-outlined text-[16px]">
                chevron_right
              </span>
            </button>
            <button
              type="button"
              onClick={() => setPage(pagination.totalPages)}
              disabled={pagination.page >= pagination.totalPages || connectionsLoading || refreshingAll}
              className="flex h-8 items-center rounded-lg border border-black/10 px-3 text-xs text-text-primary transition-colors hover:bg-black/5 disabled:cursor-not-allowed disabled:opacity-40 dark:border-white/10 dark:hover:bg-white/5"
            >
              Last Page
            </button>
          </div>
        </div>
      </div>

      <EditConnectionModal
        isOpen={showEditModal}
        connection={selectedConnection}
        proxyPools={proxyPools}
        onSave={handleUpdateConnection}
        onClose={() => {
          setShowEditModal(false);
          setSelectedConnection(null);
        }}
      />

      <ConfirmModal
        isOpen={!!deleteConfirmId}
        onClose={() => deletingId ? undefined : setDeleteConfirmId(null)}
        onConfirm={confirmDeleteConnection}
        title="Delete connection"
        message="Are you sure you want to delete this connection? This action cannot be undone."
        confirmText="Delete"
        variant="danger"
        loading={deletingId !== null}
      />

      <ConfirmModal
        isOpen={Boolean(resetConfirmState)}
        onClose={() => {
          if (!resettingLimitId) setResetConfirmState(null);
        }}
        onConfirm={async () => {
          const connection = resetConfirmState?.connection;
          if (!connection) return;
          await handleResetLimit(connection.id, connection.provider);
          setResetConfirmState(null);
        }}
        title={resetConfirmState?.connection?.provider === "claude" ? "Reset Claude limits?" : "Reset Codex limit?"}
        message={resetConfirmState?.connection?.provider === "claude"
          ? translate("Refills your {0} now for {1} · your weekly reset day stays {2}. This cannot be undone. Resets left: {3}.", formatClaudeResetClears(quotaData[resetConfirmState.connection.id]?.raw?.resetCredits?.clears), getConnectionLabel(resetConfirmState.connection) || translate("this account"), formatCreditDate(quotaData[resetConfirmState.connection.id]?.raw?.resetCredits?.weeklyResetsAt), resetConfirmState.resetCreditCount ?? 0)
          : translate("Use 1 Codex reset credit for {0}. This cannot be undone. Remaining credits: {1}.", getConnectionLabel(resetConfirmState?.connection || { id: "", provider: "codex" }) || translate("this account"), resetConfirmState?.resetCreditCount ?? 0)}
        confirmText="Reset limit"
        cancelText="Cancel"
        variant="danger"
        loading={Boolean(resettingLimitId)}
      />

      {resetCreditsState && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 px-4 backdrop-blur-sm">
          <div className="w-full max-w-2xl overflow-hidden rounded-2xl border border-black/15 bg-white shadow-2xl ring-1 ring-black/10 dark:border-white/15 dark:bg-neutral-950 dark:ring-white/10">
            <div className="flex items-start justify-between gap-3 border-b border-black/10 bg-black/[0.03] px-4 py-3 dark:border-white/10 dark:bg-white/[0.04]">
              <div className="min-w-0">
                <h3 className="text-base font-semibold text-text-primary">
                  {resetCreditsState.data?.kind === "claude" ? "Claude Code Limit Resets" : "Codex Reset Credit Expiry"}
                </h3>
                <p className="mt-0.5 truncate text-xs text-text-muted">
                  {getConnectionLabel(resetCreditsState.connection) ||
                    (resetCreditsState.data?.kind === "claude" ? "Claude account" : "Codex account")}
                </p>
              </div>
              <button
                type="button"
                onClick={() => setResetCreditsState(null)}
                className="flex h-8 w-8 items-center justify-center rounded-lg text-text-muted transition-colors hover:bg-black/5 hover:text-text-primary dark:hover:bg-white/5"
                aria-label="Close reset credit expiry modal"
              >
                <span aria-hidden="true" className="material-symbols-outlined text-[18px]">
                  close
                </span>
              </button>
            </div>

            <div className="max-h-[70vh] overflow-auto bg-white p-4 dark:bg-neutral-950">
              {resetCreditsState.loading ? (
                <div className="flex items-center justify-center gap-2 py-10 text-sm text-text-muted">
                  <span aria-hidden="true" className="material-symbols-outlined animate-spin text-[20px]">
                    progress_activity
                  </span>
                  Loading reset credits...
                </div>
              ) : resetCreditsState.error ? (
                <div className="rounded-xl border border-red-500/20 bg-red-500/10 px-3 py-2 text-sm text-red-700 dark:text-red-300">
                  {resetCreditsState.error}
                </div>
              ) : resetCreditsState.data?.kind === "claude" && resetCreditsState.data.grants?.length ? (
                <div className="space-y-3">
                  <div className="flex items-center justify-between rounded-xl border border-black/10 bg-black/[0.02] px-3 py-2 text-xs text-text-muted dark:border-white/10 dark:bg-white/[0.03]">
                    <span>
                      {resetCreditsState.data.availableCount ?? 0} reset
                      {resetCreditsState.data.availableCount === 1 ? "" : "s"} left
                    </span>
                    <span>
                      Weekly reset day: {formatCreditDate(resetCreditsState.data.weeklyResetsAt)}
                    </span>
                  </div>
                  <div className="overflow-x-auto rounded-xl border border-black/10 dark:border-white/10">
                    <table className="w-full min-w-[560px] text-left text-sm">
                      <thead className="bg-black/[0.03] text-xs uppercase tracking-wide text-text-muted dark:bg-white/[0.04]">
                        <tr>
                          <th className="px-3 py-2 font-medium">Reset</th>
                          <th className="px-3 py-2 font-medium">Left</th>
                          <th className="px-3 py-2 font-medium">Refills</th>
                          <th className="px-3 py-2 font-medium">Use By</th>
                          <th className="px-3 py-2 font-medium">Remaining</th>
                        </tr>
                      </thead>
                      <tbody>
                        {(resetCreditsState.data.grants || []).map((grant: any) => (
                          <tr key={grant.id} className="border-t border-black/5 dark:border-white/5">
                            <td className="px-3 py-2">
                              <div className="text-text-primary">{grant.label || grant.id}</div>
                              <span className="mt-1 inline-block rounded-full bg-primary/10 px-2 py-0.5 text-xs font-medium text-primary">
                                {claudeGrantStatus(grant)}
                              </span>
                            </td>
                            <td className="whitespace-nowrap px-3 py-2 font-medium tabular-nums text-text-primary">
                              {grant.resetsLeft} / {grant.resetsTotal}
                            </td>
                            <td className="px-3 py-2 text-text-muted">{formatClaudeResetClears(grant.clears)}</td>
                            <td className="px-3 py-2 text-text-primary">{formatCreditDate(grant.endsAt)}</td>
                            <td className="whitespace-nowrap px-3 py-2 font-medium text-text-primary">
                              {formatTimeRemaining(grant.endsAt)}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </div>
              ) : resetCreditsState.data?.credits?.length ? (
                <div className="space-y-3">
                  <div className="flex items-center justify-between rounded-xl border border-black/10 bg-black/[0.02] px-3 py-2 text-xs text-text-muted dark:border-white/10 dark:bg-white/[0.03]">
                    <span>
                      {resetCreditsState.data.credits.length} reset credit
                      {resetCreditsState.data.credits.length === 1 ? "" : "s"}
                    </span>
                    <span>
                      {resetCreditsState.data.availableCount ?? 0} available
                    </span>
                  </div>
                  <div className="overflow-x-auto rounded-xl border border-black/10 dark:border-white/10">
                    <table className="w-full min-w-[560px] text-left text-sm">
                      <thead className="bg-black/[0.03] text-xs uppercase tracking-wide text-text-muted dark:bg-white/[0.04]">
                        <tr>
                          <th className="px-3 py-2 font-medium">Status</th>
                          <th className="px-3 py-2 font-medium">Granted At</th>
                          <th className="px-3 py-2 font-medium">Expires At</th>
                          <th className="px-3 py-2 font-medium">Remaining</th>
                        </tr>
                      </thead>
                      <tbody>
                        {resetCreditsState.data.credits.map((credit: CodexResetCredit, index: number) => (
                          <tr
                            key={`${credit.status}-${credit.expiresAt || index}`}
                            className="border-t border-black/5 dark:border-white/5"
                          >
                            <td className="px-3 py-2">
                              <span className="rounded-full bg-primary/10 px-2 py-0.5 text-xs font-medium text-primary">
                                {credit.status || "unknown"}
                              </span>
                            </td>
                            <td className="px-3 py-2 text-text-muted">
                              {formatCreditDate(credit.grantedAt)}
                            </td>
                            <td className="px-3 py-2 text-text-primary">
                              {formatCreditDate(credit.expiresAt)}
                            </td>
                            <td className="px-3 py-2 font-medium text-text-primary">
                              {formatTimeRemaining(credit.expiresAt)}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </div>
              ) : (
                <div className="rounded-xl border border-black/10 bg-black/[0.02] px-3 py-8 text-center text-sm text-text-muted dark:border-white/10 dark:bg-white/[0.03]">
                  {resetCreditsState.data?.kind === "claude"
                    ? "No limit resets available for this account."
                    : "No reset credit details returned for this account."}
                </div>
              )}
            </div>
          </div>
        </div>
      )}

      {scheduleConnection && (
        <AutoPingScheduleModal
          isOpen={!!scheduleConnection}
          onClose={() => setScheduleConnection(null)}
          connection={scheduleConnection}
          reactive={autoPingConfigs[scheduleConnection.provider]?.connections?.[scheduleConnection.id] === true}
          schedule={autoPingConfigs[scheduleConnection.provider]?.schedules?.[scheduleConnection.id] || null}
          onSave={(result) => handleSaveAutoPing(scheduleConnection.id, scheduleConnection.provider, result)}
        />
      )}
    </div>
  );
}
