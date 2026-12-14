"use client";

import { useState, useEffect, useRef, useCallback } from "react";
import { Card, Button, Toggle, Input, LanguageSwitcher, LoadError } from "@/shared/components";
import { useNotificationStore } from "@/store/notificationStore";
import Modal, { ConfirmModal } from "@/shared/components/Modal";
import { useSettingsStore } from "@/store/settingsStore";
import { useTheme } from "@/shared/hooks/useTheme";
import { cn } from "@/shared/utils/cn";
import { APP_CONFIG, fetchRuntimeVersion } from "@/shared/constants/config";
import { LOCALE_FLAGS } from "@/shared/constants/locales";
import { LOCALE_COOKIE, normalizeLocale } from "@/i18n/config";
import { onLocaleChange, translate } from "@/i18n/runtime";

interface Settings {
  requireLogin?: boolean;
  hasPassword?: boolean;
  observabilityEnabled?: boolean;
  outboundProxyEnabled?: boolean;
  outboundProxyUrl?: string;
  outboundNoProxy?: string;
  comboStrategy?: string;
  stickyRoundRobinLimit?: number;
  /** Account-level fallback strategy: "fill-first" | "round-robin" */
  fallbackStrategy?: string;
  /** Sticky limit for combo round-robin (separate from account RR) */
  comboStickyRoundRobinLimit?: number;
  /** Dashboard auth mode: "password" | "oidc" | "sso" | "saml" | "both" */
  authMode?: string;
  ssoType?: string;
  samlConfigured?: boolean;
  samlEntryPoint?: string;
  samlIssuer?: string;
  samlLoginLabel?: string;
  samlAttributeEmail?: string;
  samlAttributeName?: string;
  oidcConfigured?: boolean;
  oidcIssuerUrl?: string;
  oidcClientId?: string;
  oidcScopes?: string;
  oidcLoginLabel?: string;
  /** Concrete DB path from the API */
  databasePath?: string;
  /** Data directory path from the API (fallback display) */
  dataDir?: string;
  [key: string]: unknown;
}

interface StatusMessage {
  type: "success" | "error" | "info";
  message: string;
}

function StatusAlert({ status }: { status: StatusMessage | null }) {
  if (!status) return null;
  const cls =
    status.type === "success"
      ? "text-green-800 dark:text-green-400"
      : status.type === "error"
        ? "text-red-700 dark:text-red-400"
        : "text-blue-700 dark:text-blue-400";
  return <p className={`text-xs sm:text-sm ${cls}`}>{status.message}</p>;
}

/** Default on-disk path shown in Profile (matches `default_data_dir` + sqlite name). */
const DEFAULT_DB_PATH_DISPLAY = "~/.openproxy/openproxy.sqlite";

function getLocaleFromCookie(): string {
  if (typeof document === "undefined") return "en";
  const cookie = document.cookie
    .split(";")
    .find((c) => c.trim().startsWith(`${LOCALE_COOKIE}=`));
  const value = cookie ? decodeURIComponent(cookie.split("=")[1]) : "en";
  return normalizeLocale(value);
}

