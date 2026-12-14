"use client";

import { useState, useEffect } from "react";
import { cn } from "@/shared/utils/cn";
import { APP_CONFIG, GITHUB_CONFIG, UPDATER_CONFIG, fetchRuntimeVersionWithRetry } from "@/shared/constants/config";
import { buildUpdateGuidance } from "@/shared/utils/updateGuidance";
import { MEDIA_PROVIDER_KINDS } from "@/shared/constants/providers";
import { useCopyToClipboard } from "@/shared/hooks/useCopyToClipboard";
import AnthropicSpike from "./AnthropicSpike";
import { ConfirmModal } from "./Modal";
import { useNotificationStore } from "@/store/notificationStore";
import { useSettingsStore } from "@/store/settingsStore";
import { translate } from "@/i18n/runtime";
import NineRemotePromoModal from "./NineRemotePromoModal";

/**
 * Shared style strings for sidebar nav items. The active treatment tints the
 * whole row coral; inactive rows recolour their glyph on hover, so the current
 * section reads without a separate rail marker.
 */
const NAV_ITEM_BASE =
  "relative flex items-center gap-3 px-3 py-1 rounded-lg transition-all group";
const NAV_ITEM_ACTIVE = "bg-primary/10 text-primary";
const NAV_ITEM_INACTIVE = "text-text-muted hover:bg-surface-2 hover:text-text-main";

const NAV_ITEM_NESTED_BASE =
  "relative flex items-center gap-3 px-4 py-1 rounded-lg transition-all group";
const NAV_ITEM_NESTED_ACTIVE = "bg-primary/10 text-primary";

const VISIBLE_MEDIA_KINDS = ["embedding", "image", "video", "tts", "stt", "systemone"];
// Combined entry: webSearch + webFetch share one page at /dashboard/media-providers/web
const COMBINED_WEB_ITEM = { id: "web", label: "Web Fetch & Search", icon: "travel_explore", href: "/dashboard/media-providers/web" };

interface NavItem {
  href: string;
  label: string;
  icon: string;
}

const navItems: NavItem[] = [
  { href: "/dashboard/endpoint", label: "Endpoint & Key", icon: "api" },
  { href: "/dashboard/providers", label: "Providers", icon: "dns" },
  { href: "/dashboard/combos", label: "Combo & Vision Adapter", icon: "layers" },
  { href: "/dashboard/usage", label: "Usage", icon: "bar_chart" },
  { href: "/dashboard/quota", label: "Quota Tracker", icon: "data_usage" },
  { href: "/dashboard/token-saver", label: "Token Saver", icon: "savings" },
  { href: "/dashboard/cli-tools", label: "CLI Tools", icon: "terminal" },
];

const debugItems: NavItem[] = [
  { href: "/dashboard/console-log", label: "Console Log", icon: "terminal" },
  { href: "/dashboard/translator", label: "Translator", icon: "translate" },
];

const systemItems: NavItem[] = [
  { href: "/dashboard/proxy-pools", label: "Proxy Pools", icon: "lan" },
  { href: "/dashboard/skills", label: "Skills", icon: "extension" },
];

interface SidebarProps {
  onClose?: () => void;
}

