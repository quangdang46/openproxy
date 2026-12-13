"use client";

import { useState, useEffect, useRef } from "react";
import { useNotificationStore } from "@/store/notificationStore";
import Sidebar from "../Sidebar";
import Header from "../Header";
import React from "react";
import { initializeApp } from "@/shared/services/initializeApp";
import { focusableIn, inertBackground } from "@/shared/hooks/useDialogFocus";

interface DashboardLayoutProps {
  children: React.ReactNode;
}

function getToastStyle(type: string) {
  if (type === "success") {
    return {
      wrapper: "border-green-500/30 bg-green-500/10 text-green-800 dark:text-green-400",
      icon: "check_circle",
    };
  }
  if (type === "error") {
    return {
      wrapper: "border-red-500/30 bg-red-500/10 text-red-700 dark:text-red-400",
      icon: "error",
    };
  }
  if (type === "warning") {
    return {
      wrapper: "border-amber-500/30 bg-amber-500/10 text-amber-800 dark:text-amber-400",
      icon: "warning",
    };
  }
  return {
    wrapper: "border-blue-500/30 bg-blue-500/10 text-blue-700 dark:text-blue-400",
    icon: "info",
  };
}

export default function DashboardLayout({ children }: DashboardLayoutProps) {
  const [sidebarOpen, setSidebarOpen] = useState(false);
  // `pathname` is the Header's React `key`, so a `useState("")` seed changes it
  // one frame after mount and React throws away the Header island it just built
  // (re-fetching /api/auth/status, repainting the bar) — the same "menu jump"
  // #dashboard-skeleton exists to hide. 9router reads `usePathname()`, which is
  // resolved before the first client render.
  const [pathname, setPathname] = useState(() =>
    typeof window !== "undefined" ? window.location.pathname : ""
  );

  useEffect(() => {
    setPathname(window.location.pathname);
    document.body.classList.add("dashboard-ready");
    // Resume tunnel/tailscale/MITM + client auto-ping tick (once per tab).
    initializeApp().catch((e) =>
      console.error("[DashboardLayout] initializeApp failed:", (e as Error).message),
    );
    return () => {
      document.body.classList.remove("dashboard-ready");
    };
  }, []);

  const mobileSidebarRef = useRef<HTMLDivElement>(null);
  const sidebarWasOpen = useRef(false);
  useEffect(() => {
    if (!sidebarOpen) {
      // Restore focus to the menu button when the drawer closes with
      // focus inside it (Escape / overlay), like modal dialogs do.
      if (sidebarWasOpen.current && mobileSidebarRef.current?.contains(document.activeElement)) {
        document.querySelector<HTMLElement>('[aria-label="Open menu"]')?.focus({ preventScroll: true });
      }
      sidebarWasOpen.current = false;
      return;
    }
    sidebarWasOpen.current = true;
    // The open drawer is a modal dialog (role/aria-modal below): make
    // the page behind it inert, like useDialogFocus does for modals.
    // The overlay (data-dialog-overlay) and toast stack
    // (data-live-region) stay live. Restored in cleanup, before the
    // closed-branch effect returns focus to the menu button.
    const restoreBackground = mobileSidebarRef.current
      ? inertBackground(mobileSidebarRef.current)
      : () => {};
    // Resizing/rotating to desktop hides the drawer (lg:hidden) but
    // would leave sidebarOpen — and now an inert <main> — behind.
    const desktop = window.matchMedia("(min-width: 1024px)");
    const onDesktop = () => {
      if (desktop.matches) setSidebarOpen(false);
    };
    desktop.addEventListener("change", onDesktop);
    // Move focus into the drawer so keyboard/SR users land on the nav
    // they just opened instead of staying behind the overlay. Deferred
    // a tick: the drawer's visibility transition still computes
    // `hidden` in the opening frame, and focus() on a hidden element
    // is a no-op.
    // Retry across the slide-in: a tap's synthesized mouse focus can
    // land on the menu button after the first attempt and steal it back.
    const focusTimers = [60, 180, 320, 460].map((ms) =>
      setTimeout(() => {
        const drawer = mobileSidebarRef.current;
        if (!drawer || drawer.contains(document.activeElement)) return;
        drawer
          .querySelector<HTMLElement>('a[href], button:not([disabled])')
          ?.focus({ preventScroll: true });
      }, ms),
    );
    const onKey = (e: KeyboardEvent) => {
      const drawer = mobileSidebarRef.current;
      if (!drawer) return;
      // A modal opened from inside the sidebar (update/promo) is the
      // topmost dialog: it owns Escape and the Tab trap, not us.
      if (drawer.querySelector('[role="dialog"]')) return;
      if (e.key === "Escape") {
        setSidebarOpen(false);
        return;
      }
      if (e.key !== "Tab") return;
      // Trap Tab inside the drawer (inert already blocks the page,
      // but focus would otherwise fall to <body>/browser chrome).
      const items = focusableIn(drawer);
      if (items.length === 0) return;
      const first = items[0];
      const last = items[items.length - 1];
      const active = document.activeElement;
      if (e.shiftKey && (active === first || !drawer.contains(active))) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && (active === last || !drawer.contains(active))) {
        e.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => {
      focusTimers.forEach(clearTimeout);
      document.removeEventListener("keydown", onKey);
      desktop.removeEventListener("change", onDesktop);
      restoreBackground();
    };
  }, [sidebarOpen]);

  const notifications = useNotificationStore((state) => state.notifications);
  const removeNotification = useNotificationStore((state) => state.removeNotification);

  return (
    <div className="flex h-screen w-full overflow-hidden bg-canvas">
      <a
        href="#main-content"
        className="sr-only focus:not-sr-only focus:absolute focus:left-4 focus:top-4 focus:z-[90] focus:rounded-lg focus:bg-surface focus:px-4 focus:py-2 focus:text-sm focus:font-medium focus:text-ink focus:shadow-lg"
      >
        Skip to main content
      </a>
      {/* data-live-region: exempt from dialog inert background so
          toasts raised from inside a modal still announce. */}
      <div data-live-region="true" className="fixed top-4 right-4 z-[80] flex w-[min(92vw,380px)] flex-col gap-2">
        {notifications.map((n) => {
          const style = getToastStyle(n.type);
          return (
            <div
              key={n.id}
              role={n.type === "error" ? "alert" : "status"}
              aria-atomic="true"
              className={`rounded-lg border px-3 py-2 shadow-lg backdrop-blur-sm ${style.wrapper}`}
            >
              <div className="flex items-start gap-2">
                <span aria-hidden="true" className="material-symbols-outlined text-[18px] leading-5">{style.icon}</span>
                <div className="min-w-0 flex-1">
                  {n.title ? <p className="text-xs font-semibold mb-0.5">{n.title}</p> : null}
                  <p className="text-xs whitespace-pre-wrap break-words">{n.message}</p>
                </div>
                {n.dismissible ? (
                  <button
                    type="button"
                    onClick={() => removeNotification(n.id)}
                    className="text-current/70 hover:text-current"
                    aria-label="Dismiss notification"
                  >
                    <span aria-hidden="true" className="material-symbols-outlined text-[16px]">close</span>
                  </button>
                ) : null}
              </div>
            </div>
          );
        })}
      </div>
      {/* Mobile sidebar overlay */}
      {sidebarOpen && (
        <div
          data-dialog-overlay="true"
          aria-hidden="true"
          className="fixed inset-0 z-40 bg-black/20 lg:hidden"
          onClick={() => setSidebarOpen(false)}
        />
      )}

      {/* Sidebar - Desktop */}
      <div className="hidden lg:contents">
        <Sidebar />
      </div>

      {/* Sidebar - Mobile */}
      <div
        ref={mobileSidebarRef}
        id="mobile-sidebar"
        // Modal-dialog semantics only while open; closed, the
        // invisible drawer is out of the tab order/a11y tree via
        // visibility and must not claim to be a dialog.
        role={sidebarOpen ? "dialog" : undefined}
        aria-modal={sidebarOpen ? "true" : undefined}
        aria-label={sidebarOpen ? "Dashboard navigation" : undefined}
        className={`fixed inset-y-0 left-0 z-50 transform lg:hidden transition-[transform,visibility] duration-300 ease-in-out ${
          sidebarOpen ? "translate-x-0 visible" : "-translate-x-full invisible"
        }`}
      >
        <Sidebar onClose={() => setSidebarOpen(false)} />
      </div>

      {/* Main content */}
      <main id="main-content" tabIndex={-1} className="flex flex-col flex-1 h-full min-w-0 relative transition-colors duration-300 isolate outline-none">
        {/* Faint grid background */}
        <div className="landing-grid absolute inset-0 pointer-events-none -z-10" aria-hidden="true" />
        <Header key={pathname} onMenuClick={() => setSidebarOpen(true)} menuExpanded={sidebarOpen} />
        <div className={`flex-1 overflow-y-auto custom-scrollbar ${pathname === "/dashboard/basic-chat" ? "" : "p-6 lg:p-10"} ${pathname === "/dashboard/basic-chat" ? "flex flex-col overflow-hidden" : ""}`}>
          <div className={`${pathname === "/dashboard/basic-chat" ? "flex-1 w-full h-full flex flex-col" : "max-w-7xl mx-auto"}`}>{children}</div>
        </div>
      </main>
    </div>
  );
}