export default function ProfilePageClient() {
  const { theme, setTheme } = useTheme();
  const [locale, setLocale] = useState("en");
  const [langOpen, setLangOpen] = useState(false);
  const [shutdownOpen, setShutdownOpen] = useState(false);
  const [isShuttingDown, setIsShuttingDown] = useState(false);
  const [settings, setSettings] = useState<Settings>({});
  const [loading, setLoading] = useState(true);
  // A failed settings fetch used to render every default (require-login
  // off, empty SSO forms) as if it were the saved configuration, with
  // the controls enabled.
  const [settingsLoadError, setSettingsLoadError] = useState<string | null>(null);
  const notify = useNotificationStore();
  const [currentVersion, setCurrentVersion] = useState(APP_CONFIG.version);

  const [passwords, setPasswords] = useState({ current: "", newPass: "", confirm: "" });
  const [passStatus, setPassStatus] = useState<StatusMessage | null>(null);
  const [passLoading, setPassLoading] = useState(false);

  const [dbLoading, setDbLoading] = useState(false);
  const [dbStatus, setDbStatus] = useState<StatusMessage | null>(null);
  /** Password re-auth modal for export/import (9router parity). */
  const [dbAuth, setDbAuth] = useState<{
    open: boolean;
    mode: "" | "export" | "import";
    password: string;
  }>({ open: false, mode: "", password: "" });
  const pendingImportRef = useRef<File | null>(null);

  const [proxyForm, setProxyForm] = useState({
    outboundProxyUrl: "",
    outboundNoProxy: "",
  });
  const [proxyStatus, setProxyStatus] = useState<StatusMessage | null>(null);
  const [proxyLoading, setProxyLoading] = useState(false);
  const [proxyTestLoading, setProxyTestLoading] = useState(false);

  const [accountStickyLimitInput, setAccountStickyLimitInput] = useState("3");
  const [comboStickyLimitInput, setComboStickyLimitInput] = useState("1");

  const [oidcExpanded, setOidcExpanded] = useState(false);
  const [oidcForm, setOidcForm] = useState({
    authMode: "password",
    oidcIssuerUrl: "",
    oidcClientId: "",
    oidcScopes: "openid profile email",
    oidcLoginLabel: "Sign in with OIDC",
  });
  const [oidcClientSecret, setOidcClientSecret] = useState("");
  const [oidcStatus, setOidcStatus] = useState<StatusMessage | null>(null);
  const [oidcLoading, setOidcLoading] = useState(false);
  const [oidcTestLoading, setOidcTestLoading] = useState(false);
  const [oidcTestStatus, setOidcTestStatus] = useState<StatusMessage | null>(null);
  const [oidcRedirectUri, setOidcRedirectUri] = useState("/api/auth/oidc/callback");
  const [samlAcsUrl, setSamlAcsUrl] = useState("/api/auth/saml/acs");
  const [samlMetadataUrl, setSamlMetadataUrl] = useState("/api/auth/saml/metadata");

  // SAML state (9router profile/page.js 65197ad1: SSO protocol switcher).
  const [ssoTypeTab, setSsoTypeTab] = useState<string>("saml");
  const [samlForm, setSamlForm] = useState({
    samlEntryPoint: "",
    samlIssuer: "urn:9router:sp",
    samlCert: "",
    samlLoginLabel: "Sign in with SAML SSO",
    samlAttributeEmail: "email",
    samlAttributeName: "name",
  });
  const [samlStatus, setSamlStatus] = useState<StatusMessage | null>(null);
  const [samlLoading, setSamlLoading] = useState(false);
  const [samlTestLoading, setSamlTestLoading] = useState(false);
  const [samlTestStatus, setSamlTestStatus] = useState<StatusMessage | null>(null);
  const [showSamlGuide, setShowSamlGuide] = useState(false);
  const idpMetadataFileRef = useRef<HTMLInputElement>(null);
  const certFileRef = useRef<HTMLInputElement>(null);

  const importFileRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    setLocale(getLocaleFromCookie());
    return onLocaleChange(() => setLocale(getLocaleFromCookie()));
  }, []);

  useEffect(() => {
    let active = true;
    fetchRuntimeVersion().then((data) => {
      if (active && data?.currentVersion) {
        setCurrentVersion(data.currentVersion);
      }
    });
    return () => {
      active = false;
    };
  }, []);

  const fetchSettings = useCallback(async ({ force = false }: { force?: boolean } = {}) => {
    setLoading(true);
    try {
      const data = (await useSettingsStore.getState().fetchSettings({ force })) as Settings | null;
      if (!data) throw new Error("Failed to load settings");
      setSettingsLoadError(null);
      setSettings(data);
      setProxyForm({
        outboundProxyUrl: data.outboundProxyUrl ?? "",
        outboundNoProxy: data.outboundNoProxy ?? "",
      });
      setAccountStickyLimitInput(String(data.stickyRoundRobinLimit ?? 3));
      setComboStickyLimitInput(String(data.comboStickyRoundRobinLimit ?? 1));
      setOidcForm({
        authMode: data.authMode || "password",
        oidcIssuerUrl: data.oidcIssuerUrl || "",
        oidcClientId: data.oidcClientId || "",
        oidcScopes: data.oidcScopes || "openid profile email",
        oidcLoginLabel: data.oidcLoginLabel || "Sign in with OIDC",
      });
      setOidcClientSecret("");
      // Upstream profile/page.js: setSsoTypeTab(data?.ssoType || "saml") —
      // tab fallback stays "saml" (UI default); only the /api/settings
      // ssoType default follows upstream settingsRepo ("oidc").
      setSsoTypeTab(
        typeof data.ssoType === "string" && data.ssoType ? data.ssoType : "saml",
      );
      setSamlForm({
        samlEntryPoint: data.samlEntryPoint || "",
        samlIssuer: data.samlIssuer || "urn:9router:sp",
        samlCert: "",
        samlLoginLabel: data.samlLoginLabel || "Sign in with SAML SSO",
        samlAttributeEmail: data.samlAttributeEmail || "email",
        samlAttributeName: data.samlAttributeName || "name",
      });
      if (
        data.authMode === "sso" ||
        data.authMode === "saml" ||
        data.authMode === "oidc" ||
        data.authMode === "both"
      ) {
        setOidcExpanded(true);
      }
    } catch (err) {
      console.error("Failed to fetch settings:", err);
      setSettingsLoadError("An error occurred. Please try again.");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void fetchSettings();
  }, [fetchSettings]);

  useEffect(() => {
    if (typeof window !== "undefined") {
      const origin = window.location.origin;
      setOidcRedirectUri(`${origin}/api/auth/oidc/callback`);
      setSamlAcsUrl(`${origin}/api/auth/saml/acs`);
      setSamlMetadataUrl(`${origin}/api/auth/saml/metadata`);
    }
  }, []);

  const patchSettings = useCallback(
    async (payload: Record<string, unknown>): Promise<Settings | null> => {
      const res = await fetch("/api/settings", {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      const data = (await res.json()) as Settings;
      if (!res.ok) {
        const errMsg = (data as unknown as { error?: string }).error ?? "Request failed";
        throw new Error(errMsg);
      }
      return data;
    },
    [],
  );

  const updateRequireLogin = async (value: boolean) => {
    try {
      const data = await patchSettings({ requireLogin: value });
      if (data) setSettings((prev) => ({ ...prev, ...data }));
    } catch (err) {
      console.error("Failed to update requireLogin:", err);
      notify.error("Failed to apply settings");
    }
  };

  const handlePasswordChange = async (e: React.FormEvent) => {
    e.preventDefault();
    if (passwords.newPass !== passwords.confirm) {
      setPassStatus({ type: "error", message: "Passwords do not match" });
      return;
    }

    setPassLoading(true);
    setPassStatus(null);

    try {
      // Prefer dedicated auth endpoint (9router parity + OpenProxy design)
      const res = await fetch("/api/auth/password", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          currentPassword: passwords.current || undefined,
          newPassword: passwords.newPass,
        }),
      });
      const data = await res.json();
      if (!res.ok) {
        throw new Error(data.error || "Failed to update password");
      }
      setPassStatus({
        type: "success",
        message: "Password updated successfully. All sessions invalidated.",
      });
      setPasswords({ current: "", newPass: "", confirm: "" });
    } catch (err) {
      const msg = err instanceof Error ? err.message : "An error occurred";
      // /api/auth/password is the real endpoint — only surface the CLI hint on
      // hard 404/501 (misconfigured build), not on normal validation errors.
      if (
        /NOT_IMPLEMENTED|dedicated endpoint|404|501|Failed to fetch|NetworkError/i.test(
          msg,
        )
      ) {
        setPassStatus({
          type: "error",
          message: translate("{0} — if the dashboard password API is unavailable, use `openproxy auth set-password`.", msg),
        });
      } else {
        setPassStatus({ type: "error", message: msg });
      }
    } finally {
      setPassLoading(false);
    }
  };

  const updateObservability = async (enabled: boolean) => {
    try {
      const data = await patchSettings({ observabilityEnabled: enabled });
      if (data) setSettings((prev) => ({ ...prev, ...data }));
    } catch (err) {
      console.error("Failed to update observability:", err);
      notify.error("Failed to apply settings");
    }
  };

  const updateFallbackStrategy = async (strategy: string) => {
    try {
      const data = await patchSettings({ fallbackStrategy: strategy });
      if (data) setSettings((prev) => ({ ...prev, ...data }));
    } catch (err) {
      console.error("Failed to update fallback strategy:", err);
      notify.error("Failed to apply settings");
    }
  };

  const updateAccountStickyLimit = async (raw: string) => {
    const num = parseInt(raw, 10);
    if (isNaN(num) || num < 1) return;
    try {
      const data = await patchSettings({ stickyRoundRobinLimit: num });
      if (data) {
        setSettings((prev) => ({ ...prev, ...data }));
        setAccountStickyLimitInput(String(num));
      }
    } catch (err) {
      console.error("Failed to update sticky limit:", err);
      notify.error("Failed to apply settings");
    }
  };

  const updateComboStrategy = async (strategy: string) => {
    try {
      const data = await patchSettings({ comboStrategy: strategy });
      if (data) setSettings((prev) => ({ ...prev, ...data }));
    } catch (err) {
      console.error("Failed to update combo strategy:", err);
      notify.error("Failed to apply settings");
    }
  };

  const updateComboStickyLimit = async (raw: string) => {
    const num = parseInt(raw, 10);
    if (isNaN(num) || num < 1) return;
    try {
      const data = await patchSettings({ comboStickyRoundRobinLimit: num });
      if (data) {
        setSettings((prev) => ({ ...prev, ...data }));
        setComboStickyLimitInput(String(num));
      }
    } catch (err) {
      console.error("Failed to update combo sticky limit:", err);
      notify.error("Failed to apply settings");
    }
  };

  const updateOidcForm = (field: string, value: string) => {
    setOidcForm((prev) => ({ ...prev, [field]: value }));
  };

  // ── SAML handlers (9router profile/page.js 65197ad1) ────────────────
  const updateSamlForm = (field: string, value: string) => {
    setSamlForm((prev) => ({ ...prev, [field]: value }));
  };

  const handleIdpMetadataUpload = (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    if (idpMetadataFileRef.current) idpMetadataFileRef.current.value = "";
    if (!file) return;
    const reader = new FileReader();
    reader.onload = (e) => {
      try {
        const xmlText = String(e.target?.result || "");
        const parser = new DOMParser();
        const doc = parser.parseFromString(xmlText, "text/xml");
        if (doc.querySelector("parsererror")) {
          setSamlStatus({
            type: "error",
            message: "Unable to parse valid SAML IdP metadata from XML file",
          });
          return;
        }
        const entityID = doc.documentElement.getAttribute("entityID") || "";
        const ssoNodes = Array.from(
          doc.getElementsByTagNameNS(
            "urn:oasis:names:tc:SAML:2.0:metadata",
            "SingleSignOnService",
          ),
        );
        let ssoUrl = "";
        for (const node of ssoNodes) {
          const binding = node.getAttribute("Binding") || "";
          const location = node.getAttribute("Location") || "";
          if (location) {
            ssoUrl = location;
            if (binding.includes("HTTP-Redirect")) break;
          }
        }
        const certNodes = Array.from(
          doc.getElementsByTagNameNS(
            "http://www.w3.org/2000/09/xmldsig#",
            "X509Certificate",
          ),
        );
        const certStr =
          certNodes.length > 0 ? (certNodes[0].textContent || "").trim() : "";
        setSamlForm((prev) => ({
          ...prev,
          samlEntryPoint: ssoUrl || prev.samlEntryPoint,
          samlIssuer: prev.samlIssuer || "urn:9router:sp",
          samlCert: certStr || prev.samlCert,
        }));
        setSamlStatus({
          type: "success",
          message: translate("IdP metadata imported! (SSO URL: {0}, EntityID: {1}, Cert: {2})", translate(ssoUrl ? "found" : "not found"), translate(entityID ? "found" : "not found"), translate(certStr ? "found" : "not found")),
        });
      } catch {
        setSamlStatus({
          type: "error",
          message: "Error reading IdP metadata XML file",
        });
      }
    };
    reader.readAsText(file);
  };

  const handleCertFileUpload = (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    if (certFileRef.current) certFileRef.current.value = "";
    if (!file) return;
    const reader = new FileReader();
    reader.onload = (e) => {
      const text = String(e.target?.result || "");
      setSamlForm((prev) => ({ ...prev, samlCert: text.trim() }));
      setSamlStatus({
        type: "success",
        message: "Certificate file loaded into configuration.",
      });
    };
    reader.readAsText(file);
  };

  const saveSamlSettings = async (targetAuthMode?: string) => {
    const mode = targetAuthMode || oidcForm.authMode || "password";
    setSamlLoading(true);
    setSamlStatus(null);
    setSamlTestStatus(null);
    try {
      const payload: Record<string, string> = {
        authMode: mode,
        ssoType: "saml",
        samlEntryPoint: samlForm.samlEntryPoint.trim(),
        samlIssuer: samlForm.samlIssuer.trim() || "urn:9router:sp",
        samlCert: samlForm.samlCert.trim(),
        samlLoginLabel: samlForm.samlLoginLabel.trim() || "Sign in with SAML SSO",
        samlAttributeEmail: samlForm.samlAttributeEmail.trim() || "email",
        samlAttributeName: samlForm.samlAttributeName.trim() || "name",
      };
      const data = await patchSettings(payload);
      if (data) {
        setSettings((prev) => ({ ...prev, ...data }));
        setSamlForm({
          samlEntryPoint: data.samlEntryPoint || payload.samlEntryPoint,
          samlIssuer: data.samlIssuer || payload.samlIssuer,
          samlCert: "",
          samlLoginLabel: data.samlLoginLabel || payload.samlLoginLabel,
          samlAttributeEmail: data.samlAttributeEmail || payload.samlAttributeEmail,
          samlAttributeName: data.samlAttributeName || payload.samlAttributeName,
        });
        setOidcForm((prev) => ({ ...prev, authMode: data.authMode || mode }));
        setSamlStatus({
          type: "success",
          message:
            mode === "sso" || mode === "saml" || mode === "both"
              ? translate("SAML 2.0 settings saved (auth mode: {0}). Sign-in still depends on the server completing SAML assertion validation.", mode)
              : "SAML 2.0 settings saved",
        });
      }
    } catch (err) {
      setSamlStatus({
        type: "error",
        message: err instanceof Error ? err.message : "An error occurred",
      });
    } finally {
      setSamlLoading(false);
    }
  };

  const testSamlConnection = async () => {
    setSamlTestLoading(true);
    setSamlStatus(null);
    setSamlTestStatus(null);
    try {
      const res = await fetch("/api/auth/saml/test", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          samlEntryPoint: samlForm.samlEntryPoint.trim(),
          samlIssuer: samlForm.samlIssuer.trim(),
          samlCert: samlForm.samlCert.trim(),
        }),
      });
      const data = (await res.json().catch(() => ({}))) as {
        ok?: boolean;
        error?: string;
        message?: string;
      };
      if (res.ok && data.ok) {
        setSamlTestStatus({
          type: "success",
          message: data.message || "SAML configuration verified!",
        });
      } else {
        setSamlTestStatus({
          type: "error",
          message: data.error ?? "SAML configuration test failed",
        });
      }
    } catch {
      setSamlTestStatus({ type: "error", message: "SAML test request failed" });
    } finally {
      setSamlTestLoading(false);
    }
  };

  const saveOidcSettings = async () => {
    const authMode = oidcForm.authMode || "password";
    const issuerUrl = oidcForm.oidcIssuerUrl.trim();
    const clientId = oidcForm.oidcClientId.trim();
    const scopes = oidcForm.oidcScopes.trim();
    const loginLabel = oidcForm.oidcLoginLabel.trim();
    const secret = oidcClientSecret.trim();

    if (authMode !== "password" && (!issuerUrl || !clientId || !secret) && !settings.oidcConfigured) {
      setOidcStatus({
        type: "error",
        message: "Issuer URL, client ID, and client secret are required to enable OIDC.",
      });
      return;
    }

    setOidcLoading(true);
    setOidcStatus(null);
    setOidcTestStatus(null);

    try {
      const payload: Record<string, string> = {
        authMode,
        ssoType: "oidc",
        oidcIssuerUrl: issuerUrl,
        oidcClientId: clientId,
        oidcScopes: scopes || "openid profile email",
        oidcLoginLabel: loginLabel || "Sign in with OIDC",
      };
      if (secret) {
        payload.oidcClientSecret = secret;
      }

      const data = await patchSettings(payload);
      if (data) {
        setSettings((prev) => ({ ...prev, ...data }));
        setOidcForm({
          authMode: data.authMode || authMode,
          oidcIssuerUrl: data.oidcIssuerUrl || issuerUrl,
          oidcClientId: data.oidcClientId || clientId,
          oidcScopes: data.oidcScopes || scopes || "openid profile email",
          oidcLoginLabel: data.oidcLoginLabel || loginLabel || "Sign in with OIDC",
        });
        setOidcClientSecret("");
        setOidcStatus({
          type: "success",
          message:
            authMode === "oidc" || authMode === "both"
              ? translate("OIDC settings saved (auth mode: {0}). Sign-in still depends on the server completing ID-token verification.", authMode)
              : "OIDC settings saved",
        });
      }
    } catch (err) {
      setOidcStatus({
        type: "error",
        message: err instanceof Error ? err.message : "An error occurred",
      });
    } finally {
      setOidcLoading(false);
    }
  };

  const testOidcConnection = async () => {
    const issuerUrl = oidcForm.oidcIssuerUrl.trim();
    const clientId = oidcForm.oidcClientId.trim();
    const secret = oidcClientSecret.trim();

    if (!issuerUrl || !clientId) {
      setOidcTestStatus({
        type: "error",
        message: "Issuer URL and client ID are required to test.",
      });
      return;
    }

    setOidcTestLoading(true);
    setOidcStatus(null);
    setOidcTestStatus(null);

    try {
      const res = await fetch("/api/auth/oidc/test", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          issuerUrl,
          clientId,
          scopes: oidcForm.oidcScopes,
          ...(secret ? { clientSecret: secret } : {}),
        }),
      });

      const data = (await res.json().catch(() => ({}))) as {
        ok?: boolean;
        error?: string;
        issuerUrl?: string;
        clientSecretTested?: boolean;
        clientSecretValid?: boolean;
      };
      if (res.ok && data.ok === true) {
        const statusMessage = data.clientSecretTested
          ? data.clientSecretValid === true
            ? translate("Connection OK. Discovery loaded from {0}. Client secret validated too.", data.issuerUrl)
            : translate("Connection OK. Discovery loaded from {0}. Client secret was not checked.", data.issuerUrl)
          : translate("Connection OK. Discovery loaded from {0}.", data.issuerUrl);
        setOidcTestStatus({ type: "success", message: statusMessage });
      } else {
        setOidcTestStatus({ type: "error", message: data.error ?? "OIDC test failed" });
      }
    } catch {
      setOidcTestStatus({ type: "error", message: "OIDC test request failed" });
    } finally {
      setOidcTestLoading(false);
    }
  };

  const updateProxyEnabled = async (enabled: boolean) => {
    setProxyLoading(true);
    setProxyStatus(null);
    try {
      const data = await patchSettings({ outboundProxyEnabled: enabled });
      if (data) setSettings((prev) => ({ ...prev, ...data }));
      setProxyStatus({ type: "success", message: enabled ? "Proxy enabled" : "Proxy disabled" });
    } catch (err) {
      const msg = err instanceof Error ? err.message : "An error occurred";
      setProxyStatus({ type: "error", message: msg });
    } finally {
      setProxyLoading(false);
    }
  };

  const updateProxyConfig = async (e: React.FormEvent) => {
    e.preventDefault();
    if (settings.outboundProxyEnabled !== true) return;
    setProxyLoading(true);
    setProxyStatus(null);
    try {
      const data = await patchSettings({
        outboundProxyUrl: proxyForm.outboundProxyUrl,
        outboundNoProxy: proxyForm.outboundNoProxy,
      });
      if (data) setSettings((prev) => ({ ...prev, ...data }));
      setProxyStatus({ type: "success", message: "Proxy settings applied" });
    } catch (err) {
      const msg = err instanceof Error ? err.message : "An error occurred";
      setProxyStatus({ type: "error", message: msg });
    } finally {
      setProxyLoading(false);
    }
  };

  const testOutboundProxy = async () => {
    const proxyUrl = proxyForm.outboundProxyUrl.trim();
    if (!proxyUrl) {
      setProxyStatus({ type: "error", message: "Please enter a Proxy URL to test" });
      return;
    }
    setProxyTestLoading(true);
    setProxyStatus(null);
    try {
      const res = await fetch("/api/settings/proxy-test", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ proxyUrl }),
      });
      const data = await res.json().catch(() => ({}));
      if (res.ok && (data as { ok?: boolean }).ok === true) {
        setProxyStatus({
          type: "success",
          message: translate("Proxy test OK ({0}) in {1}ms", translate((data as { status?: string }).status ?? "connected"), (data as { elapsedMs?: number }).elapsedMs ?? "?"),
        });
      } else {
        setProxyStatus({
          type: "error",
          message: (data as { error?: string }).error ?? "Proxy test failed",
        });
      }
    } catch {
      setProxyStatus({ type: "error", message: "Proxy test request failed" });
    } finally {
      setProxyTestLoading(false);
    }
  };

  /** Whether password re-auth is required for DB export/import. */
  const needsDbPasswordReauth = () =>
    settings.requireLogin === true && settings.hasPassword === true;

  const handleExportDatabase = async (password?: string) => {
    setDbLoading(true);
    setDbStatus(null);
    try {
      const headers: Record<string, string> = {};
      if (password) headers["x-op-password"] = password;
      const res = await fetch("/api/settings/database", { headers });
      if (!res.ok) {
        const data = await res.json().catch(() => ({}));
        throw new Error((data as { error?: string }).error ?? "Failed to export database");
      }
      const payload = await res.json();
      const content = JSON.stringify(payload, null, 2);
      const blob = new Blob([content], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement("a");
      const stamp = new Date().toISOString().replace(/[.:]/g, "-");
      anchor.href = url;
      anchor.download = `openproxy-backup-${stamp}.json`;
      document.body.appendChild(anchor);
      anchor.click();
      document.body.removeChild(anchor);
      URL.revokeObjectURL(url);
      setDbStatus({ type: "success", message: "Database backup downloaded" });
    } catch (err) {
      setDbStatus({
        type: "error",
        message: err instanceof Error ? err.message : "Failed to export database",
      });
    } finally {
      setDbLoading(false);
    }
  };

  const handleImportDatabase = (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (importFileRef.current) importFileRef.current.value = "";
    if (!file) return;
    pendingImportRef.current = file;
    setDbStatus(null);
    if (needsDbPasswordReauth()) {
      setDbAuth({ open: true, mode: "import", password: "" });
    } else {
      void runImportDatabase();
    }
  };

  const runImportDatabase = async (password?: string) => {
    const file = pendingImportRef.current;
    if (!file) return;
    setDbLoading(true);
    try {
      const raw = await file.text();
      const payload = JSON.parse(raw);
      const body =
        password && password.length > 0 ? { ...payload, password } : payload;
      const res = await fetch("/api/settings/database", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        throw new Error((data as { error?: string }).error ?? "Failed to import database");
      }
      await fetchSettings({ force: true });
      setDbStatus({ type: "success", message: `${translate("Database imported from")} ${file.name}` });
      pendingImportRef.current = null;
    } catch (err) {
      setDbStatus({
        type: "error",
        message: err instanceof Error ? err.message : "Invalid backup file",
      });
    } finally {
      setDbLoading(false);
    }
  };

  const requestExportDatabase = () => {
    if (needsDbPasswordReauth()) {
      setDbAuth({ open: true, mode: "export", password: "" });
    } else {
      void handleExportDatabase();
    }
  };

  const handleDbAuthConfirm = async () => {
    const { mode, password } = dbAuth;
    setDbAuth({ open: false, mode: "", password: "" });
    if (mode === "export") await handleExportDatabase(password);
    else if (mode === "import") await runImportDatabase(password);
  };

  const handleShutdown = async () => {
    setIsShuttingDown(true);
    try {
      await fetch("/api/dashboard/shutdown", { method: "POST" });
    } catch {
      // server may already be gone
    }
    setIsShuttingDown(false);
    setShutdownOpen(false);
  };

  const handleLogout = async () => {
    try {
      const res = await fetch("/api/auth/logout", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({}),
      });
      if (res.ok) {
        window.location.href = "/login";
      } else {
        notify.error("An error occurred. Please try again.");
      }
    } catch (err) {
      console.error("Failed to logout:", err);
      notify.error("An error occurred. Please try again.");
    }
  };

  const settingsUnavailable = loading || settingsLoadError !== null;
  const requireLogin = settings.requireLogin === true;
  const hasPassword = settings.hasPassword === true;
  const observabilityEnabled = settings.observabilityEnabled === true;
  const outboundProxyEnabled = settings.outboundProxyEnabled === true;
  const comboRoundRobin = settings.comboStrategy === "round-robin";
  const accountRoundRobin = settings.fallbackStrategy === "round-robin";
  const accountStickyLimit = settings.stickyRoundRobinLimit ?? 3;
  const comboStickyLimit = settings.comboStickyRoundRobinLimit ?? 1;
  const dbPath =
    (typeof settings.databasePath === "string" && settings.databasePath) ||
    (typeof settings.dataDir === "string" && settings.dataDir) ||
    DEFAULT_DB_PATH_DISPLAY;

  return (
    <div className="max-w-2xl mx-auto">
      <div className="flex flex-col gap-6">
        {loading && (
          <div
            role="status"
            className="flex items-center gap-2 rounded-xl border border-border bg-surface-2 px-4 py-3 text-sm text-text-muted"
          >
            <span aria-hidden="true" className="material-symbols-outlined animate-spin text-[18px]">
              progress_activity
            </span>
            Loading...
          </div>
        )}
        {settingsLoadError && !loading && (
          <LoadError
            message={settingsLoadError}
            onRetry={() => void fetchSettings({ force: true })}
          />
        )}
        {/* ── Theme / Local Mode Info ─────────────────────────────── */}
        <Card>
          <div className="flex flex-col sm:flex-row sm:items-center sm:justify-between gap-4 mb-4">
            <div className="flex items-center gap-3 sm:gap-4">
              <div className="size-10 sm:size-12 rounded-lg bg-green-500/10 text-green-800 dark:text-green-400 flex items-center justify-center shrink-0">
                <span aria-hidden="true" className="material-symbols-outlined text-xl sm:text-2xl">computer</span>
              </div>
              <div>
                <h2 className="text-lg sm:text-xl font-semibold">Appearance</h2>
                <p className="text-sm text-muted-soft">Theme preference</p>
              </div>
            </div>
            <div className="inline-flex p-1 rounded-lg bg-surface-2 w-full sm:w-auto">
              {(["light", "dark", "system"] as const).map((option) => (
                <button
                  key={option}
                  type="button"
                  onClick={() => setTheme(option)}
                  aria-pressed={theme === option}
                  className={cn(
                    "flex items-center justify-center gap-1 sm:gap-1.5 px-2 sm:px-3 py-1.5 rounded-md font-medium transition-all flex-1 sm:flex-initial text-[13px]",
                    theme === option
                      ? "bg-canvas text-ink shadow-sm"
                      : "text-muted-soft hover:text-ink",
                  )}
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[18px]">
                    {option === "light" ? "light_mode" : option === "dark" ? "dark_mode" : "contrast"}
                  </span>
                  <span className="capitalize text-xs sm:text-sm">{option}</span>
                </button>
              ))}
            </div>
          </div>

          <div className="flex flex-col gap-3 pt-4 border-t border-hairline-soft">
            <div className="flex flex-col sm:flex-row sm:items-center sm:justify-between p-3 rounded-lg bg-surface-card border border-hairline gap-2">
              <div>
                <p className="font-medium text-sm">Database Location</p>
                <p className="text-xs sm:text-sm text-muted-soft font-mono break-all">
                  {dbPath || translate("{0} internal storage", APP_CONFIG.name.toLowerCase())}
                </p>
              </div>
            </div>
          </div>
        </Card>

        {/* ── Language ────────────────────────────────────────────── */}
        <Card>
          <div className="flex items-center gap-3 mb-4">
            <div className="size-10 rounded-lg bg-blue-500/10 text-blue-700 dark:text-blue-400 flex items-center justify-center shrink-0">
              <span aria-hidden="true" className="material-symbols-outlined text-[20px]">language</span>
            </div>
            <h3 className="text-base sm:text-lg font-semibold">Language</h3>
          </div>
          <button
            onClick={() => setLangOpen(true)}
            className="flex items-center justify-between w-full p-3 rounded-lg bg-surface-card border border-hairline hover:border-ink/40 transition-colors"
            data-i18n-skip="true"
          >
            <span className="text-sm text-muted-soft">Display language</span>
            <span className="text-2xl">{LOCALE_FLAGS[locale] || "🌐"}</span>
          </button>
        </Card>

        {/* ── Security: requireLogin + password ───────────────────── */}
        <Card>
          <div className="flex items-center gap-3 mb-4">
            <div className="size-10 rounded-lg bg-amber-500/10 text-amber-800 dark:text-amber-400 flex items-center justify-center shrink-0">
              <span aria-hidden="true" className="material-symbols-outlined text-[20px]">shield</span>
            </div>
            <h3 className="text-base sm:text-lg font-semibold">Security</h3>
          </div>
          <div className="flex flex-col gap-4">
            <div className="flex items-start sm:items-center justify-between gap-4">
              <div className="flex-1 min-w-0">
                <p className="font-medium text-sm">Require login</p>
                <p className="text-xs text-muted-soft">
                  When ON, the dashboard requires a password to access. When OFF, access is unrestricted.
                </p>
              </div>
              <Toggle
                checked={requireLogin}
                onChange={() => updateRequireLogin(!requireLogin)}
                disabled={settingsUnavailable}
              />
            </div>

            {requireLogin && (
              <form
                onSubmit={handlePasswordChange}
                className="flex flex-col gap-4 pt-4 border-t border-hairline-soft"
              >
                {hasPassword && (
                  <div className="flex flex-col gap-2">
                    <label className="text-xs sm:text-sm font-medium">Current Password</label>
                    <Input
                      type="password"
                      placeholder="Enter current password"
                      value={passwords.current}
                      onChange={(e) => setPasswords((p) => ({ ...p, current: e.target.value }))}
                      required
                    />
                  </div>
                )}

                <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                  <div className="flex flex-col gap-2">
                    <label className="text-xs sm:text-sm font-medium">
                      {hasPassword ? "New Password" : "Set Password"}
                    </label>
                    <Input
                      type="password"
                      placeholder={hasPassword ? "Enter new password" : "Choose a password"}
                      value={passwords.newPass}
                      onChange={(e) => setPasswords((p) => ({ ...p, newPass: e.target.value }))}
                      required
                    />
                  </div>
                  <div className="flex flex-col gap-2">
                    <label className="text-xs sm:text-sm font-medium">Confirm Password</label>
                    <Input
                      type="password"
                      placeholder="Confirm password"
                      value={passwords.confirm}
                      onChange={(e) => setPasswords((p) => ({ ...p, confirm: e.target.value }))}
                      required
                    />
                  </div>
                </div>

                <StatusAlert status={passStatus} />

                <div className="pt-2">
                  <Button type="submit" variant="primary" loading={passLoading} className="w-full sm:w-auto">
                    {hasPassword ? "Update Password" : "Set Password"}
                  </Button>
                </div>
              </form>
            )}
          </div>
        </Card>

        {/* ── Single Sign-On (SSO) Card ─────────────────────────────── */}
        <Card>
          <button
            type="button"
            onClick={() => setOidcExpanded((v) => !v)}
            className="w-full flex items-center gap-3 text-left"
          >
            <div className="size-10 rounded-lg bg-indigo-500/10 text-indigo-700 dark:text-indigo-400 flex items-center justify-center shrink-0">
              <span aria-hidden="true" className="material-symbols-outlined text-[20px]">lock_open</span>
            </div>
            <div className="flex-1 min-w-0">
              <h3 className="text-base sm:text-lg font-semibold">Single Sign-On (SSO)</h3>
              <p className="text-xs text-muted-soft">
                {settings.authMode === "sso" ||
                settings.authMode === "oidc" ||
                settings.authMode === "saml"
                  ? `${settings.ssoType === "saml" ? "SAML 2.0" : "OIDC"} ${translate("SSO")} ${translate("active")}`
                  : settings.authMode === "both"
                    ? `${translate("Password")} + ${settings.ssoType === "saml" ? "SAML 2.0" : "OIDC"} ${translate("active")}`
                    : "Optional SSO via Okta, Entra ID, Keycloak, or OIDC"}
              </p>
            </div>
            <span aria-hidden="true" className="material-symbols-outlined text-muted-soft shrink-0">
              {oidcExpanded ? "expand_less" : "expand_more"}
            </span>
          </button>
          {oidcExpanded && (
            <div className="flex flex-col gap-4 mt-4">
              <p className="text-xs sm:text-sm text-muted-soft">
                Configure enterprise Single Sign-On (SSO) for dashboard access using SAML 2.0
                or OIDC.
              </p>

              {/* SSO protocol switcher tabs */}
              <div className="flex flex-col gap-2">
                <label className="font-medium text-sm">SSO Protocol</label>
                <div className="flex p-1 rounded-lg bg-ink/5 border border-hairline">
                  {(["saml", "oidc"] as const).map((tab) => (
                    <button
                      key={tab}
                      type="button"
                      onClick={() => setSsoTypeTab(tab)}
                      className={cn(
                        "flex-1 py-1.5 px-3 rounded-md font-medium text-xs sm:text-sm transition-all text-center",
                        ssoTypeTab === tab
                          ? "bg-surface-card text-ink shadow-sm"
                          : "text-muted-soft hover:text-ink",
                      )}
                    >
                      {tab === "saml" ? "SAML 2.0" : "OIDC"}
                    </button>
                  ))}
                </div>
              </div>

              <div className="flex flex-col gap-2">
                <label className="font-medium text-sm">Auth Mode</label>
                <div className="grid grid-cols-1 sm:grid-cols-3 gap-2">
                  {[
                    {
                      value: "password",
                      title: "Password only",
                      desc: "Keep legacy password login.",
                    },
                    {
                      value: "sso",
                      title: translate(ssoTypeTab === "saml" ? "SAML only" : "OIDC only"),
                      desc: "Require SSO for dashboard access.",
                    },
                    {
                      value: "both",
                      title: "Both",
                      desc: "Allow password or SSO login.",
                    },
                  ].map((option) => {
                    const currentMode = oidcForm.authMode;
                    const active =
                      option.value === "password"
                        ? currentMode === "password"
                        : option.value === "sso"
                          ? currentMode === "sso" ||
                            currentMode === "saml" ||
                            currentMode === "oidc"
                          : currentMode === "both";
                    return (
                      <button
                        key={option.value}
                        type="button"
                        onClick={() => updateOidcForm("authMode", option.value)}
                        className={cn(
                          "text-left rounded-lg border p-3 transition-colors",
                          active
                            ? "border-ink bg-ink/5"
                            : "border-hairline bg-surface-card hover:bg-surface-2",
                        )}
                        disabled={settingsUnavailable || oidcLoading || samlLoading}
                      >
                        <p className="font-medium text-sm">{option.title}</p>
                        <p className="text-xs text-muted-soft mt-1">{option.desc}</p>
                      </button>
                    );
                  })}
                </div>
              </div>

              {ssoTypeTab === "oidc" ? (
                <>
              <div className="flex flex-col gap-2">
                <label className="font-medium text-sm">Issuer URL</label>
                <Input
                  placeholder="https://auth.example.com/application/o/openproxy/"
                  value={oidcForm.oidcIssuerUrl}
                  onChange={(e) => updateOidcForm("oidcIssuerUrl", e.target.value)}
                  disabled={settingsUnavailable || oidcLoading}
                />
              </div>

              <div className="flex flex-col gap-2">
                <label className="font-medium text-sm">Client ID</label>
                <Input
                  placeholder="openproxy-dashboard"
                  value={oidcForm.oidcClientId}
                  onChange={(e) => updateOidcForm("oidcClientId", e.target.value)}
                  disabled={settingsUnavailable || oidcLoading}
                />
              </div>

              <div className="flex flex-col gap-2">
                <label className="font-medium text-sm">Client Secret</label>
                <Input
                  type="password"
                  placeholder="Leave blank to keep existing secret"
                  value={oidcClientSecret}
                  onChange={(e) => setOidcClientSecret(e.target.value)}
                  disabled={settingsUnavailable || oidcLoading}
                />
                <p className="text-xs text-muted-soft">This value is write-only after saving.</p>
              </div>

              <div className="flex flex-col gap-2">
                <label className="font-medium text-sm">Scopes</label>
                <Input
                  placeholder="openid profile email"
                  value={oidcForm.oidcScopes}
                  onChange={(e) => updateOidcForm("oidcScopes", e.target.value)}
                  disabled={settingsUnavailable || oidcLoading}
                />
              </div>

              <div className="flex flex-col gap-2">
                <label className="font-medium text-sm">Login Button Label</label>
                <Input
                  placeholder="Sign in with OIDC"
                  value={oidcForm.oidcLoginLabel}
                  onChange={(e) => updateOidcForm("oidcLoginLabel", e.target.value)}
                  disabled={settingsUnavailable || oidcLoading}
                />
              </div>

              <div className="rounded-lg border border-hairline bg-surface-card p-3 text-xs sm:text-sm text-muted-soft">
                <p className="font-medium text-ink mb-1">Redirect URI</p>
                <code className="block break-all font-mono">{oidcRedirectUri}</code>
              </div>

              <div className="flex flex-col sm:flex-row gap-2 pt-2 border-t border-hairline-soft">
                <Button
                  type="button"
                  variant="primary"
                  loading={oidcLoading}
                  onClick={saveOidcSettings}
                  className="w-full sm:w-auto"
                >
                  Save auth mode
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  loading={oidcTestLoading}
                  onClick={testOidcConnection}
                  className="w-full sm:w-auto"
                >
                  Test connection
                </Button>
              </div>

              <StatusAlert status={oidcTestStatus} />
              <StatusAlert status={oidcStatus} />

              {(settings.authMode === "oidc" || settings.authMode === "sso") && (
                <p className="text-xs sm:text-sm text-amber-800 dark:text-amber-400">
                  OIDC login is currently active. Password login is disabled until
                  you switch back.
                </p>
              )}
              {settings.authMode === "both" && (
                <p className="text-xs sm:text-sm text-amber-800 dark:text-amber-400">
                  Password and{" "}
                  {settings.ssoType === "saml" ? "SAML SSO" : "OIDC"} login are both
                  active.
                </p>
              )}
                </>
              ) : (
                <>
                  {/* ── SAML 2.0 form ── */}
                  <div className="flex flex-col gap-2">
                    <label className="font-medium text-sm">IdP SSO URL</label>
                    <Input
                      placeholder="https://idp.example.com/sso/saml"
                      value={samlForm.samlEntryPoint}
                      onChange={(e) => updateSamlForm("samlEntryPoint", e.target.value)}
                      disabled={settingsUnavailable || samlLoading}
                    />
                  </div>

                  <div className="flex flex-col gap-2">
                    <label className="font-medium text-sm">SP Entity ID / Issuer</label>
                    <Input
                      placeholder="urn:9router:sp"
                      value={samlForm.samlIssuer}
                      onChange={(e) => updateSamlForm("samlIssuer", e.target.value)}
                      disabled={settingsUnavailable || samlLoading}
                    />
                  </div>

                  <div className="flex flex-col gap-2">
                    <label className="font-medium text-sm">IdP X.509 Certificate</label>
                    <textarea aria-label="Certificate (PEM or base64)"
                      className="w-full rounded-lg border border-hairline bg-surface-card p-3 font-mono text-xs min-h-28"
                      placeholder="Paste PEM or base64 certificate…"
                      value={samlForm.samlCert}
                      onChange={(e) => updateSamlForm("samlCert", e.target.value)}
                      disabled={settingsUnavailable || samlLoading}
                    />
                    <div className="flex flex-wrap gap-2">
                      <Button
                        type="button"
                        variant="outline"
                        onClick={() => idpMetadataFileRef.current?.click()}
                        className="w-full sm:w-auto"
                      >
                        Import IdP metadata XML
                      </Button>
                      <Button
                        type="button"
                        variant="outline"
                        onClick={() => certFileRef.current?.click()}
                        className="w-full sm:w-auto"
                      >
                        Upload certificate file
                      </Button>
                      <input
                        ref={idpMetadataFileRef}
                        type="file"
                        accept=".xml"
                        className="hidden"
                        onChange={handleIdpMetadataUpload}
                      />
                      <input
                        ref={certFileRef}
                        type="file"
                        accept=".pem,.crt,.cer,.txt"
                        className="hidden"
                        onChange={handleCertFileUpload}
                      />
                    </div>
                    <p className="text-xs text-muted-soft">
                      Write-only after saving — the certificate is never shown again.
                    </p>
                  </div>

                  <div className="flex flex-col gap-2">
                    <label className="font-medium text-sm">Login Button Label</label>
                    <Input
                      placeholder="Sign in with SAML SSO"
                      value={samlForm.samlLoginLabel}
                      onChange={(e) => updateSamlForm("samlLoginLabel", e.target.value)}
                      disabled={settingsUnavailable || samlLoading}
                    />
                  </div>

                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                    <div className="flex flex-col gap-2">
                      <label className="font-medium text-sm">Email Attribute</label>
                      <Input
                        placeholder="email"
                        value={samlForm.samlAttributeEmail}
                        onChange={(e) =>
                          updateSamlForm("samlAttributeEmail", e.target.value)
                        }
                        disabled={settingsUnavailable || samlLoading}
                      />
                    </div>
                    <div className="flex flex-col gap-2">
                      <label className="font-medium text-sm">Name Attribute</label>
                      <Input
                        placeholder="name"
                        value={samlForm.samlAttributeName}
                        onChange={(e) =>
                          updateSamlForm("samlAttributeName", e.target.value)
                        }
                        disabled={settingsUnavailable || samlLoading}
                      />
                    </div>
                  </div>

                  <div className="rounded-lg border border-hairline bg-surface-card p-3 text-xs sm:text-sm text-muted-soft">
                    <p className="font-medium text-ink mb-1">ACS URL</p>
                    <code className="block break-all font-mono">{samlAcsUrl}</code>
                    <p className="font-medium text-ink mb-1 mt-2">Metadata URL</p>
                    <code className="block break-all font-mono">{samlMetadataUrl}</code>
                  </div>

                  <button
                    type="button"
                    onClick={() => setShowSamlGuide((v) => !v)}
                    className="text-xs text-muted-soft underline underline-offset-2 text-left"
                  >
                    {showSamlGuide ? "Hide" : "Show"} IdP setup guide
                  </button>
                  {showSamlGuide && (
                    <div className="rounded-lg border border-hairline bg-surface-card p-3 text-xs sm:text-sm text-muted-soft">
                      <p className="mb-1">
                        1. In your IdP (Okta, Entra ID, Keycloak), create a SAML app
                        with the ACS URL above.
                      </p>
                      <p className="mb-1">
                        2. Download the IdP metadata XML and import it with the
                        button above — the SSO URL and certificate fill in
                        automatically.
                      </p>
                      <p>
                        3. Save, then test the connection before switching auth
                        mode to SAML-only.
                      </p>
                    </div>
                  )}

                  <div className="flex flex-col sm:flex-row gap-2 pt-2 border-t border-hairline-soft">
                    <Button
                      type="button"
                      variant="primary"
                      loading={samlLoading}
                      onClick={() => void saveSamlSettings()}
                      className="w-full sm:w-auto"
                    >
                      Save SAML settings
                    </Button>
                    <Button
                      type="button"
                      variant="outline"
                      loading={samlTestLoading}
                      onClick={testSamlConnection}
                      className="w-full sm:w-auto"
                    >
                      Test connection
                    </Button>
                  </div>

                  <StatusAlert status={samlTestStatus} />
                  <StatusAlert status={samlStatus} />

                  {(settings.authMode === "saml" || settings.authMode === "sso") && (
                    <p className="text-xs sm:text-sm text-amber-800 dark:text-amber-400">
                      SAML SSO login is currently active. Password login is disabled
                      until you switch back.
                    </p>
                  )}
                  {settings.authMode === "both" && (
                    <p className="text-xs sm:text-sm text-amber-800 dark:text-amber-400">
                      Password and SAML SSO login are both active.
                    </p>
                  )}
                </>
              )}
            </div>
          )}
        </Card>

        {/* ── Routing Preferences ─────────────────────────────────── */}
        <Card>
          <div className="flex items-center gap-3 mb-4">
            <div className="size-10 rounded-lg bg-blue-500/10 text-blue-700 dark:text-blue-400 flex items-center justify-center shrink-0">
              <span aria-hidden="true" className="material-symbols-outlined text-[20px]">route</span>
            </div>
            <h3 className="text-base sm:text-lg font-semibold">Routing Strategy</h3>
          </div>
          <div className="flex flex-col gap-4">
            {/* Account Round Robin */}
            <div className="flex items-start sm:items-center justify-between gap-4">
              <div className="flex-1 min-w-0">
                <p className="font-medium text-sm">Account Round Robin</p>
                <p className="text-xs text-muted-soft">
                  Cycle through accounts to distribute load instead of always picking the first
                </p>
              </div>
              <Toggle
                checked={accountRoundRobin}
                onChange={() =>
                  updateFallbackStrategy(accountRoundRobin ? "fill-first" : "round-robin")
                }
                disabled={settingsUnavailable}
              />
            </div>

            {accountRoundRobin && (
              <div className="flex items-start sm:items-center justify-between gap-4 pt-2 border-t border-hairline-soft">
                <div className="flex-1 min-w-0">
                  <p className="font-medium text-sm">Account Sticky Limit</p>
                  <p className="text-xs text-muted-soft">Requests per account before switching</p>
                </div>
                <Input
                  type="number"
                  min="1"
                  max="10"
                  value={accountStickyLimitInput}
                  onChange={(e) => setAccountStickyLimitInput(e.target.value)}
                  onBlur={() => updateAccountStickyLimit(accountStickyLimitInput)}
                  disabled={settingsUnavailable}
                  className="w-16 sm:w-20 text-center shrink-0"
                />
              </div>
            )}

            {/* Combo Round Robin */}
            <div className="flex items-start sm:items-center justify-between gap-4 pt-4 border-t border-hairline-soft">
              <div className="flex-1 min-w-0">
                <p className="font-medium text-sm">Combo Round Robin</p>
                <p className="text-xs text-muted-soft">
                  Cycle through providers in combos instead of always starting with the first
                </p>
              </div>
              <Toggle
                checked={comboRoundRobin}
                onChange={() => updateComboStrategy(comboRoundRobin ? "fallback" : "round-robin")}
                disabled={settingsUnavailable}
              />
            </div>

            {comboRoundRobin && (
              <div className="flex items-start sm:items-center justify-between gap-4 pt-2 border-t border-hairline-soft">
                <div className="flex-1 min-w-0">
                  <p className="font-medium text-sm">Combo Sticky Limit</p>
                  <p className="text-xs text-muted-soft">Requests per combo model before switching</p>
                </div>
                <Input
                  type="number"
                  min="1"
                  max="100"
                  value={comboStickyLimitInput}
                  onChange={(e) => setComboStickyLimitInput(e.target.value)}
                  onBlur={() => updateComboStickyLimit(comboStickyLimitInput)}
                  disabled={settingsUnavailable}
                  className="w-16 sm:w-20 text-center shrink-0"
                />
              </div>
            )}

            <p className="text-xs text-muted-soft italic pt-2 border-t border-hairline-soft">
              {accountRoundRobin
                ? translate(accountStickyLimit === 1 ? "Accounts use round-robin with up to {0} request per account." : "Accounts use round-robin with up to {0} requests per account.", accountStickyLimit)
                : "Accounts use fill-first (priority order)."}{" "}
              {comboRoundRobin
                ? translate(comboStickyLimit === 1 ? "Combos rotate after {0} call per model." : "Combos rotate after {0} calls per model.", comboStickyLimit)
                : "Combos always start with their first model."}
            </p>
          </div>
        </Card>

        {/* ── Network / Outbound Proxy ────────────────────────────── */}
        <Card>
          <div className="flex items-center gap-3 mb-4">
            <div className="size-10 rounded-lg bg-purple-500/10 text-purple-700 dark:text-purple-400 flex items-center justify-center shrink-0">
              <span aria-hidden="true" className="material-symbols-outlined text-[20px]">wifi</span>
            </div>
            <h3 className="text-base sm:text-lg font-semibold">Network</h3>
          </div>

          <div className="flex flex-col gap-4">
            <div className="flex items-start sm:items-center justify-between gap-4">
              <div className="flex-1 min-w-0">
                <p className="font-medium text-sm">Outbound Proxy</p>
                <p className="text-xs text-muted-soft">
                  Enable proxy for OAuth and provider outbound requests
                </p>
              </div>
              <Toggle
                checked={outboundProxyEnabled}
                onChange={() => updateProxyEnabled(!outboundProxyEnabled)}
                disabled={settingsUnavailable || proxyLoading}
              />
            </div>

            {outboundProxyEnabled && (
              <form
                onSubmit={updateProxyConfig}
                className="flex flex-col gap-4 pt-2 border-t border-hairline-soft"
              >
                <div className="flex flex-col gap-2">
                  <label className="font-medium text-sm">Proxy URL</label>
                  <Input
                    placeholder="http://127.0.0.1:7897"
                    value={proxyForm.outboundProxyUrl}
                    onChange={(e) => setProxyForm((p) => ({ ...p, outboundProxyUrl: e.target.value }))}
                    disabled={settingsUnavailable || proxyLoading}
                  />
                  <p className="text-xs text-muted-soft">
                    Leave empty to inherit the existing environment proxy (if any).
                  </p>
                </div>

                <div className="flex flex-col gap-2 pt-2 border-t border-hairline-soft">
                  <label className="font-medium text-sm">No Proxy</label>
                  <Input
                    placeholder="localhost,127.0.0.1"
                    value={proxyForm.outboundNoProxy}
                    onChange={(e) => setProxyForm((p) => ({ ...p, outboundNoProxy: e.target.value }))}
                    disabled={settingsUnavailable || proxyLoading}
                  />
                  <p className="text-xs text-muted-soft">
                    Comma-separated hostnames or domains to bypass the proxy.
                  </p>
                </div>

                <div className="pt-2 border-t border-hairline-soft flex flex-col sm:flex-row items-stretch sm:items-center gap-2">
                  <Button
                    type="button"
                    variant="secondary"
                    loading={proxyTestLoading}
                    disabled={settingsUnavailable || proxyLoading}
                    onClick={testOutboundProxy}
                    className="w-full sm:w-auto"
                  >
                    Test proxy URL
                  </Button>
                  <Button type="submit" variant="primary" loading={proxyLoading} className="w-full sm:w-auto">
                    Apply
                  </Button>
                </div>
              </form>
            )}

            <StatusAlert status={proxyStatus} />
          </div>
        </Card>

        {/* ── Pricing ─────────────────────────────────────────────── */}
        <Card className="p-4 sm:p-5">
          <div className="flex items-center gap-3 mb-3">
            <div className="size-9 rounded-lg bg-primary/10 flex items-center justify-center text-primary shrink-0">
              <span aria-hidden="true" className="material-symbols-outlined text-[20px]">payments</span>
            </div>
            <h3 className="text-base sm:text-lg font-semibold">Pricing</h3>
          </div>
          <p className="text-xs sm:text-sm text-muted-soft mb-3">
            Configure per-model rates used for cost tracking on the Usage page.
          </p>
          <a
            href="/dashboard/settings/pricing"
            className="inline-flex items-center gap-1.5 text-sm font-medium text-primary hover:underline"
          >
            Open Pricing Settings
            <span aria-hidden="true" className="material-symbols-outlined text-[16px]">arrow_forward</span>
          </a>
        </Card>

        {/* ── Observability ────────────────────────────────────────── */}
        <Card>
          <div className="flex items-center gap-3 mb-4">
            <div className="size-10 rounded-lg bg-orange-500/10 text-orange-800 dark:text-orange-400 flex items-center justify-center shrink-0">
              <span aria-hidden="true" className="material-symbols-outlined text-[20px]">monitoring</span>
            </div>
            <h3 className="text-base sm:text-lg font-semibold">Observability</h3>
          </div>
          <div className="flex items-start sm:items-center justify-between gap-4">
            <div className="flex-1 min-w-0">
              <p className="font-medium text-sm">Enable Request Logging</p>
              <p className="text-xs text-muted-soft">
                Record request details for inspection in the console log view
              </p>
            </div>
            <Toggle checked={observabilityEnabled} onChange={updateObservability} disabled={settingsUnavailable} />
          </div>
        </Card>

        {/* ── Database Management ──────────────────────────────────── */}
        <Card>
          <div className="flex items-center gap-3 mb-4">
            <div className="size-10 rounded-lg bg-teal-500/10 text-teal-800 dark:text-teal-400 flex items-center justify-center shrink-0">
              <span aria-hidden="true" className="material-symbols-outlined text-[20px]">database</span>
            </div>
            <h3 className="text-base sm:text-lg font-semibold">Database</h3>
          </div>
          <div className="flex flex-col gap-4">
            <p className="text-xs sm:text-sm text-muted-soft">
              Export your entire database as JSON, or restore from a previous backup file.
            </p>

            <div className="flex flex-col sm:flex-row gap-2">
              <Button
                variant="secondary"
                icon="download"
                onClick={requestExportDatabase}
                loading={dbLoading}
                className="w-full sm:w-auto"
              >
                Download Backup
              </Button>
              <Button
                variant="outline"
                icon="upload"
                onClick={() => importFileRef.current?.click()}
                disabled={dbLoading}
                className="w-full sm:w-auto"
              >
                Import Backup
              </Button>
              <input
                ref={importFileRef}
                type="file"
                accept="application/json,.json"
                className="hidden"
                onChange={handleImportDatabase}
              />
            </div>

            <StatusAlert status={dbStatus} />
          </div>
        </Card>

        {/* ── Account actions ─────────────────────────────────────── */}
        <div className="flex flex-col sm:flex-row gap-2">
          <Button
            variant="outline"
            fullWidth
            icon="power_settings_new"
            onClick={() => setShutdownOpen(true)}
            className="text-[color:var(--color-danger)] border-[color:var(--color-danger)]/40 hover:bg-[color:var(--color-danger)]/10 hover:border-[color:var(--color-danger)]/60"
          >
            Shutdown
          </Button>
          <Button variant="outline" fullWidth icon="logout" onClick={handleLogout}>
            Logout
          </Button>
        </div>

        {/* ── App Info ────────────────────────────────────────────── */}
        <div className="text-center text-xs sm:text-sm text-muted-soft py-4">
          <p>
            {APP_CONFIG.name} v{currentVersion}
          </p>
          <p className="mt-1">Local Mode &mdash; All data stored on your machine</p>
        </div>
      </div>

      <LanguageSwitcher
        hideTrigger
        isOpen={langOpen}
        onClose={() => {
          setLangOpen(false);
          setLocale(getLocaleFromCookie());
        }}
      />

      <ConfirmModal
        isOpen={shutdownOpen}
        onClose={() => setShutdownOpen(false)}
        onConfirm={handleShutdown}
        title="Shutdown Server"
        message="Are you sure you want to stop the proxy server?"
        confirmText="Shutdown"
        cancelText="Cancel"
        variant="danger"
        loading={isShuttingDown}
      />

      <Modal
        isOpen={dbAuth.open}
        onClose={() => setDbAuth({ open: false, mode: "", password: "" })}
        title="Confirm Password"
        size="sm"
        footer={
          <>
            <Button
              variant="ghost"
              onClick={() => setDbAuth({ open: false, mode: "", password: "" })}
              disabled={dbLoading}
            >
              Cancel
            </Button>
            <Button
              variant="primary"
              onClick={() => void handleDbAuthConfirm()}
              loading={dbLoading}
              disabled={!dbAuth.password}
            >
              Confirm
            </Button>
          </>
        }
      >
        <p className="text-text-muted mb-3 text-sm">
          Enter your current password to{" "}
          {dbAuth.mode === "export" ? "export" : "import"} the database.
        </p>
        <Input
          type="password"
          value={dbAuth.password}
          onChange={(e) => setDbAuth((s) => ({ ...s, password: e.target.value }))}
          onKeyDown={(e) => {
            if (e.key === "Enter" && dbAuth.password) void handleDbAuthConfirm();
          }}
          placeholder="Current password"
          autoFocus
        />
      </Modal>
    </div>
  );
}