export default function Sidebar({ onClose }: SidebarProps) {
  const [pathname, setPathname] = useState(() =>
    typeof window !== "undefined" ? window.location.pathname : ""
  );

  useEffect(() => {
    setPathname(window.location.pathname);
  }, []);

  const [mediaOpen, setMediaOpen] = useState(false);
  const [showRemoteModal, setShowRemoteModal] = useState(false);
  const [currentVersion, setCurrentVersion] = useState(APP_CONFIG.version);
  const [updateInfo, setUpdateInfo] = useState<{ latestVersion: string } | null>(null);
  const [showUpdateModal, setShowUpdateModal] = useState(false);
  const notify = useNotificationStore();
  const [enableTranslator, setEnableTranslator] = useState(false);
  const { copied, copy } = useCopyToClipboard(2000);

  const INSTALL_CMD =
    UPDATER_CONFIG.installCmdLatest || UPDATER_CONFIG.installCmd;

  useEffect(() => {
    useSettingsStore.getState().fetchSettings()
      .then(data => { if (data?.enableTranslator) setEnableTranslator(true); })
      .catch(() => {});
  }, []);

  // Sync displayed binary version and check for updates on mount.
  // Retries briefly while the server's latest-version check is
  // still unknown (dashboard opened in the first seconds after
  // startup, before the server warm-up lands) so the update
  // banner shows on first load, not only after a reload. Offline
  // / opted-out servers just exhaust the bounded retries silently.
  useEffect(() => {
    let active = true;
    void fetchRuntimeVersionWithRetry({
      shouldContinue: () => active,
      onResult: (data) => {
        if (!active || !data) return;
        if (data.currentVersion) {
          setCurrentVersion(data.currentVersion);
        }
        if (data.hasUpdate && data.latestVersion) {
          setUpdateInfo({ latestVersion: data.latestVersion });
        }
      },
    });
    return () => {
      active = false;
    };
  }, []);

  const isActive = (href: string) => {
    if (href === "/dashboard/endpoint") {
      return (
        pathname === "/dashboard" ||
        pathname === "/" ||
        pathname.startsWith("/dashboard/endpoint")
      );
    }
    return pathname.startsWith(href);
  };

  // U2: /api/version/update is production-gated with no status port
  // to poll, so the modal only surfaces the CLI update commands — it
  // must not promise a tracked in-app install.
  const updateGuidance = buildUpdateGuidance(
    updateInfo?.latestVersion,
    currentVersion,
  );
  const handleCopyUpdateCommand = () => {
    copy(updateGuidance.applyCmd);
    setShowUpdateModal(false);
    notify.success(
      translate('Copied "{0}" — run it in a terminal, then restart OpenProxy.', updateGuidance.applyCmd),
    );
  };

  return (
    <>
      <aside className="flex w-72 flex-col border-r border-border-subtle bg-vibrancy backdrop-blur-xl transition-colors duration-300 min-h-full">
        {/* Traffic lights */}
        <div className="flex items-center gap-2 px-6 pt-5 pb-2">
          <div className="w-3 h-3 rounded-full bg-[#FF5F56]" />
          <div className="w-3 h-3 rounded-full bg-[#FFBD2E]" />
          <div className="w-3 h-3 rounded-full bg-[#27C93F]" />
        </div>

        {/* Editorial wordmark — spike-mark glyph + serif headline */}
        <div className="px-6 py-4 flex flex-col gap-2">
          <a href="/dashboard" className="flex items-center gap-3 group">
            <div className="flex items-center justify-center size-9 rounded-mini-md bg-surface-card border border-hairline">
              <AnthropicSpike size={20} className="text-brand-coral" ariaLabel="OpenProxy mark" />
            </div>
            <div className="flex flex-col leading-tight">
              <p className="font-serif text-[22px] font-normal tracking-[-0.02em] text-ink">
                {APP_CONFIG.name}
              </p>
              <span className="text-[11px] text-muted-soft tracking-wide">
                v{currentVersion}
              </span>
            </div>
          </a>
          {updateInfo && (
            <div className="flex flex-col gap-1.5 rounded p-1 -m-1">
              <span className="text-xs font-semibold text-green-800 dark:text-amber-500">
                ↑ New version available: v{updateInfo.latestVersion}
              </span>
              <div className="flex items-center gap-2">
                <button
                  onClick={() => setShowUpdateModal(true)}
                  className="px-2 py-1 rounded bg-green-700 hover:bg-green-800 dark:bg-amber-400 dark:hover:bg-amber-300 text-white dark:text-amber-950 text-[11px] font-semibold transition-colors cursor-pointer"
                >
                  How to update
                </button>
                <button
                  onClick={() => copy(INSTALL_CMD)}
                  title="Copy install command"
                  className="flex-1 text-left hover:opacity-80 transition-opacity cursor-pointer min-w-0"
                >
                  <code className="block text-[10px] text-green-800 dark:text-amber-400 font-mono truncate">
                    {copied ? "✓ copied!" : INSTALL_CMD}
                  </code>
                </button>
              </div>
            </div>
          )}
        </div>

        {/* Navigation */}
        <nav aria-label="Dashboard" className="flex-1 px-4 py-2 space-y-0.5 overflow-y-auto custom-scrollbar">
          {navItems.map((item) => (
            <a
              key={item.href}
              href={item.href}
              onClick={onClose}
              aria-current={isActive(item.href) ? "page" : undefined}
              className={cn(
                NAV_ITEM_BASE,
                isActive(item.href) ? NAV_ITEM_ACTIVE : NAV_ITEM_INACTIVE,
              )}
            >
              <span aria-hidden="true"
                className={cn(
                  "material-symbols-outlined text-[18px]",
                  isActive(item.href) ? "fill-1" : "group-hover:text-primary transition-colors"
                )}
              >
                {item.icon}
              </span>
              <span className="text-[13px] font-medium">{item.label}</span>
            </a>
          ))}

          {/* System section */}
          <div className="pt-4 mt-2 space-y-0.5">
            <p className="px-4 type-caption-uppercase text-muted-soft mb-2">
              System
            </p>

            {/* Media Providers accordion */}
            <button
              type="button"
              onClick={() => setMediaOpen((v) => !v)}
              aria-expanded={mediaOpen}
              className={cn(
                NAV_ITEM_BASE,
                "w-full text-left",
                pathname.startsWith("/dashboard/media-providers")
                  ? NAV_ITEM_ACTIVE
                  : NAV_ITEM_INACTIVE,
              )}
            >
              <span aria-hidden="true" className="material-symbols-outlined text-[18px]">perm_media</span>
              <span className="text-[13px] font-medium flex-1 text-left">Media Providers</span>
              <span aria-hidden="true" className="material-symbols-outlined text-[14px] transition-transform" style={{ transform: mediaOpen ? "rotate(180deg)" : "rotate(0deg)" }}>
                expand_more
              </span>
            </button>
            {mediaOpen && (
              <div className="pl-4">
                {MEDIA_PROVIDER_KINDS.filter((k) => VISIBLE_MEDIA_KINDS.includes(k.id)).map((kind) => (
                  <a
                    key={kind.id}
                    href={`/dashboard/media-providers/${kind.id}`}
                    onClick={onClose}
                    aria-current={pathname.startsWith(`/dashboard/media-providers/${kind.id}`) ? "page" : undefined}
                    className={cn(
                      NAV_ITEM_NESTED_BASE,
                      pathname.startsWith(`/dashboard/media-providers/${kind.id}`)
                        ? NAV_ITEM_NESTED_ACTIVE
                        : NAV_ITEM_INACTIVE,
                    )}
                  >
                    <span aria-hidden="true" className="material-symbols-outlined text-[16px]">{kind.icon}</span>
                    <span className="text-[13px]">{kind.label}</span>
                  </a>
                ))}
                <a
                  key={COMBINED_WEB_ITEM.id}
                  href={COMBINED_WEB_ITEM.href}
                  onClick={onClose}
                  aria-current={pathname.startsWith(COMBINED_WEB_ITEM.href) ? "page" : undefined}
                  className={cn(
                    NAV_ITEM_NESTED_BASE,
                    pathname.startsWith(COMBINED_WEB_ITEM.href)
                      ? NAV_ITEM_NESTED_ACTIVE
                      : NAV_ITEM_INACTIVE,
                  )}
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-[16px]">{COMBINED_WEB_ITEM.icon}</span>
                  <span className="text-[13px]">{COMBINED_WEB_ITEM.label}</span>
                </a>
              </div>
            )}

            {systemItems.map((item) => (
              <a
                key={item.href}
                href={item.href}
                onClick={onClose}
                aria-current={isActive(item.href) ? "page" : undefined}
                className={cn(
                  NAV_ITEM_BASE,
                  isActive(item.href) ? NAV_ITEM_ACTIVE : NAV_ITEM_INACTIVE,
                )}
              >
                <span aria-hidden="true"
                  className={cn(
                    "material-symbols-outlined text-[18px]",
                    isActive(item.href) ? "fill-1" : "group-hover:text-primary transition-colors"
                  )}
                >
                  {item.icon}
                </span>
                <span className="text-[13px] font-medium">{item.label}</span>
              </a>
            ))}

            {/* Debug items (inside System section, before Settings) */}
            {debugItems.map((item) => {
              const show = item.href !== "/dashboard/translator" || enableTranslator;
              return show ? (
                <a
                  key={item.href}
                  href={item.href}
                  onClick={onClose}
                  aria-current={isActive(item.href) ? "page" : undefined}
                  className={cn(
                    NAV_ITEM_BASE,
                    isActive(item.href) ? NAV_ITEM_ACTIVE : NAV_ITEM_INACTIVE,
                  )}
                >
                  <span aria-hidden="true"
                    className={cn(
                      "material-symbols-outlined text-[18px]",
                      isActive(item.href) ? "fill-1" : "group-hover:text-primary transition-colors"
                    )}
                  >
                    {item.icon}
                  </span>
                  <span className="text-[13px] font-medium">{item.label}</span>
                </a>
              ) : null;
            })}

            {/* 9Remote */}
            <button
              onClick={() => setShowRemoteModal(true)}
              className={cn(
                NAV_ITEM_BASE,
                "w-full text-left",
                NAV_ITEM_INACTIVE,
              )}
            >
              <span aria-hidden="true" className="material-symbols-outlined text-[18px] group-hover:text-primary transition-colors">
                computer
              </span>
              <span className="text-[13px] font-medium">9Remote</span>
            </button>

            {/* 9English */}
            <a
              href="https://9english.net/"
              target="_blank"
              rel="noreferrer"
              onClick={onClose}
              className={cn(
                NAV_ITEM_BASE,
                "w-full",
                NAV_ITEM_INACTIVE,
              )}
            >
              <span aria-hidden="true" className="material-symbols-outlined text-[18px] group-hover:text-primary transition-colors">
                translate
              </span>
              <span className="text-[13px] font-medium">9English</span>
            </a>

            {/* Settings */}
            <a
              href="/dashboard/profile"
              onClick={onClose}
              aria-current={isActive("/dashboard/profile") ? "page" : undefined}
              className={cn(
                NAV_ITEM_BASE,
                isActive("/dashboard/profile") ? NAV_ITEM_ACTIVE : NAV_ITEM_INACTIVE,
              )}
            >
              <span aria-hidden="true"
                className={cn(
                  "material-symbols-outlined text-[18px]",
                  isActive("/dashboard/profile") ? "fill-1" : "group-hover:text-primary transition-colors"
                )}
              >
                settings
              </span>
              <span className="text-[13px] font-medium">Settings</span>
            </a>
          </div>
        </nav>
      </aside>

      {/* Remote Promo Modal */}
      <NineRemotePromoModal isOpen={showRemoteModal} onClose={() => setShowRemoteModal(false)} />

      {/* Update guidance modal — informational only (see U2 note above) */}
      <ConfirmModal
        isOpen={showUpdateModal}
        onClose={() => setShowUpdateModal(false)}
        onConfirm={handleCopyUpdateCommand}
        title="Update OpenProxy"
        message={
          <span className="flex flex-col gap-3">
            <span>
              {updateGuidance.headline} {updateGuidance.body}
            </span>
            <code className="block rounded bg-black/5 dark:bg-white/5 px-3 py-2 text-xs font-mono whitespace-pre-wrap break-all">
              {updateGuidance.checkCmd}
              {"\n"}
              {updateGuidance.applyCmd}
            </code>
            <span className="text-xs">
              Or re-run the installer:{" "}
              <code className="font-mono break-all">{INSTALL_CMD}</code>
            </span>
            <a
              href={GITHUB_CONFIG.changelogUrl}
              target="_blank"
              rel="noreferrer"
              className="text-xs text-primary underline hover:opacity-80"
            >
              Release notes (changelog)
            </a>
          </span>
        }
        confirmText="Copy update command"
        cancelText="Close"
        variant="primary"
      />

    </>
  );
}

