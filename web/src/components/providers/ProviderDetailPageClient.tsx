import { useState, useEffect, useCallback, useRef } from "react";
import { translate } from "@/i18n/runtime";
// import { useParams, useRouter } from "next/navigation";  // ported: next.js -> Astro+React
// import Link from "next/link";  // ported: next.js -> Astro+React
// import Image from "next/image";  // ported: next.js -> Astro+React
import { Card, Button, Modal, CardSkeleton, OAuthModal, KiroOAuthWrapper, CursorAuthModal, ZedAuthModal, IFlowCookieModal, GitLabAuthModal, XiaomiMimoAuthModal, Toggle, EditConnectionModal, NoAuthProxyCard, FreeTierLimits } from "@/shared/components";
import { ConfirmModal } from "@/shared/components/Modal";
import { useNotificationStore } from "@/store/notificationStore";
import { OAUTH_PROVIDERS, APIKEY_PROVIDERS, FREE_PROVIDERS, FREE_TIER_PROVIDERS, WEB_COOKIE_PROVIDERS, getProviderAlias, isOpenAICompatibleProvider, isAnthropicCompatibleProvider, AI_PROVIDERS, THINKING_CONFIG } from "@/shared/constants/providers";
import { getModelsByProviderId, useEnsureCatalog } from "@/shared/constants/models";
import { useAvailableModels } from "@/shared/models/availableModels";
import SimulationModeToggle from "@/components/providers/SimulationModeToggle";
import CustomHeadersCard from "@/components/providers/CustomHeadersCard";
import { useCopyToClipboard } from "@/shared/hooks/useCopyToClipboard";
import { useModelCaps } from "@/shared/hooks/useModelCaps";
import { fetchSuggestedModels } from "@/shared/utils/providerModelsFetcher";
import { type CustomModelEntry } from "@/shared/utils/providerCustomModels";
import {
  getThinkingLevels,
  unionThinkingLevels,
  levelsFromThinkingConfig,
} from "@/shared/utils/thinkingLevels";
import ModelRow from "./ModelRow";
import CompatibleModelsSection from "./CompatibleModelsSection";
import ConnectionRow from "./ConnectionRow";
import AddApiKeyModal from "./AddApiKeyModal";
import EditCompatibleNodeModal from "./EditCompatibleNodeModal";
import AddCustomModelModal from "./AddCustomModelModal";
import BulkImportCodexModal from "./BulkImportCodexModal";
import BulkImportGrokCliModal from "./BulkImportGrokCliModal";
import MinimaxLeaseButton from "./MinimaxLeaseButton";
import WebLoginButton, { WEB_LOGIN_PROVIDERS } from "./WebLoginButton";
import AutoPingScheduleModal from "@/components/usage/AutoPingScheduleModal";
import { getScheduleSlotLabels, type PingSchedule } from "@/shared/services/quotaPingSchedule";
import { fetchSettingsStrict } from "@/shared/utils/api";

const ONE_BY_ONE_DELAY_MS = 1000;

// 9router MCODE_LEASE_PROVIDERS — MiniMax Code providers that can borrow the
// desktop app's sign-in over the local auth-lease pipe (authType mcode-lease).
const MCODE_LEASE_PROVIDERS = new Set(["minimax-code", "minimax-code-global"]);

const AUTO_PING_SETTINGS_KEYS: Record<string, string> = {
  claude: "claudeAutoPing",
  codex: "codexAutoPing",
};

function sleep(ms: number) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

// Turn a failed response into a message a user can act on. 401 is the routine
// trigger here (expired dashboard session) and must not read as a generic
// server fault — the fix is to sign in again.
function describeFailure(res: { status?: number } | null | undefined, what: string) {
  if (res?.status === 401) return `${translate("Your session expired. Sign in again to")} ${translate(what)}.`;
  if (res?.status === 403) return `${translate("Not authorized to")} ${translate(what)}.`;
  return `${translate("Failed to")} ${translate(what)} (${res?.status ?? translate("network error")}).`;
}

export default function ProviderDetailPageClient() {
  // useParams/useRouter shims for Astro (no Next.js runtime)
  const [params, setParams] = useState<{ id: string }>({ id: "" });
  const [mounted, setMounted] = useState<boolean>(false);
  useEnsureCatalog();
  const { getCaps } = useModelCaps();
  useEffect(() => {
    setMounted(true);
    setParams({ id: window.location.pathname.split("/").filter(Boolean).pop() || "" });
  }, []);
  const router = {
    push: (url: string) => { window.location.href = url; },
    replace: (url: string) => { window.location.replace(url); },
    back: () => { window.history.back(); },
  };
  const providerId = params.id;
  // Authoritative Available Models list (catalog + live + custom, merged).
  const am = useAvailableModels(providerId);
  const [connections, setConnections] = useState<any[]>([]);
  const [loading, setLoading] = useState(true);
  const [providerNode, setProviderNode] = useState(null);
  const [proxyPools, setProxyPools] = useState([]);
  const [showOAuthModal, setShowOAuthModal] = useState(false);
  const [showIFlowCookieModal, setShowIFlowCookieModal] = useState(false);
  const [showAddApiKeyModal, setShowAddApiKeyModal] = useState(false);
  const [addConnectionError, setAddConnectionError] = useState("");
  const [showEditModal, setShowEditModal] = useState(false);
  const [showEditNodeModal, setShowEditNodeModal] = useState(false);
  const [showBulkProxyModal, setShowBulkProxyModal] = useState(false);
  const [selectedConnection, setSelectedConnection] = useState(null);
  const [modelAliases, setModelAliases] = useState({});
  const [customModels, setCustomModels] = useState<CustomModelEntry[]>([]);
  const [headerImgError, setHeaderImgError] = useState(false);
  const [modelTestResults, setModelTestResults] = useState({});
  const [modelsTestError, setModelsTestError] = useState("");
  const [testingModelIds, setTestingModelIds] = useState(new Set<string>());
  const [showAddCustomModel, setShowAddCustomModel] = useState(false);
  const [showBulkImportCodex, setShowBulkImportCodex] = useState(false);
  const [showBulkImportGrokCli, setShowBulkImportGrokCli] = useState(false);
  const [selectedConnectionIds, setSelectedConnectionIds] = useState([]);
  const [bulkDeletePending, setBulkDeletePending] = useState(false);
  const [bulkDeleting, setBulkDeleting] = useState(false);
  const [bulkProxyPoolId, setBulkProxyPoolId] = useState("__none__");
  const [bulkUpdatingProxy, setBulkUpdatingProxy] = useState(false);
  const [providerStrategy, setProviderStrategy] = useState(null); // null = use global, "round-robin" = override
  const [providerStickyLimit, setProviderStickyLimit] = useState("");
  const [thinkingMode, setThinkingMode] = useState("auto");
  const [suggestedModels, setSuggestedModels] = useState([]);
  const [autoPing, setAutoPing] = useState<{ enabled: boolean; connections: Record<string, boolean>; schedules: Record<string, PingSchedule> }>({ enabled: false, connections: {}, schedules: {} });
  const [scheduleConnection, setScheduleConnection] = useState<any | null>(null);
  const [showAgRiskModal, setShowAgRiskModal] = useState(false);
  const [oneByOneRunning, setOneByOneRunning] = useState(false);
  const [oneByOneStopping, setOneByOneStopping] = useState(false);
  const [oneByOneCurrentConnectionId, setOneByOneCurrentConnectionId] = useState<string | null>(null);
  const [oneByOneResults, setOneByOneResults] = useState<Record<string, { state: string; error: string | null }>>({});
  const [oneByOneSummary, setOneByOneSummary] = useState<null | { total: number; completed: number; passed: number; failed: number; stopped: boolean }>(null);
  const stopOneByOneRef = useRef(false);
  const [importingQoderModels, setImportingQoderModels] = useState(false);
  const [importingClineModels, setImportingClineModels] = useState(false);
  const { copied, copy } = useCopyToClipboard();
  const notify = useNotificationStore();
  const AG_RISK_STORAGE_KEY = "ag_risk_confirmed";
  const [deleteConnTarget, setDeleteConnTarget] = useState<any>(null);
  const [deletingConn, setDeletingConn] = useState<boolean>(false);
  const [deleteNodeTarget, setDeleteNodeTarget] = useState<{ name: string; type: string } | null>(null);
  const [deletingNode, setDeletingNode] = useState<boolean>(false);
  const [disableAllTarget, setDisableAllTarget] = useState<string[] | null>(null);
  // A failed connections/nodes fetch used to leave `connections = []` and
  // `providerNode = null`, which renders "No connections yet" plus a working
  // Add-Connection CTA, or "Provider not found" for a compatible node — both
  // of which invite the user to create a duplicate. 401 (expired session) is
  // the routine trigger, and this page is not auth-gated.
  const [loadError, setLoadError] = useState<string | null>(null);

  const providerInfo = providerNode
    ? {
        id: providerNode.id,
        name: providerNode.name || (providerNode.type === "anthropic-compatible" ? "Anthropic Compatible" : "OpenAI Compatible"),
        color: providerNode.type === "anthropic-compatible" ? "#D97757" : "#10A37F",
        textIcon: providerNode.type === "anthropic-compatible" ? "AC" : "OC",
        apiType: providerNode.apiType,
        baseUrl: providerNode.baseUrl,
        type: providerNode.type,
      }
    : (OAUTH_PROVIDERS[providerId] || APIKEY_PROVIDERS[providerId] || FREE_PROVIDERS[providerId] || FREE_TIER_PROVIDERS[providerId] || WEB_COOKIE_PROVIDERS[providerId]);
  const authModes = (providerInfo as any)?.authModes || [];
  // Dual-auth providers (e.g. xAI) declare oauth in authModes even when they
  // also appear under APIKEY_PROVIDERS for the key path.
  const isOAuth =
    !!OAUTH_PROVIDERS[providerId] ||
    !!FREE_PROVIDERS[providerId] ||
    authModes.includes("oauth");
  const supportsApiKeyAuth =
    !!APIKEY_PROVIDERS[providerId] ||
    !!FREE_TIER_PROVIDERS[providerId] ||
    !!WEB_COOKIE_PROVIDERS[providerId] ||
    authModes.includes("apikey") ||
    authModes.includes("cookie");
  const isFreeNoAuth = !!FREE_PROVIDERS[providerId]?.noAuth;
  const models = getModelsByProviderId(providerId);
  const providerAlias = getProviderAlias(providerId);
  
  const isOpenAICompatible = isOpenAICompatibleProvider(providerId);
  const isAnthropicCompatible = isAnthropicCompatibleProvider(providerId);
  const isCompatible = isOpenAICompatible || isAnthropicCompatible;
  const hasDualAuthModes = !isCompatible && isOAuth && supportsApiKeyAuth;
  const oauthConnectionLabel =
    providerId === "xai" ? "Grok Build OAuth" : "OAuth";
  const apiKeyConnectionLabel =
    providerId === "xai" ? "xAI API Key" : "API Key";
  const providerStorageAlias = isCompatible ? providerId : providerAlias;
  const providerDisplayAlias = isCompatible
    ? (providerNode?.prefix || providerId)
    : providerAlias;
  const thinkingConfig = AI_PROVIDERS[providerId]?.thinkingConfig || THINKING_CONFIG.extended;

  // Model-aware thinking levels (9router getThinkingLevels parity). Prefer
  // format/capability matrix; fall back to provider THINKING_CONFIG when no
  // reasoning models are known for this provider yet.
  const resolveThinkingSuffix = (modelId: string): string | null => {
    if (!thinkingMode || thinkingMode === "auto") return null;
    // Normalize legacy "off" → "none" for suffix copy.
    const mode = thinkingMode === "off" ? "none" : thinkingMode;
    const levels = getThinkingLevels(providerId, modelId);
    // Only append when this model supports the selected level (9router parity).
    return levels && levels.includes(mode as never) ? mode : null;
  };

  // Union of levels across this provider's reasoning models — drives the picker.
  // Include custom / free-tier models too (e.g. manually added gpt-5.6-sol → max).
  const providerThinkingLevels = (() => {
    const modelIds: string[] = [];
    for (const m of models) {
      const kind = (m as any)?.kind || m?.type;
      if (!kind || kind === "llm") modelIds.push(m.id);
    }
    for (const m of am.liveModels) modelIds.push(m.id);
    for (const entry of customModels) {
      if (entry.providerAlias !== providerStorageAlias) continue;
      if ((entry.kind || entry.type || "llm") !== "llm") continue;
      modelIds.push(entry.id);
    }
    const union = unionThinkingLevels(providerId, modelIds);
    if (union) return union;
    // Fall back to THINKING_CONFIG (always includes auto).
    const cfg = levelsFromThinkingConfig(thinkingConfig?.options);
    return cfg ? (["auto", ...cfg] as string[]) : null;
  })();
  
  const handleDisableModel = async (modelId: string) => {
    try {
      await am.disable([modelId]);
    } catch {
      notify.error("Failed to disable model");
    }
  };

  const handleEnableModel = async (modelId: string) => {
    try {
      await am.enable(modelId);
    } catch {
      notify.error("Failed to enable model");
    }
  };

  const handleDisableAll = (ids: string[]) => {
    if (!ids.length) return;
    setDisableAllTarget(ids);
  };

  const confirmDisableAll = async () => {
    const ids = disableAllTarget;
    if (!ids || !ids.length) return;
    try {
      await am.disable(ids);
      notify.success(`${translate("Disabled")} ${ids.length} ${translate("model(s)")}`);
    } catch (error) {
      console.log("Error disabling all models:", error);
      notify.error("Failed to disable models");
    } finally {
      setDisableAllTarget(null);
    }
  };

  const handleEnableAll = async () => {
    try {
      await am.enableAll();
    } catch {
      notify.error("Failed to enable models");
    }
  };

  // Define callbacks BEFORE the useEffect that uses them
  const fetchAliases = useCallback(async () => {
    try {
      const res = await fetch("/api/models/alias");
      const data = await res.json();
      if (res.ok) {
        setModelAliases(data.aliases || {});
      }
    } catch (error) {
      console.log("Error fetching aliases:", error);
    }
  }, []);

  const fetchCustomModels = useCallback(async () => {
    try {
      const res = await fetch("/api/models/custom", { cache: "no-store" });
      const data = await res.json();
      if (res.ok) {
        setCustomModels(data.models || []);
      }
    } catch (error) {
      console.log("Error fetching custom models:", error);
    }
  }, []);

  const fetchConnections = useCallback(async () => {
    try {
      const [connectionsRes, nodesRes, proxyPoolsRes, settingsRes] = await Promise.all([
        fetch("/api/providers", { cache: "no-store" }),
        fetch("/api/provider-nodes", { cache: "no-store" }),
        fetch("/api/proxy-pools?isActive=true", { cache: "no-store" }),
        fetch("/api/settings", { cache: "no-store" }),
      ]);
      // Only `.json()` a response that is actually JSON — a 401 comes back as
      // an HTML login page and would throw here, hiding the real status.
      const connectionsData = connectionsRes.ok
        ? await connectionsRes.json().catch(() => ({}))
        : null;
      const nodesData = nodesRes.ok
        ? await nodesRes.json().catch(() => ({}))
        : null;
      const proxyPoolsData = await proxyPoolsRes.json().catch(() => ({}));
      const settingsData = await fetchSettingsStrict();
      if (!connectionsRes.ok || !nodesRes.ok) {
        const worst = !connectionsRes.ok ? connectionsRes : nodesRes;
        throw new Error(describeFailure(worst, "load this provider"));
      }
      {
        const filtered = (connectionsData.connections || []).filter(c => c.provider === providerId);
        setConnections(filtered);
      }
      if (proxyPoolsRes.ok) {
        setProxyPools(proxyPoolsData.proxyPools || []);
      }
      // Load per-provider strategy override
      const override = (settingsData.providerStrategies || {})[providerId] || {};
      setProviderStrategy(override.fallbackStrategy || null);
      setProviderStickyLimit(override.stickyRoundRobinLimit != null ? String(override.stickyRoundRobinLimit) : "1");
      // Load per-provider thinking config
      const thinkingCfg = (settingsData.providerThinking || {})[providerId] || {};
      setThinkingMode(thinkingCfg.mode || "auto");
      // Load Claude/Codex auto-ping maps (settings.extra keys)
      const autoPingSettingsKey = AUTO_PING_SETTINGS_KEYS[providerId];
      const apCfg = autoPingSettingsKey ? (settingsData[autoPingSettingsKey] || {}) : {};
      setAutoPing({ enabled: apCfg.enabled === true, connections: apCfg.connections || {}, schedules: apCfg.schedules || {} });
      if (nodesRes.ok) {
        let node = (nodesData.nodes || []).find((entry) => entry.id === providerId) || null;

        // Newly created compatible nodes can be briefly unavailable on one worker.
        // Retry a few times before showing "Provider not found".
        if (!node && isCompatible) {
          for (let attempt = 0; attempt < 3; attempt += 1) {
            await new Promise((resolve) => setTimeout(resolve, 150));
            const retryRes = await fetch("/api/provider-nodes", { cache: "no-store" });
            if (!retryRes.ok) continue;
            const retryData = await retryRes.json();
            node = (retryData.nodes || []).find((entry) => entry.id === providerId) || null;
            if (node) break;
          }
        }

        setProviderNode(node);
      }
      setLoadError(null);
    } catch (error) {
      console.log("Error fetching connections:", error);
      setConnections([]);
      setLoadError(
        error instanceof Error
          ? error.message
          : "Failed to load this provider.",
      );
    } finally {
      setLoading(false);
    }
  }, [providerId, isCompatible]);

  const handleUpdateNode = async (formData) => {
    try {
      const res = await fetch(`/api/provider-nodes/${providerId}`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(formData),
      });
      if (!res.ok) {
        const err = await res.json().catch(() => ({}));
        notify.error(err.error || describeFailure(res, "update this node"));
        return;
      }
      const data = await res.json();
      setProviderNode(data.node);
      await fetchConnections();
      setShowEditNodeModal(false);
    } catch (error) {
      console.log("Error updating provider node:", error);
      notify.error("Failed to update this node.");
    }
  };

  const saveProviderStrategy = async (strategy, stickyLimit) => {
    try {
      const settingsRes = await fetch("/api/settings", { cache: "no-store" });
      const settingsData = await fetchSettingsStrict();
      const current = settingsData.providerStrategies || {};

      // Build override: null strategy means remove override, use global
      const override = {};
      if (strategy) override.fallbackStrategy = strategy;
      if (strategy === "round-robin" && stickyLimit !== "") {
        override.stickyRoundRobinLimit = Number(stickyLimit) || 3;
      }

      const updated = { ...current };
      if (Object.keys(override).length === 0) {
        delete updated[providerId];
      } else {
        updated[providerId] = override;
      }

      const res = await fetch("/api/settings", {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ providerStrategies: updated }),
      });
      if (!res.ok) {
        notify.error(describeFailure(res, "save routing strategy"));
        // Drop the optimistic flag so the control stops claiming a value the
        // server rejected.
        await fetchConnections();
        return;
      }
    } catch (error) {
      console.log("Error saving provider strategy:", error);
      notify.error("Failed to save routing strategy.");
      await fetchConnections();
    }
  };

  const handleRoundRobinToggle = (enabled) => {
    const strategy = enabled ? "round-robin" : null;
    const sticky = enabled ? (providerStickyLimit || "1") : providerStickyLimit;
    if (enabled && !providerStickyLimit) setProviderStickyLimit("1");
    setProviderStrategy(strategy);
    saveProviderStrategy(strategy, sticky);
  };

  const handleStickyLimitChange = (value) => {
    setProviderStickyLimit(value);
    saveProviderStrategy("round-robin", value);
  };

  const saveThinkingConfig = async (mode) => {
    try {
      const settingsRes = await fetch("/api/settings", { cache: "no-store" });
      const settingsData = await fetchSettingsStrict();
      const current = settingsData.providerThinking || {};
      const updated = { ...current };
      if (!mode || mode === "auto") {
        delete updated[providerId];
      } else {
        updated[providerId] = { mode };
      }
      const res = await fetch("/api/settings", {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ providerThinking: updated }),
      });
      if (!res.ok) {
        notify.error(describeFailure(res, "save thinking mode"));
        await fetchConnections();
        return;
      }
    } catch (error) {
      console.log("Error saving thinking config:", error);
      notify.error("Failed to save thinking mode.");
      await fetchConnections();
    }
  };

  const handleThinkingModeChange = (mode) => {
    setThinkingMode(mode);
    saveThinkingConfig(mode);
  };

  const saveAutoPing = async (next: { enabled: boolean; connections: Record<string, boolean>; schedules: Record<string, PingSchedule> }) => {
    const autoPingSettingsKey = AUTO_PING_SETTINGS_KEYS[providerId];
    if (!autoPingSettingsKey) return;
    setAutoPing(next);
    try {
      const res = await fetch("/api/settings", {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ [autoPingSettingsKey]: next }),
      });
      if (!res.ok) {
        notify.error(describeFailure(res, "save auto-ping setting"));
        await fetchConnections();
      }
    } catch (error) {
      console.log("Error saving auto-ping config:", error);
      notify.error("Failed to save auto-ping setting.");
      await fetchConnections();
    }
  };

  const handleSaveAutoPing = (connectionId: string, { reactive, schedule }: { reactive: boolean; schedule: PingSchedule }) => {
    saveAutoPing({
      ...autoPing,
      connections: { ...autoPing.connections, [connectionId]: reactive },
      schedules: { ...autoPing.schedules, [connectionId]: schedule },
    });
  };

  const openOAuthConnection = () => {
    setShowOAuthModal(true);
  };

  const triggerOAuthConnection = () => {
    if (providerId === "antigravity" && typeof window !== "undefined") {
      const confirmed = window.localStorage.getItem(AG_RISK_STORAGE_KEY) === "true";
      if (!confirmed) {
        setShowAgRiskModal(true);
        return;
      }
    }
    if (isOAuth) {
      openOAuthConnection();
      return;
    }
    setAddConnectionError("");
    setShowAddApiKeyModal(true);
  };

  const triggerApiKeyConnection = () => {
    setAddConnectionError("");
    setShowAddApiKeyModal(true);
  };

  const triggerAddConnection = () => {
    if (isOAuth) {
      triggerOAuthConnection();
      return;
    }
    triggerApiKeyConnection();
  };

  const handleAgRiskConfirm = () => {
    if (typeof window !== "undefined") {
      window.localStorage.setItem(AG_RISK_STORAGE_KEY, "true");
    }
    setShowAgRiskModal(false);
    openOAuthConnection();
  };

  const handleImportQoderModels = async () => {
    if (importingQoderModels) return;
    const activeConnection = connections.find((conn: any) => conn.isActive !== false);
    if (!activeConnection) {
      notify.error("Please add an active Qoder connection first");
      return;
    }

    setImportingQoderModels(true);
    try {
      const res = await fetch(`/api/providers/${activeConnection.id}/models`);
      const data = await res.json();
      if (!res.ok) {
        notify.error(data.error || "Failed to fetch models");
        return;
      }
      const fetched = data.models || [];
      if (fetched.length === 0) {
        notify.error("No models returned");
        return;
      }

      let importedCount = 0;
      for (const model of fetched) {
        const modelId = model.id || model.name;
        if (!modelId) continue;
        // Qoder model ID format may be "qoder/auto" or "auto"
        const cleanModelId = String(modelId).replace(/^qoder\//, "");
        const alreadyExists =
          customModels.some(
            (entry: any) =>
              entry.providerAlias === providerStorageAlias &&
              entry.id === cleanModelId &&
              (entry.kind || entry.type || "llm") === "llm",
          ) ||
          Object.values(modelAliases).includes(
            `${providerStorageAlias}/${cleanModelId}`,
          );
        if (alreadyExists) continue;
        // 9router parity: store under custom models, not aliases.
        await handleAddCustomModel(cleanModelId, "llm", providerStorageAlias);
        importedCount += 1;
      }

      if (importedCount === 0) {
        notify.success("All models already exist, no new models added");
      } else {
        notify.success(`${translate("Successfully added")} ${importedCount} ${translate("models")}`);
        await fetchCustomModels();
        if (typeof window !== "undefined") {
          window.dispatchEvent(new CustomEvent("customModelChanged"));
        }
      }
    } catch (error: any) {
      console.log("Error importing Qoder models:", error);
      notify.error(`${translate("Error fetching models")}: ${error?.message || translate("unknown")}`);
    } finally {
      setImportingQoderModels(false);
    }
  };

  // Fetch the live Cline /models catalog and add every model not yet present.
  // Cline and ClinePass share the same catalog endpoint (api.cline.bot/api/v1/models).
  const handleImportClineModels = async () => {
    if (importingClineModels) return;
    const activeConnection = connections.find((conn: any) => conn.isActive !== false);
    if (!activeConnection) {
      notify.error("Please add an active Cline connection first");
      return;
    }
    setImportingClineModels(true);
    try {
      const res = await fetch(`/api/providers/${activeConnection.id}/models`);
      const data = await res.json();
      if (!res.ok) {
        notify.error(data.error || "Failed to fetch models");
        return;
      }
      const fetched = data.models || [];
      if (fetched.length === 0) {
        notify.error("No models returned");
        return;
      }
      let importedCount = 0;
      for (const model of fetched) {
        const modelId = model.id || model.name;
        if (!modelId) continue;
        const alreadyExists =
          customModels.some(
            (entry: any) =>
              entry.providerAlias === providerStorageAlias &&
              entry.id === modelId &&
              (entry.kind || entry.type || "llm") === "llm",
          ) ||
          Object.values(modelAliases).includes(
            `${providerStorageAlias}/${modelId}`,
          );
        if (alreadyExists) continue;
        await handleAddCustomModel(modelId, "llm", providerStorageAlias);
        importedCount += 1;
      }
      if (importedCount === 0) {
        notify.success("All models already exist, no new models added");
      } else {
        notify.success(`${translate("Successfully added")} ${importedCount} ${translate("models")}`);
        await fetchCustomModels();
        if (typeof window !== "undefined") {
          window.dispatchEvent(new CustomEvent("customModelChanged"));
        }
      }
    } catch (error: any) {
      console.log("Error importing Cline models:", error);
      notify.error(`${translate("Error fetching models")}: ${error?.message || translate("unknown")}`);
    } finally {
      setImportingClineModels(false);
    }
  };

  const handleRunOneByOneTest = async () => {
    if (oneByOneRunning || connections.length === 0) return;

    const queuedState = Object.fromEntries(
      connections.map((connection: any) => [connection.id, { state: "queued", error: null }]),
    );

    stopOneByOneRef.current = false;
    setOneByOneRunning(true);
    setOneByOneStopping(false);
    setOneByOneCurrentConnectionId(null);
    setOneByOneResults(queuedState);
    setOneByOneSummary({ total: connections.length, completed: 0, passed: 0, failed: 0, stopped: false });

    let passed = 0;
    let failed = 0;

    try {
      for (let index = 0; index < connections.length; index += 1) {
        if (stopOneByOneRef.current) {
          setOneByOneSummary({
            total: connections.length,
            completed: index,
            passed,
            failed,
            stopped: true,
          });
          break;
        }

        const connection: any = connections[index];
        setOneByOneCurrentConnectionId(connection.id);
        setOneByOneResults((prev) => ({
          ...prev,
          [connection.id]: { state: "testing", error: null },
        }));

        try {
          const res = await fetch(`/api/providers/${connection.id}/test`, { method: "POST" });
          const data = await res.json();
          const valid = !!data.valid;

          if (valid) {
            passed += 1;
          } else {
            failed += 1;
          }

          setOneByOneResults((prev) => ({
            ...prev,
            [connection.id]: {
              state: valid ? "success" : "failed",
              error: valid ? null : (data.error || null),
            },
          }));
        } catch (error: any) {
          failed += 1;
          setOneByOneResults((prev) => ({
            ...prev,
            [connection.id]: {
              state: "failed",
              error: error?.message || "Test failed",
            },
          }));
        }

        setOneByOneSummary({
          total: connections.length,
          completed: index + 1,
          passed,
          failed,
          stopped: false,
        });

        if (index < connections.length - 1) {
          await sleep(ONE_BY_ONE_DELAY_MS);
        }
      }
    } finally {
      setOneByOneCurrentConnectionId(null);
      setOneByOneRunning(false);
      setOneByOneStopping(false);
      stopOneByOneRef.current = false;
      // Refresh connection statuses after tests
      fetchConnections();
    }
  };

  const handleStopOneByOneTest = () => {
    if (!oneByOneRunning) return;
    stopOneByOneRef.current = true;
    setOneByOneStopping(true);
  };

  useEffect(() => {
    fetchConnections();
    fetchAliases();
    fetchCustomModels();
  }, [fetchConnections, fetchAliases, fetchCustomModels]);

  // Fetch suggested models from provider's public API (if configured)
  useEffect(() => {
    const fetcher = (OAUTH_PROVIDERS[providerId] || APIKEY_PROVIDERS[providerId] || FREE_PROVIDERS[providerId] || FREE_TIER_PROVIDERS[providerId])?.modelsFetcher;
    if (!fetcher) return;
    fetchSuggestedModels(fetcher).then(setSuggestedModels);
  }, [providerId]);

  const handleSetAlias = async (modelId, alias, providerAliasOverride = providerAlias) => {
    const fullModel = `${providerAliasOverride}/${modelId}`;
    try {
      const res = await fetch("/api/models/alias", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ model: fullModel, alias }),
      });
      if (res.ok) {
        await fetchAliases();
        am.refresh();
        return true;
      }
      const data = await res.json().catch(() => ({}));
      notify.error(data.error || describeFailure(res, "set alias"));
      return false;
    } catch (error) {
      console.log("Error setting alias:", error);
      notify.error("Failed to set alias.");
      return false;
    }
  };

  const handleDeleteAlias = async (alias) => {
    try {
      const res = await fetch(`/api/models/alias?alias=${encodeURIComponent(alias)}`, {
        method: "DELETE",
      });
      if (res.ok) {
        await fetchAliases();
        am.refresh();
        return;
      }
      const data = await res.json().catch(() => ({}));
      notify.error(data.error || describeFailure(res, "delete alias"));
    } catch (error) {
      console.log("Error deleting alias:", error);
      notify.error("Failed to delete alias.");
    }
  };

  // Returns whether the model was actually saved. AddCustomModelModal keeps
  // the typed id and stays open on false — it used to close unconditionally,
  // because this callee never threw and a network failure produced no toast.
  const handleAddCustomModel = async (modelId, type = "llm", providerAliasOverride = providerStorageAlias, caps) => {
    try {
      const res = await fetch("/api/models/custom", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ providerAlias: providerAliasOverride, id: modelId, type, ...(caps ? { caps } : {}) }),
      });
      if (res.ok) {
        await fetchCustomModels();
        am.refresh();
        if (typeof window !== "undefined") window.dispatchEvent(new CustomEvent("customModelChanged"));
        return true;
      }
      const data = await res.json().catch(() => ({}));
      notify.error(data.error || describeFailure(res, "add custom model"));
      return false;
    } catch (error) {
      console.log("Error adding custom model:", error);
      notify.error("Failed to add custom model.");
      return false;
    }
  };

  const handleDeleteCustomModel = async (modelId, type = "llm", providerAliasOverride = providerStorageAlias) => {
    try {
      const params = new URLSearchParams({ providerAlias: providerAliasOverride, id: modelId, type });
      const res = await fetch(`/api/models/custom?${params}`, { method: "DELETE" });
      if (res.ok) {
        await fetchCustomModels();
        am.refresh();
        if (typeof window !== "undefined") window.dispatchEvent(new CustomEvent("customModelChanged"));
        return;
      }
      const data = await res.json().catch(() => ({}));
      notify.error(data.error || describeFailure(res, "delete custom model"));
    } catch (error) {
      console.log("Error deleting custom model:", error);
      notify.error("Failed to delete custom model.");
    }
  };

  const handleDelete = (connection) => {
    setDeleteConnTarget(connection);
  };

  const confirmDeleteConnection = async () => {
    const target = deleteConnTarget;
    if (!target) return;
    setDeletingConn(true);
    try {
      const res = await fetch(`/api/providers/${target.id}`, { method: "DELETE" });
      if (res.ok) {
        setConnections((prev) => prev.filter((c) => c.id !== target.id));
        notify.success("Connection deleted");
      } else {
        notify.error("Failed to delete connection");
      }
    } catch (error) {
      console.log("Error deleting connection:", error);
      notify.error("Failed to delete connection");
    } finally {
      setDeletingConn(false);
      setDeleteConnTarget(null);
    }
  };

  const handleOAuthSuccess = () => {
    fetchConnections();
    setShowOAuthModal(false);
  };

  const handleIFlowCookieSuccess = () => {
    fetchConnections();
    setShowIFlowCookieModal(false);
  };

  const handleSaveApiKey = async (formData) => {
    setAddConnectionError("");
    try {
      const res = await fetch("/api/providers", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider: providerId, ...formData }),
      });

      let data = null;
      try {
        data = await res.json();
      } catch {
        data = null;
      }

      if (res.ok) {
        await fetchConnections();
        setShowAddApiKeyModal(false);
        return;
      }

      setAddConnectionError(data?.error || "Failed to save connection");
    } catch (error) {
      console.log("Error saving connection:", error);
      setAddConnectionError("Failed to save connection");
    }
  };

  const handleUpdateConnection = async (formData) => {
    try {
      const res = await fetch(`/api/providers/${selectedConnection.id}`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(formData),
      });
      if (res.ok) {
        await fetchConnections();
        setShowEditModal(false);
        return;
      }
      const data = await res.json().catch(() => ({}));
      notify.error(data.error || describeFailure(res, "update connection"));
    } catch (error) {
      console.log("Error updating connection:", error);
      notify.error("Failed to update connection.");
    }
  };

  const handleUpdateConnectionStatus = async (id, isActive) => {
    try {
      const res = await fetch(`/api/providers/${id}`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ isActive }),
      });
      if (res.ok) {
        setConnections(prev => prev.map(c => c.id === id ? { ...c, isActive } : c));
        return;
      }
      notify.error(describeFailure(res, isActive ? "enable connection" : "disable connection"));
      // Re-sync rather than leave the toggle showing the rejected value.
      await fetchConnections();
    } catch (error) {
      console.log("Error updating connection status:", error);
      notify.error("Failed to change connection status.");
      await fetchConnections();
    }
  };

  const handleSwapPriority = async (index1, index2) => {
    // Optimistic update state
    const newConnections = [...connections];
    [newConnections[index1], newConnections[index2]] = [newConnections[index2], newConnections[index1]];
    setConnections(newConnections);

    try {
      // Promise.all only rejects on a thrown fetch; a 401/500 resolves fine, so
      // each response has to be checked or a rejected reorder reads as applied.
      const results = await Promise.all([
        fetch(`/api/providers/${newConnections[index1].id}`, {
          method: "PUT",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ priority: index1 }),
        }),
        fetch(`/api/providers/${newConnections[index2].id}`, {
          method: "PUT",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ priority: index2 }),
        }),
      ]);
      const failed = results.filter((r) => !r.ok);
      if (failed.length > 0) {
        notify.error(describeFailure(failed[0], "reorder connections"));
      }
    } catch (error) {
      console.log("Error swapping priority:", error);
      notify.error("Failed to reorder connections.");
    }
    // Always re-sync: the optimistic order and the server's order can disagree
    // after a partial failure.
    await fetchConnections();
  };

  const selectedConnections = connections.filter((conn) => selectedConnectionIds.includes(conn.id));
  const allSelected = connections.length > 0 && selectedConnectionIds.length === connections.length;

  const toggleSelectConnection = (connectionId) => {
    setSelectedConnectionIds((prev) => (
      prev.includes(connectionId)
        ? prev.filter((id) => id !== connectionId)
        : [...prev, connectionId]
    ));
  };

  const toggleSelectAllConnections = () => {
    if (allSelected) {
      setSelectedConnectionIds([]);
      return;
    }
    setSelectedConnectionIds(connections.map((conn) => conn.id));
  };

  const clearSelection = () => {
    setSelectedConnectionIds([]);
    setBulkProxyPoolId("__none__");
  };

  useEffect(() => {
    setSelectedConnectionIds((prev) => prev.filter((id) => connections.some((conn) => conn.id === id)));
  }, [connections]);

  const selectedProxySummary = (() => {
    if (selectedConnections.length === 0) return "";
    const poolIds = new Set(selectedConnections.map((conn) => conn.providerSpecificData?.proxyPoolId || "__none__"));
    if (poolIds.size === 1) {
      const onlyId = [...poolIds][0];
      if (onlyId === "__none__") return "All selected currently unbound";
      const pool = proxyPools.find((p) => p.id === onlyId);
      return `${translate("All selected currently bound to")} ${pool?.name || onlyId}`;
    }
    return "Selected connections have mixed proxy bindings";
  })();

  const openBulkProxyModal = () => {
    if (selectedConnections.length === 0) return;
    const uniquePoolIds = [...new Set(selectedConnections.map((conn) => conn.providerSpecificData?.proxyPoolId || "__none__"))];
    setBulkProxyPoolId(uniquePoolIds.length === 1 ? uniquePoolIds[0] : "__none__");
    setShowBulkProxyModal(true);
  };

  const closeBulkProxyModal = () => {
    if (bulkUpdatingProxy) return;
    setShowBulkProxyModal(false);
  };

  const applyProxyAssignments = async (assignments) => {
    setBulkUpdatingProxy(true);
    try {
      let failed = 0;
      let failedStatus: number | undefined;
      for (const { connectionId, proxyPoolId } of assignments) {
        try {
          const res = await fetch(`/api/providers/${connectionId}`, {
            method: "PUT",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ proxyPoolId }),
          });
          if (!res.ok) {
            failedStatus ??= res.status;
            failed += 1;
          }
        } catch (e) {
          console.log("Error applying proxy for", connectionId, e);
          failed += 1;
        }
      }
      if (failed > 0) {
        notify.error(
          `${failed} ${translate("of")} ${assignments.length} ${translate("binding(s)")} ${translate("failed")} — ${describeFailure({ status: failedStatus }, "apply proxy bindings")}`,
        );
      }
      await fetchConnections();
      // Only close on a clean run; a partial failure leaves the modal open with
      // the assignments still listed so the user can retry the failed rows.
      if (failed === 0) setShowBulkProxyModal(false);
    } finally {
      setBulkUpdatingProxy(false);
    }
  };

  const handleApplySinglePool = (proxyPoolId) => {
    const targets = connections.map((c) => ({ connectionId: c.id, proxyPoolId }));
    return applyProxyAssignments(targets);
  };

  const handleApplyOneToOne = () => {
    const activePools = proxyPools.filter((p) => p.isActive === true);
    if (activePools.length === 0) {
      notify.warning("No active proxy pools available.");
      return;
    }
    const targets = connections.map((c, i) => ({
      connectionId: c.id,
      proxyPoolId: activePools[i % activePools.length].id,
    }));
    return applyProxyAssignments(targets);
  };

  const handleBulkDelete = () => {
    if (selectedConnectionIds.length === 0) return;
    setBulkDeletePending(true);
  };

  const confirmBulkDelete = async () => {
    const idsToDelete = [...selectedConnectionIds];
    if (idsToDelete.length === 0) {
      setBulkDeletePending(false);
      return;
    }
    setBulkDeleting(true);
    const deletedIds = new Set<string>();
    const failedIds: string[] = [];
    let failedStatus: number | undefined;
    try {
      for (const id of idsToDelete) {
        try {
          const res = await fetch(`/api/providers/${id}`, { method: "DELETE" });
          if (res.ok) {
            deletedIds.add(id);
          } else {
            failedStatus ??= res.status;
            failedIds.push(id);
          }
        } catch (error) {
          console.log("Error deleting connection:", error);
          failedIds.push(id);
        }
      }
      // Drop only the rows the server actually deleted. The previous version
      // filtered by the full idsToDelete, so on a 401 every row vanished while
      // the toast admitted none had been deleted.
      setConnections((prev) => prev.filter((c) => !deletedIds.has(c.id)));
      setSelectedConnectionIds((prev) => prev.filter((id) => failedIds.includes(id)));
      if (failedIds.length > 0) {
        notify.error(
          `${translate("Deleted")} ${deletedIds.size} ${translate("connection(s)")}, ${failedIds.length} ${translate("failed")} — ${describeFailure({ status: failedStatus }, "delete connections")}`,
        );
      } else {
        notify.success(
          `${translate("Deleted")} ${deletedIds.size} ${translate(deletedIds.size > 1 ? "connections" : "connection")}`,
        );
      }
    } finally {
      // Re-sync from the server: a partial failure leaves the local list
      // guessing, and the count in the toast must match what is on screen.
      await fetchConnections();
      setBulkDeleting(false);
      setBulkDeletePending(false);
    }
  };

  const isSelected = (connectionId) => selectedConnectionIds.includes(connectionId);

  const connectionsList = (
    <div className="flex min-w-0 flex-col divide-y divide-black/[0.03] dark:divide-white/[0.03]">
      {connections
        .map((conn, index) => (
          <div key={conn.id} className="flex min-w-0 items-stretch">
            <label className="flex shrink-0 items-center px-2">
              <input
                type="checkbox"
                checked={isSelected(conn.id)}
                onChange={() => toggleSelectConnection(conn.id)}
                className="h-3.5 w-3.5 rounded border-gray-300 text-primary focus:ring-primary"
                aria-label={translate("Select connection {0}", conn.name || conn.id)}
              />
            </label>
            <div className="flex-1 min-w-0">
              <ConnectionRow
                connection={conn}
                proxyPools={proxyPools}
                isOAuth={isOAuth}
                isFirst={index === 0}
                isLast={index === connections.length - 1}
                onMoveUp={() => handleSwapPriority(index, index - 1)}
                onMoveDown={() => handleSwapPriority(index, index + 1)}
                onToggleActive={(isActive) => handleUpdateConnectionStatus(conn.id, isActive)}
                autoPing={AUTO_PING_SETTINGS_KEYS[providerId] && conn.authType === "oauth" ? {
                  isActive: autoPing.connections[conn.id] === true || autoPing.schedules?.[conn.id]?.enabled === true,
                  reactiveOn: autoPing.connections[conn.id] === true,
                  scheduleOn: autoPing.schedules?.[conn.id]?.enabled === true,
                  scheduleSummary: getScheduleSlotLabels(autoPing.schedules?.[conn.id]).join(" / "),
                  provider: providerId,
                  onConfigure: () => setScheduleConnection(conn),
                } : null}
                oneByOneStatus={oneByOneResults[conn.id] || null}
                onUpdateProxy={async (proxyPoolId) => {
                  try {
                    const res = await fetch(`/api/providers/${conn.id}`, {
                      method: "PUT",
                      headers: { "Content-Type": "application/json" },
                      body: JSON.stringify({ proxyPoolId: proxyPoolId || null }),
                    });
                    if (res.ok) {
                      setConnections(prev => prev.map(c =>
                        c.id === conn.id
                          ? { ...c, providerSpecificData: { ...c.providerSpecificData, proxyPoolId: proxyPoolId || null } }
                          : c
                      ));
                      return;
                    }
                    notify.error(describeFailure(res, "update proxy binding"));
                  } catch (error) {
                    console.log("Error updating proxy:", error);
                    notify.error("Failed to update proxy binding.");
                  }
                  // The row was not changed server-side; re-read so the binding
                  // shown matches the one in effect.
                  await fetchConnections();
                }}
                onEdit={() => {
                  setSelectedConnection(conn);
                  setShowEditModal(true);
                }}
                onDelete={() => handleDelete(conn)}
              />
            </div>
          </div>
        ))}
    </div>
  );

  const activePools = proxyPools.filter((p) => p.isActive === true);

  const bulkActionModal = (
    <Modal
      isOpen={showBulkProxyModal}
      onClose={closeBulkProxyModal}
      title={`${translate("Apply Proxy")} (${connections.length} ${translate("connections")})`}
    >
      <div className="flex flex-col gap-3">
        <div className="flex flex-col">
          <button
            onClick={handleApplyOneToOne}
            disabled={bulkUpdatingProxy || activePools.length === 0}
            className="flex items-center gap-2 rounded-lg px-3 py-2 text-left transition-colors hover:bg-black/[0.04] dark:hover:bg-white/[0.04] disabled:cursor-not-allowed disabled:opacity-50"
          >
            <span aria-hidden="true" className="material-symbols-outlined text-text-muted text-[18px]">sync_alt</span>
            <span className="text-sm text-text-main">One-to-one (rotate)</span>
          </button>
          <button
            onClick={() => handleApplySinglePool(null)}
            disabled={bulkUpdatingProxy}
            className="flex items-center gap-2 rounded-lg px-3 py-2 text-left transition-colors hover:bg-black/[0.04] dark:hover:bg-white/[0.04] disabled:cursor-not-allowed disabled:opacity-50"
          >
            <span aria-hidden="true" className="material-symbols-outlined text-text-muted text-[18px]">link_off</span>
            <span className="text-sm text-text-main">None (unbind all)</span>
          </button>
          {proxyPools.map((pool) => (
            <button
              key={pool.id}
              onClick={() => handleApplySinglePool(pool.id)}
              disabled={bulkUpdatingProxy || pool.isActive !== true}
              className="flex items-center gap-2 rounded-lg px-3 py-2 text-left transition-colors hover:bg-black/[0.04] dark:hover:bg-white/[0.04] disabled:cursor-not-allowed disabled:opacity-50"
            >
              <span aria-hidden="true" className="material-symbols-outlined text-text-muted text-[18px]">lan</span>
              <span className="truncate text-sm text-text-main">{pool.name}</span>
              {pool.isActive !== true && (
                <span className="text-[10px] text-text-muted">(inactive)</span>
              )}
            </button>
          ))}
        </div>

        {bulkUpdatingProxy && <p className="text-xs text-text-muted">Applying...</p>}

        <Button onClick={closeBulkProxyModal} variant="ghost" fullWidth disabled={bulkUpdatingProxy}>
          Cancel
        </Button>
      </div>
    </Modal>
  );

  const handleTestModel = async (modelId) => {
    setTestingModelIds((prev) => new Set(prev).add(modelId));
    try {
      const res = await fetch("/api/models/test", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ model: `${providerStorageAlias}/${modelId}` }),
      });
      const data = await res.json();
      setModelTestResults((prev) => ({ ...prev, [modelId]: data.ok ? "ok" : "error" }));
      setModelsTestError(data.ok ? "" : (data.error || "Model not reachable"));
    } catch {
      setModelTestResults((prev) => ({ ...prev, [modelId]: "error" }));
      setModelsTestError("Network error");
    } finally {
      setTestingModelIds((prev) => {
        const next = new Set(prev);
        next.delete(modelId);
        return next;
      });
    }
  };

  const renderModelsSection = () => {
    if (isCompatible) {
      return (
        <CompatibleModelsSection
          providerStorageAlias={providerStorageAlias}
          providerDisplayAlias={providerDisplayAlias}
          modelAliases={modelAliases}
          customModels={customModels}
          copied={copied}
          onCopy={copy}
          onSetAlias={handleSetAlias}
          onDeleteAlias={handleDeleteAlias}
          onAddCustomModel={(modelId) => handleAddCustomModel(modelId, "llm", providerStorageAlias)}
          onDeleteCustomModel={(modelId) => handleDeleteCustomModel(modelId, "llm", providerStorageAlias)}
          connections={connections}
          isAnthropic={isAnthropicCompatible}
        />
      );
    }
    // Single source of truth: catalog + live + custom, merged by the hook.
    // These two lists reconstruct `am.enabledRows` exactly, which is the set
    // ModelSelectModal renders — that is what keeps the two surfaces mirrored.
    const customModelRows = am.enabledCustomRows;
    const displayModels = am.enabledCoreRows;
    const disabledDisplayModels = am.disabledRows;

    return (
      <div className="flex flex-wrap gap-3">
        {/* Custom models first */}
        {customModelRows.map((model) => (
          <ModelRow
            key={`${model.source}-${model.fullModel}`}
            model={{ id: model.id, name: model.name }}
            fullModel={`${providerDisplayAlias}/${model.id}`}
            alias={model.alias}
            copied={copied}
            onCopy={copy}
            onSetAlias={() => {}}
            onDeleteAlias={() => {
              if (model.source === "custom") {
                handleDeleteCustomModel(model.id, "llm", providerStorageAlias);
              } else {
                handleDeleteAlias(model.alias);
              }
            }}
            testStatus={modelTestResults[model.id]}
            onTest={connections.length > 0 || isFreeNoAuth ? () => handleTestModel(model.id) : undefined}
            isTesting={testingModelIds.has(model.id)}
            isCustom
            isFree={false}
            caps={getCaps(`${providerId}/${model.id}`)}
            thinkingSuffix={resolveThinkingSuffix(model.id)}
            isFavorite={am.isFavorite(model.id)}
            onToggleFavorite={() => am.toggleFavorite(model.id)}
            onDisable={() => handleDisableModel(model.id)}
          />
        ))}

        {displayModels.map((model) => {
          const fullModel = `${providerStorageAlias}/${model.id}`;
          const oldFormatModel = `${providerId}/${model.id}`;
          const existingAlias = Object.entries(modelAliases).find(
            ([, m]) => m === fullModel || m === oldFormatModel
          )?.[0];
          return (
            <ModelRow
              key={model.id}
              model={model}
              fullModel={`${providerDisplayAlias}/${model.id}`}
              alias={existingAlias}
              copied={copied}
              onCopy={copy}
              onSetAlias={(alias) => handleSetAlias(model.id, alias, providerStorageAlias)}
              onDeleteAlias={() => handleDeleteAlias(existingAlias)}
              testStatus={modelTestResults[model.id]}
              onTest={connections.length > 0 || isFreeNoAuth ? () => handleTestModel(model.id) : undefined}
              isTesting={testingModelIds.has(model.id)}
              isFree={model.isFree}
              onDisable={() => handleDisableModel(model.id)}
              caps={getCaps(`${providerId}/${model.id}`)}
              thinkingSuffix={resolveThinkingSuffix(model.id)}
              isFavorite={am.isFavorite(model.id)}
              onToggleFavorite={() => am.toggleFavorite(model.id)}
            />
          );
        })}

        {/* Add model button — inline, same style as model chips */}
        <button
          onClick={() => setShowAddCustomModel(true)}
          className="flex w-full items-center justify-center gap-1.5 rounded-lg border border-dashed border-primary/40 px-3 py-2 text-xs text-primary transition-colors hover:border-primary hover:bg-primary/5 sm:w-auto"
        >
          <span aria-hidden="true" className="material-symbols-outlined text-sm">add</span>
          Add Model
        </button>


        {/* Import Qoder models button — only show for qoder provider */}
        {providerId === "qoder" && connections.some((conn: any) => conn.isActive !== false) && (
          <button
            onClick={handleImportQoderModels}
            disabled={importingQoderModels}
            className="flex w-full items-center justify-center gap-1.5 rounded-lg border border-dashed border-blue-500/40 px-3 py-2 text-xs text-blue-700 dark:text-blue-400 transition-colors hover:border-blue-500 hover:bg-blue-500/5 sm:w-auto disabled:opacity-50 disabled:cursor-not-allowed"
          >
            <span aria-hidden="true" className="material-symbols-outlined text-sm" style={importingQoderModels ? { animation: "spin 1s linear infinite" } : undefined}>
              {importingQoderModels ? "progress_activity" : "download"}
            </span>
            {importingQoderModels ? "Fetching..." : "Fetch Qoder Models"}
          </button>
        )}

        {/* Import Cline /models catalog button — only show for cline and clinepass providers */}
        {(providerId === "cline" || providerId === "clinepass") && connections.some((conn: any) => conn.isActive !== false) && (
          <button
            onClick={handleImportClineModels}
            disabled={importingClineModels}
            className="flex w-full items-center justify-center gap-1.5 rounded-lg border border-dashed border-blue-500/40 px-3 py-2 text-xs text-blue-700 dark:text-blue-400 transition-colors hover:border-blue-500 hover:bg-blue-500/5 sm:w-auto disabled:opacity-50 disabled:cursor-not-allowed"
          >
            <span aria-hidden="true" className="material-symbols-outlined text-sm" style={importingClineModels ? { animation: "spin 1s linear infinite" } : undefined}>
              {importingClineModels ? "progress_activity" : "download"}
            </span>
            {importingClineModels ? "Fetching..." : "Import from /models"}
          </button>
        )}

        {/* Suggested models from provider API — show only models not yet added */}
        {suggestedModels.length > 0 && (() => {
          const addedFullModels = new Set([
            ...Object.values(modelAliases),
            ...customModelRows.map((model) => model.fullModel),
          ]);
          const hardcodedIds = new Set(models.map((m) => m.id));
          const notAdded = suggestedModels.filter(
            (m) => !addedFullModels.has(`${providerStorageAlias}/${m.id}`) && !hardcodedIds.has(m.id)
          );
          if (notAdded.length === 0) return null;
          return (
            <div className="w-full mt-2">
              <p className="text-xs text-text-muted mb-2">Suggested free models (≥200k context):</p>
              <div className="flex flex-wrap gap-2">
                {notAdded.map((m) => (
                  <button
                    key={m.id}
                    onClick={async () => {
                      await handleAddCustomModel(m.id, "llm", providerStorageAlias);
                    }}
                    className="flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-black/10 dark:border-white/10 text-xs text-text-muted hover:text-primary hover:border-primary/40 hover:bg-primary/5 transition-colors"
                    title={translate("{0} · {1}k ctx", m.name, (m.contextLength / 1000).toFixed(0))}
                  >
                    <span aria-hidden="true" className="material-symbols-outlined text-[13px]">add</span>
                    {m.id.split("/").pop()}
                  </button>
                ))}
              </div>
            </div>
          );
        })()}

        {/* Disabled models — restorable */}
        {disabledDisplayModels.length > 0 && (
          <div className="w-full mt-2">
            <p className="text-xs text-text-muted mb-2">Disabled models ({disabledDisplayModels.length}):</p>
            <div className="flex flex-wrap gap-2">
              {disabledDisplayModels.map((m) => (
                <button
                  key={m.id}
                  onClick={() => handleEnableModel(m.id)}
                  className="flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-dashed border-black/10 dark:border-white/10 text-xs text-text-muted hover:text-primary hover:border-primary/40 hover:bg-primary/5 transition-colors"
                  title="Restore model"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[13px]">add</span>
                  {m.id}
                </button>
              ))}
            </div>
          </div>
        )}
      </div>
    );
  };

  if (loading) {
    return (
      <div className="flex flex-col gap-8">
        <CardSkeleton />
        <CardSkeleton />
      </div>
    );
}

  // Must precede the `!providerInfo` branch: on a failed fetch providerNode
  // stays null, so a compatible provider would otherwise report "Provider not
  // found" — and a catalog provider would offer a working Add-Connection CTA
  // on top of data that never loaded.
  if (loadError) {
    return (
      <div
        role="alert"
        className="flex flex-col items-center gap-3 border border-red-500/40 bg-red-500/5 rounded-xl py-12"
      >
        <span aria-hidden="true" className="material-symbols-outlined text-[32px] text-red-700 dark:text-red-400">
          cloud_off
        </span>
        <p className="text-sm text-red-700 dark:text-red-400 text-center px-4">
          {loadError}
        </p>
        <p className="text-xs text-text-muted text-center px-4 max-w-md">
          This provider&apos;s data is hidden until it loads, so nothing is
          missing from your account.
        </p>
        <a href="/dashboard/providers" className="text-sm text-primary hover:underline">
          Back to Providers
        </a>
      </div>
    );
  }

  if (!providerInfo) {
    return (
      <div className="text-center py-20">
        <p className="text-text-muted">Provider not found</p>
        <a href="/dashboard/providers" className="text-primary mt-4 inline-block">
          Back to Providers
        </a>
      </div>
    );
  }

  // Determine icon path: OpenAI Compatible providers use specialized icons
  const getHeaderIconPath = () => {
    if (isOpenAICompatible && providerInfo.apiType) {
      return providerInfo.apiType === "responses" ? "/providers/oai-r.png" : "/providers/oai-cc.png";
    }
    if (isAnthropicCompatible) {
      return "/providers/anthropic-m.png";
    }
    return `/providers/${providerInfo.id}.png`;
  };

  return (
    <div className="flex min-w-0 flex-col gap-6 px-1 sm:gap-8 sm:px-0">
      {/* Header */}
      <div className="min-w-0">
        <a
          href="/dashboard/providers"
          className="inline-flex items-center gap-1 text-sm text-text-muted hover:text-primary transition-colors mb-4"
        >
          <span aria-hidden="true" className="material-symbols-outlined text-lg">arrow_back</span>
          Back to Providers
        </a>
        <div className="flex min-w-0 items-center gap-3 sm:gap-4">
          <div
            className="flex size-12 shrink-0 items-center justify-center rounded-lg"
            style={{ backgroundColor: `${providerInfo.color}15` }}
          >
            {headerImgError ? (
              <span className="text-sm font-bold" style={{ color: providerInfo.color }}>
                {providerInfo.textIcon || providerInfo.id.slice(0, 2).toUpperCase()}
              </span>
            ) : (
              <img
                src={getHeaderIconPath()}
                alt={providerInfo.name}
                width={48}
                height={48}
                className="max-h-12 max-w-12 rounded-lg object-contain"
                sizes="48px"
                onError={() => setHeaderImgError(true)}
              />
            )}
          </div>
          <div className="min-w-0">
            <div className="flex items-center gap-3 flex-wrap">
              <h1 className="truncate text-2xl font-semibold tracking-tight sm:text-3xl">{providerInfo.name}</h1>
              {(providerInfo.notice?.apiKeyUrl || providerInfo.notice?.signupUrl || providerInfo.website) && (
                <a
                  href={providerInfo.notice?.apiKeyUrl || providerInfo.notice?.signupUrl || providerInfo.website}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="text-xs text-primary hover:underline inline-flex items-center gap-1"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-sm">open_in_new</span>
                  {providerInfo.notice?.apiKeyUrl ? "Get API Key" : "Sign up / Learn more"}
                </a>
              )}
            </div>
            <p className="text-text-muted">
              {connections.length} connection{connections.length === 1 ? "" : "s"}
            </p>
            <div className="mt-2">
              <SimulationModeToggle
                providerId={providerId}
                connectionId={connections.find((conn: any) => conn.isActive !== false)?.id || connections[0]?.id || null}
                onChanged={() => fetchConnections()}
              />
            </div>
          </div>
        </div>
      </div>

      {providerInfo.deprecated && (
        <div className="flex items-center gap-2 px-3 py-2 rounded-lg bg-yellow-500/10 border border-yellow-500/30">
          <span aria-hidden="true" className="material-symbols-outlined text-[16px] text-yellow-800 dark:text-yellow-400 mt-0.5 shrink-0">warning</span>
          <p className="text-xs text-red-700 dark:text-yellow-400 leading-relaxed">{providerInfo.deprecationNotice}</p>
        </div>
      )}

      {providerInfo.notice?.text && !providerInfo.deprecated && (
        <div className="flex flex-col gap-2 rounded-lg border border-blue-500/30 bg-blue-500/10 px-3 py-2 sm:flex-row sm:items-center">
          <span aria-hidden="true" className="material-symbols-outlined text-[16px] text-blue-700 dark:text-blue-400 shrink-0">info</span>
          <p className="min-w-0 flex-1 text-xs leading-relaxed text-blue-700 dark:text-blue-400">{providerInfo.notice.text}</p>
          {providerInfo.notice.apiKeyUrl && (
            <a
              href={providerInfo.notice.apiKeyUrl}
              target="_blank"
              rel="noopener noreferrer"
              className="inline-flex justify-center rounded bg-blue-700 px-2 py-1 text-xs font-medium text-white transition-colors hover:bg-blue-800 sm:py-0.5"
            >
              Get API Key →
            </a>
          )}
        </div>
      )}

      {AI_PROVIDERS[providerId]?.freeTierInfo && (
        <FreeTierLimits info={AI_PROVIDERS[providerId].freeTierInfo} />
      )}

      {isCompatible && providerNode && (
        <Card>
          <div className="mb-4 flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
            <div className="min-w-0">
              <h2 className="text-lg font-semibold">{isAnthropicCompatible ? "Anthropic Compatible Details" : "OpenAI Compatible Details"}</h2>
              <p className="break-all text-sm text-text-muted">
                {isAnthropicCompatible ? "Messages API" : (providerNode.apiType === "responses" ? "Responses API" : "Chat Completions")} · {(providerNode.baseUrl || "").replace(/\/$/, "")}/
                {isAnthropicCompatible ? "messages" : (providerNode.apiType === "responses" ? "responses" : "chat/completions")}
              </p>
            </div>
            <div className="grid grid-cols-1 gap-2 sm:flex sm:items-center">
              <Button
                size="sm"
                icon="add"
                onClick={() => {
                  setAddConnectionError("");
                  setShowAddApiKeyModal(true);
                }}
                disabled={connections.length > 0}
                className="w-full sm:w-auto"
              >
                Add API Key
              </Button>
              <Button
                size="sm"
                variant="secondary"
                icon="edit"
                onClick={() => setShowEditNodeModal(true)}
                className="w-full sm:w-auto"
              >
                Edit
              </Button>
              <Button
                size="sm"
                variant="secondary"
                icon="delete"
                onClick={() => setDeleteNodeTarget({
                  name: providerInfo?.name || providerId,
                  type: isAnthropicCompatible ? "Anthropic" : "OpenAI",
                })}
                className="w-full sm:w-auto"
              >
                Delete
              </Button>
            </div>
          </div>
          {connections.length > 0 && (
            <p className="text-sm text-text-muted">
              Only one connection is allowed per compatible node. Add another node if you need more connections.
            </p>
          )}
        </Card>
      )}

      {/* Per-provider custom header overrides (9router CustomConfigCard) */}
      <CustomHeadersCard providerId={providerId} />

      {/* Connections */}
      {isFreeNoAuth ? (
        <NoAuthProxyCard providerId={providerId} />
      ) : (
        <Card>
          <div className="mb-4 flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
            <h2 className="text-lg font-semibold">Connections</h2>
            <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:gap-4">
              {connections.length > 0 && proxyPools.length > 0 && (
                <Button
                  size="sm"
                  variant="secondary"
                  icon="lan"
                  onClick={() => setShowBulkProxyModal(true)}
                >
                  Apply Proxy
                </Button>
              )}
              {connections.length > 0 && (
                <>
                  {selectedConnectionIds.length > 0 && (
                    <Button
                      size="sm"
                      variant="danger"
                      icon="delete"
                      onClick={handleBulkDelete}
                    >
                      Delete Selected ({selectedConnectionIds.length})
                    </Button>
                  )}
                  <Button
                    size="sm"
                    variant="secondary"
                    icon="sync"
                    onClick={handleRunOneByOneTest}
                    disabled={oneByOneRunning}
                  >
                    {oneByOneRunning ? "Testing Connection One-by-One..." : "Test Connection One-by-One"}
                  </Button>
                  {oneByOneRunning && (
                    <Button
                      size="sm"
                      variant="ghost"
                      icon="stop"
                      onClick={handleStopOneByOneTest}
                      disabled={oneByOneStopping}
                    >
                      {oneByOneStopping ? "Stopping..." : "Stop"}
                    </Button>
                  )}
                </>
              )}
              {/* Thinking config */}
              {providerThinkingLevels && (
                <div className="flex items-center gap-2">
                  <span className="text-xs text-text-muted font-medium">Thinking</span>
                  <select aria-label="Thinking mode"
                    value={thinkingMode}
                    onChange={(e) => handleThinkingModeChange(e.target.value)}
                    title="Appends (level) suffix to copied model names"
                    className="text-xs px-2 py-1 border border-border rounded-md bg-background focus:outline-none focus:border-primary"
                  >
                    {providerThinkingLevels.map((opt) => (
                      <option key={opt} value={opt}>
                        {opt === "auto" ? "Auto" : opt.charAt(0).toUpperCase() + opt.slice(1)}
                      </option>
                    ))}
                  </select>
                </div>
              )}
              {/* Round Robin toggle */}
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-xs text-text-muted font-medium">Round Robin</span>
                <Toggle
                  checked={providerStrategy === "round-robin"}
                  onChange={handleRoundRobinToggle}
                />
                {providerStrategy === "round-robin" && (
                  <div className="flex items-center gap-1.5">
                    <span className="text-xs text-text-muted">Sticky:</span>
                    <input
                      type="number"
                      min={1}
                      value={providerStickyLimit}
                      onChange={(e) => handleStickyLimitChange(e.target.value)}
                      placeholder="1"
                      className="w-14 px-2 py-1 text-xs border border-border rounded-md bg-background focus:outline-none focus:border-primary"
                    />
                  </div>
                )}
              </div>
            </div>
          </div>

          {connections.length === 0 ? (
            <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
              <div className="flex items-center gap-3">
                <div className="inline-flex items-center justify-center w-9 h-9 rounded-full bg-primary/10 text-primary shrink-0">
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">{isOAuth ? "lock" : "key"}</span>
                </div>
                <div className="min-w-0">
                  <p className="text-sm text-text-muted">No connections yet</p>
                  {hasDualAuthModes && (
                    <p className="text-xs text-text-muted">
                      Choose {oauthConnectionLabel} or {apiKeyConnectionLabel}.
                    </p>
                  )}
                </div>
              </div>
              <div className="flex gap-2">
                {hasDualAuthModes ? (
                  <>
                    <Button size="sm" icon="lock" variant="secondary" onClick={triggerOAuthConnection}>
                      {oauthConnectionLabel}
                    </Button>
                    <Button size="sm" icon="key" onClick={triggerApiKeyConnection}>
                      {apiKeyConnectionLabel}
                    </Button>
                  </>
                ) : (
                  <>
                    {!isCompatible && WEB_LOGIN_PROVIDERS.has(providerId) && (
                      <WebLoginButton providerId={providerId} onConnected={fetchConnections} />
                    )}
                    {!isCompatible && providerId === "iflow" && (
                      <Button size="sm" icon="cookie" variant="secondary" onClick={() => setShowIFlowCookieModal(true)}>
                        Cookie
                      </Button>
                    )}
                    {!isCompatible && MCODE_LEASE_PROVIDERS.has(providerId) && (
                      <MinimaxLeaseButton providerId={providerId} onConnected={fetchConnections} />
                    )}
                    {!isCompatible && providerId === "codex" && (
                      <Button size="sm" icon="playlist_add" variant="secondary" onClick={() => setShowBulkImportCodex(true)}>
                        Bulk Add
                      </Button>
                    )}
                    {providerId === "grok-cli" && (
                      <Button size="sm" icon="playlist_add" variant="secondary" onClick={() => setShowBulkImportGrokCli(true)}>
                        Bulk Add
                      </Button>
                    )}
                    <Button
                      size="sm"
                      icon="add"
                      onClick={triggerAddConnection}
                    >
                      {isCompatible ? "Add API Key" : (providerId === "iflow" ? "OAuth" : "Add Connection")}
                    </Button>
                  </>
                )}
              </div>
            </div>
          ) : (
            <>
              {oneByOneSummary && (
                <div className="mb-4 rounded-lg border border-black/10 bg-black/[0.02] px-3 py-2 text-xs text-text-muted dark:border-white/10 dark:bg-white/[0.03]">
                  <div className="flex flex-wrap items-center gap-3">
                    <span>Total: {oneByOneSummary.total}</span>
                    <span>Completed: {oneByOneSummary.completed}</span>
                    <span>Passed: {oneByOneSummary.passed}</span>
                    <span>Failed: {oneByOneSummary.failed}</span>
                    {oneByOneSummary.stopped && (
                      <span className="text-amber-800 dark:text-amber-400">Stopped</span>
                    )}
                    {oneByOneRunning && oneByOneCurrentConnectionId && (
                      <span>Running: {(connections.find((conn: any) => conn.id === oneByOneCurrentConnectionId) as any)?.name || oneByOneCurrentConnectionId}</span>
                    )}
                  </div>
                </div>
              )}
              {connections.length > 0 && (
                <div className="mb-3 flex items-center gap-2 border-b border-black/[0.03] pb-2 dark:border-white/[0.03]">
                  <label className="flex cursor-pointer items-center gap-1.5 text-xs text-text-muted hover:text-primary">
                    <input
                      type="checkbox"
                      checked={allSelected}
                      onChange={toggleSelectAllConnections}
                      className="h-3.5 w-3.5 rounded border-gray-300 text-primary focus:ring-primary"
                    />
                    Select All
                  </label>
                </div>
              )}
              {connectionsList}
              {!isCompatible && (
                <div className="mt-4 grid grid-cols-1 gap-2 sm:flex">
                  {hasDualAuthModes ? (
                    <>
                      <Button
                        size="sm"
                        icon="lock"
                        variant="secondary"
                        onClick={triggerOAuthConnection}
                        className="w-full sm:w-auto"
                      >
                        {oauthConnectionLabel}
                      </Button>
                      <Button
                        size="sm"
                        icon="key"
                        onClick={triggerApiKeyConnection}
                        className="w-full sm:w-auto"
                      >
                        {apiKeyConnectionLabel}
                      </Button>
                    </>
                  ) : (
                    <>
                      {WEB_LOGIN_PROVIDERS.has(providerId) && (
                        <WebLoginButton providerId={providerId} onConnected={fetchConnections} />
                      )}
                      {providerId === "iflow" && (
                        <Button
                          size="sm"
                          icon="cookie"
                          variant="secondary"
                          onClick={() => setShowIFlowCookieModal(true)}
                          title="Add connection using browser cookie"
                          className="w-full sm:w-auto"
                        >
                          Cookie
                        </Button>
                      )}
                      {MCODE_LEASE_PROVIDERS.has(providerId) && (
                        <MinimaxLeaseButton
                          providerId={providerId}
                          onConnected={fetchConnections}
                          size="sm"
                        />
                      )}
                      {providerId === "codex" && (
                        <Button
                          size="sm"
                          icon="playlist_add"
                          variant="secondary"
                          onClick={() => setShowBulkImportCodex(true)}
                          title="Bulk import codex accounts from JSON"
                          className="w-full sm:w-auto"
                        >
                          Bulk Add
                        </Button>
                      )}
                      {providerId === "grok-cli" && (
                        <Button
                          size="sm"
                          icon="playlist_add"
                          variant="secondary"
                          onClick={() => setShowBulkImportGrokCli(true)}
                          title="Bulk import Grok CLI accounts from JSON"
                          className="w-full sm:w-auto"
                        >
                          Bulk Add
                        </Button>
                      )}
                      <Button
                        size="sm"
                        icon="add"
                        onClick={triggerAddConnection}
                        className="w-full sm:w-auto"
                      >
                        Add
                      </Button>
                    </>
                  )}
                </div>
              )}
            </>
          )}
        </Card>
      )}

      {/* Models */}
      <Card>
        <div className="mb-4 flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
          <div className="flex items-center gap-3">
            <h2 className="text-lg font-semibold">
              {"Available Models"}
            </h2>
            {providerThinkingLevels && (
              <select aria-label="Thinking mode"
                value={thinkingMode}
                onChange={(e) => handleThinkingModeChange(e.target.value)}
                title="Appends (level) suffix to copied model names"
                className="rounded-md border border-border bg-background px-2 py-1 text-xs focus:border-primary focus:outline-none"
              >
                {providerThinkingLevels.map((opt) => (
                  <option key={opt} value={opt}>
                    {opt === "auto"
                      ? "Thinking: Auto"
                      : `${translate("Thinking")}: ${opt.charAt(0).toUpperCase() + opt.slice(1)}`}
                  </option>
                ))}
              </select>
            )}
          </div>
          {!isCompatible && (() => {
            const hasFreeModels = am.allRows.some((r) => r.isFree);
            const activeIds = am.enabledRows.map((r) => r.id);
            return (
              <div className="flex flex-wrap items-center gap-2">
                {hasFreeModels && (
                  <button
                    type="button"
                    onClick={() => am.setFreeOnly(!am.freeOnly)}
                    className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs font-medium transition-colors ${
                      am.freeOnly
                        ? "border-primary bg-primary/10 text-primary"
                        : "border-border bg-surface text-text-muted hover:border-primary/50 hover:text-primary"
                    }`}
                    title="Show only free models"
                  >
                    <span aria-hidden="true" className="material-symbols-outlined text-[13px]">sell</span>
                    Free only
                  </button>
                )}
                {am.disabledRows.length > 0 && (
                  <Button size="sm" variant="secondary" icon="restart_alt" onClick={handleEnableAll}>
                    Active All
                  </Button>
                )}
                {activeIds.length > 0 && (
                  <Button size="sm" variant="secondary" icon="block" onClick={() => handleDisableAll(activeIds)}>
                    Disable All
                  </Button>
                )}
              </div>
            );
          })()}
        </div>
        {!!modelsTestError && (
          <p role="alert" className="text-xs text-red-700 dark:text-red-400 mb-3 break-words">{modelsTestError}</p>
        )}
        {renderModelsSection()}
      </Card>

      {bulkActionModal}

      {/* Modals */}
      {providerId === "kiro" ? (
        <KiroOAuthWrapper
          isOpen={showOAuthModal}
          providerInfo={providerInfo}
          onSuccess={handleOAuthSuccess}
          onClose={() => setShowOAuthModal(false)}
        />
      ) : providerId === "cursor" ? (
        <CursorAuthModal
          isOpen={showOAuthModal}
          onSuccess={handleOAuthSuccess}
          onClose={() => setShowOAuthModal(false)}
        />
      ) : providerId === "zed" ? (
        <ZedAuthModal
          isOpen={showOAuthModal}
          providerInfo={providerInfo}
          onSuccess={handleOAuthSuccess}
          onClose={() => setShowOAuthModal(false)}
        />
      ) : providerId === "gitlab" ? (
        <GitLabAuthModal
          isOpen={showOAuthModal}
          providerInfo={providerInfo}
          onSuccess={handleOAuthSuccess}
          onClose={() => setShowOAuthModal(false)}
        />
      ) : providerId === "xiaomi-mimo" ? (
        <XiaomiMimoAuthModal
          isOpen={showOAuthModal}
          onSuccess={handleOAuthSuccess}
          onClose={() => setShowOAuthModal(false)}
        />
      ) : (
        <OAuthModal
          isOpen={showOAuthModal}
          provider={providerId}
          providerInfo={providerInfo}
          onSuccess={handleOAuthSuccess}
          onClose={() => setShowOAuthModal(false)}
        />
      )}
      {providerId === "iflow" && (
        <IFlowCookieModal
          isOpen={showIFlowCookieModal}
          onSuccess={handleIFlowCookieSuccess}
          onClose={() => setShowIFlowCookieModal(false)}
        />
      )}
      <AddApiKeyModal
        isOpen={showAddApiKeyModal}
        provider={providerId}
        providerName={providerInfo.name}
        isCompatible={isCompatible}
        isAnthropic={isAnthropicCompatible}
        authType={providerInfo?.authType}
        authHint={providerInfo?.authHint}
        website={providerInfo?.website}
        proxyPools={proxyPools}
        error={addConnectionError}
        existingNames={connections.map((c: any) => c.name).filter(Boolean)}
        onSave={handleSaveApiKey}
        onBulkDone={fetchConnections}
        onClose={() => {
          setAddConnectionError("");
          setShowAddApiKeyModal(false);
          // Refresh after close — bulk-add posts directly to /api/providers
          // and never goes through handleSaveApiKey, so fetchConnections only
          // runs here.
          fetchConnections();
        }}
      />
      <EditConnectionModal
        isOpen={showEditModal}
        connection={selectedConnection}
        proxyPools={proxyPools}
        onSave={handleUpdateConnection}
        onClose={() => setShowEditModal(false)}
      />
      {isCompatible && (
        <EditCompatibleNodeModal
          isOpen={showEditNodeModal}
          node={providerNode}
          onSave={handleUpdateNode}
          onClose={() => setShowEditNodeModal(false)}
          isAnthropic={isAnthropicCompatible}
        />
      )}
      {!isCompatible && (
        <AddCustomModelModal
          isOpen={showAddCustomModel}
          providerAlias={providerStorageAlias}
          providerDisplayAlias={providerDisplayAlias}
          onSave={async (modelId, caps) => {
            const ok = await handleAddCustomModel(modelId, "llm", providerStorageAlias, caps);
            // Close only on success — closing on failure destroyed the typed id
            // and left the user with no trace of what they had entered.
            if (ok) setShowAddCustomModel(false);
          }}
          onClose={() => setShowAddCustomModel(false)}
        />
      )}

      {providerId === "codex" && (
        <BulkImportCodexModal
          isOpen={showBulkImportCodex}
          onClose={() => setShowBulkImportCodex(false)}
          onSuccess={async () => {
            setShowBulkImportCodex(false);
            await fetchConnections();
          }}
        />
      )}

      {providerId === "grok-cli" && (
        <BulkImportGrokCliModal
          isOpen={showBulkImportGrokCli}
          onClose={() => setShowBulkImportGrokCli(false)}
          onSuccess={async () => {
            setShowBulkImportGrokCli(false);
            await fetchConnections();
          }}
        />
      )}

      <ConfirmModal
        isOpen={!!deleteConnTarget}
        onClose={() => setDeleteConnTarget(null)}
        onConfirm={confirmDeleteConnection}
        title="Delete connection"
        message={deleteConnTarget ? <>Are you sure you want to delete connection <code>{deleteConnTarget.name || deleteConnTarget.email || deleteConnTarget.id}</code>? This cannot be undone.</> : null}
        confirmText="Delete"
        variant="danger"
        loading={deletingConn}
      />
      <ConfirmModal
        isOpen={!!deleteNodeTarget}
        onClose={() => setDeleteNodeTarget(null)}
        onConfirm={async () => {
          if (!deleteNodeTarget) return;
          setDeletingNode(true);
          try {
            const res = await fetch(`/api/provider-nodes/${providerId}`, { method: "DELETE" });
            if (res.ok) {
              notify.success("Compatible node deleted");
              router.push("/dashboard/providers");
            } else {
              notify.error("Failed to delete node");
            }
          } catch (error) {
            console.log("Error deleting provider node:", error);
            notify.error("Failed to delete node");
          } finally {
            setDeletingNode(false);
            setDeleteNodeTarget(null);
          }
        }}
        title="Delete compatible node"
        message={deleteNodeTarget ? (
          <>
            Delete this {deleteNodeTarget.type} Compatible node <code>{deleteNodeTarget.name}</code>?
            Its connections and custom models are deleted with it.
          </>
        ) : null}
        confirmText="Delete"
        variant="danger"
        loading={deletingNode}
      />
      <ConfirmModal
        isOpen={!!disableAllTarget}
        onClose={() => setDisableAllTarget(null)}
        onConfirm={confirmDisableAll}
        title="Disable all models"
        message={disableAllTarget ? <>Disable all <strong>{disableAllTarget.length}</strong> model(s) for this provider?</> : null}
        confirmText="Disable all"
        variant="danger"
      />

      <ConfirmModal
        isOpen={bulkDeletePending}
        onClose={() => !bulkDeleting && setBulkDeletePending(false)}
        onConfirm={confirmBulkDelete}
        title={`${translate("Delete")} ${selectedConnectionIds.length} ${translate(selectedConnectionIds.length === 1 ? "Connection" : "Connections")}`}
        message={
          selectedConnectionIds.length > 0
            ? `${translate("Delete")} ${selectedConnectionIds.length} ${translate(selectedConnectionIds.length === 1 ? "connection" : "connections")}? ${translate("This cannot be undone.")}`
            : null
        }
        confirmText="Delete"
        variant="danger"
        loading={bulkDeleting}
      />

      {/* Antigravity risk confirmation — gate OAuth until user acknowledges */}
      <ConfirmModal
        isOpen={showAgRiskModal}
        onClose={() => setShowAgRiskModal(false)}
        onConfirm={handleAgRiskConfirm}
        title="Risk Notice"
        message={providerInfo?.deprecationNotice || "This provider is designed exclusively for its official IDE. Using it with other tools may result in account restrictions or bans."}
        confirmText="I Understand, Continue"
        cancelText="Cancel"
        variant="danger"
      />

      {scheduleConnection && (
        <AutoPingScheduleModal
          isOpen={!!scheduleConnection}
          onClose={() => setScheduleConnection(null)}
          connection={scheduleConnection}
          reactive={autoPing.connections[scheduleConnection.id] === true}
          schedule={autoPing.schedules?.[scheduleConnection.id] || null}
          onSave={(result) => handleSaveAutoPing(scheduleConnection.id, result)}
        />
      )}
    </div>
  );
}
