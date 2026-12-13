"use client";

import { useState, useEffect, useRef } from "react";
import { Modal, Button } from "@/shared/components";

interface XiaomiMimoAuthModalProps {
  isOpen: boolean;
  onSuccess?: (connection: any) => void;
  onClose: () => void;
}

interface DetectResult {
  found?: boolean;
  apiKey?: string;
  uid?: string;
  baseUrl?: string;
  source?: string;
  mimoPassToken?: string | null;
  mimoUserId?: string | null;
  mimoCUserId?: string | null;
  error?: string;
}

/**
 * Xiaomi MiMo Auth Modal
 *
 * Desktop Plan = Xiaomi account weekly quota. Three ways in:
 *   1. Import local MiMo Desktop credentials (~/.local/share/mimocode/auth.json)
 *   2. Browser Login — server-side cookie-session login, no Desktop required;
 *      pick a MiMo account cluster (cn / sgp / ams / ru / in), sign in on the
 *      real account.xiaomi.com page relayed same-origin, and the captured
 *      passToken is stored per connection (weekly-quota credential).
 *   3. Browser OAuth (ECDH authorize/poll-status/exchange) fallback.
 * Reached only via the "Connect with OAuth" button — the API-key path uses the
 * standard Add API Key modal, since Xiaomi MiMo supports both auth modes.
 *
 * Ported from 9router `src/shared/components/XiaomiMimoAuthModal.js`
 * (cluster picker + session login at :20-26,130-225,345-389).
 * Backend: `GET /api/oauth/xiaomi-mimo/auto-import`,
 * `POST /api/oauth/xiaomi-mimo/api-key` (session-only import persists
 * mimoPassToken/mimoUserId/mimoCUserId/region),
 * `POST /api/oauth/xiaomi-mimo/login/start` +
 * `GET /api/oauth/xiaomi-mimo/login/status`, and the ECDH
 * `authorize|poll-status|exchange` routes.
 */

// Account clusters (9router XiaomiMimoAuthModal.js:20-26).
const CLUSTERS = [
  { id: "cn", name: "China (Mainland)", host: "mimo-server-cn" },
  { id: "sgp", name: "Singapore", host: "mimo-server-sgp" },
  { id: "ams", name: "Europe · Amsterdam", host: "mimo-server-ams" },
  { id: "ru", name: "Russia", host: "mimo-server-ru" },
  { id: "in", name: "India", host: "mimo-server-in" },
] as const;

type MimoRegion = (typeof CLUSTERS)[number]["id"];
export default function XiaomiMimoAuthModal({ isOpen, onSuccess, onClose }: XiaomiMimoAuthModalProps): React.ReactNode {
  const [phase, setPhase] = useState("detecting"); // detecting | found | not-found | importing | error
  const [detectResult, setDetectResult] = useState<DetectResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [oauthUrl, setOauthUrl] = useState<string | null>(null);
  const [oauthState, setOauthState] = useState<string | null>(null);

  // Server-side session login (Browser Login)
  const [showClusterModal, setShowClusterModal] = useState(false);
  const [sessBusy, setSessBusy] = useState(false);
  const [sessPolling, setSessPolling] = useState(false);
  const [sessError, setSessError] = useState<string | null>(null);
  const [sessPageUrl, setSessPageUrl] = useState<string | null>(null);
  const sessTimerRef = useRef<ReturnType<typeof setInterval> | null>(null);

  const stopSessionPoll = (): void => {
    if (sessTimerRef.current) {
      clearInterval(sessTimerRef.current);
      sessTimerRef.current = null;
    }
    setSessPolling(false);
  };

  useEffect(() => () => stopSessionPoll(), []);

  // Auto-detect local credentials when modal opens
  useEffect(() => {
    if (!isOpen) return;
    let cancelled = false;

    (async () => {
      setPhase("detecting");
      setError(null);
      setDetectResult(null);
      setOauthUrl(null);

      try {
        const res = await fetch("/api/oauth/xiaomi-mimo/auto-import");
        const data = await res.json();
        if (cancelled) return;

        if (data.found && data.apiKey) {
          setDetectResult(data);
          setPhase("found");
        } else {
          setPhase("not-found");
          setError(data.error || "Xiaomi MiMo Desktop credentials not found on this machine.");
        }
      } catch {
        if (!cancelled) {
          setPhase("not-found");
          setError("Failed to read local Xiaomi MiMo Desktop credentials.");
        }
      }
    })();

    return () => { cancelled = true; };
  }, [isOpen]);

  // Import the auto-detected key
  const handleImport = async (): Promise<void> => {
    if (!detectResult?.apiKey) return;
    setPhase("importing");
    setError(null);

    try {
      const res = await fetch("/api/oauth/xiaomi-mimo/api-key", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          apiKey: detectResult.apiKey,
          uid: detectResult.uid,
          baseUrl: detectResult.baseUrl,
          mimoPassToken: detectResult.mimoPassToken || null,
          mimoUserId: detectResult.mimoUserId || null,
          mimoCUserId: detectResult.mimoCUserId || null,
        }),
      });
      const data = await res.json();

      if (!res.ok || !data.success) {
        throw new Error(data.error || "Import failed");
      }

      onSuccess?.(data.connection);
      onClose();
    } catch (err) {
      setPhase("found");
      setError((err as Error).message);
    }
  };

  // Start browser OAuth fallback
  const handleStartOAuth = async (): Promise<void> => {
    setError(null);
    try {
      const state = crypto.randomUUID();
      const res = await fetch(`/api/oauth/xiaomi-mimo/authorize?state=${state}`);
      const data = await res.json();
      if (data.authorizeUrl) {
        setOauthUrl(data.authorizeUrl);
        setOauthState(data.state);
        window.open(data.authorizeUrl, "_blank", "width=600,height=700");
      } else {
        throw new Error(data.error || "Failed to start OAuth");
      }
    } catch (err) {
      setError((err as Error).message);
    }
  };

  // Poll OAuth result
  const handlePollOAuth = async (): Promise<void> => {
    if (!oauthState) return;
    setError(null);
    try {
      const res = await fetch(`/api/oauth/xiaomi-mimo/poll-status?state=${oauthState}`);
      const data = await res.json();

      if (data.status === "done" && data.result) {
        // Exchange to create the connection
        const exRes = await fetch("/api/oauth/xiaomi-mimo/exchange", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ state: oauthState }),
        });
        const exData = await exRes.json();
        if (exData.success) {
          onSuccess?.(exData.connection);
          onClose();
        } else {
          throw new Error(exData.error || "Exchange failed");
        }
      } else if (data.status === "error") {
        throw new Error(data.error || "OAuth failed");
      } else {
        setError("Authorization not completed yet. Finish in the browser, then click Check Again.");
      }
    } catch (err) {
      setError((err as Error).message);
    }
  };

  // Server-side login (account.xiaomi.com) for the chosen cluster.
  // Port of 9router XiaomiMimoAuthModal.js:131-189: start -> open the
  // same-origin login page -> poll login/status every 2.5s (14min cap) ->
  // persist the captured passToken via the session-only api-key import.
  const startSessionLogin = async (region: MimoRegion): Promise<void> => {
    setSessBusy(true);
    setSessError(null);
    setShowClusterModal(false);
    try {
      const res = await fetch("/api/oauth/xiaomi-mimo/login/start", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ region }),
      });
      const data = await res.json();
      if (!res.ok || !data.pageUrl) throw new Error(data.error || "Failed to start login");
      setSessPageUrl(data.pageUrl);
      window.open(data.pageUrl, "mimo-session-login", "width=500,height=760");
      setSessPolling(true);
      const startedAt = Date.now();
      sessTimerRef.current = setInterval(async () => {
        if (Date.now() - startedAt > 14 * 60 * 1000) {
          stopSessionPoll();
          setSessError("Login timed out. Please retry.");
          return;
        }
        try {
          const sres = await fetch(`/api/oauth/xiaomi-mimo/login/status?state=${data.state}`);
          const sd = await sres.json();
          if (sd.status === "pending") return;
          stopSessionPoll();
          if (sd.status !== "done") {
            setSessError(sd.error || "Login session expired — please retry.");
            return;
          }
          const save = await fetch("/api/oauth/xiaomi-mimo/api-key", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({
              apiKey: "",
              uid: sd.userId || null,
              mimoPassToken: sd.passToken,
              mimoUserId: sd.userId || null,
              mimoCUserId: sd.cUserId || null,
              region: sd.region || region,
            }),
          });
          const saved = await save.json();
          if (!save.ok || !saved.success) throw new Error(saved.error || "Failed to save credentials");
          onSuccess?.(saved.connection);
          onClose();
        } catch (err) {
          stopSessionPoll();
          setSessError((err as Error).message);
        }
      }, 2500);
    } catch (err) {
      setSessError((err as Error).message);
    } finally {
      setSessBusy(false);
    }
  };

  // The Browser Login card, shown in both the found and not-found states
  // (9router XiaomiMimoAuthModal.js:192-225).
  const renderServerLogin = (): React.ReactNode => (
    <div className="bg-card p-3 rounded-lg border border-border flex flex-col gap-2">
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-1.5">
          <span aria-hidden="true" className="material-symbols-outlined text-primary text-base">login</span>
          <span className="text-xs sm:text-sm font-semibold">Browser Login</span>
          <span className="text-[11px] text-text-muted">No Desktop required</span>
        </div>
        <span className="text-[11px] text-text-muted">Weekly quota</span>
      </div>
      {sessPolling ? (
        <div className="flex flex-col gap-1.5">
          <Button variant="outline" size="sm" fullWidth disabled>
            Waiting for login...
          </Button>
          {sessPageUrl && (
            <Button
              onClick={() => window.open(sessPageUrl, "mimo-session-login", "width=500,height=760")}
              variant="ghost"
              size="sm"
              fullWidth
            >
              Reopen login window
            </Button>
          )}
        </div>
      ) : (
        <Button onClick={() => setShowClusterModal(true)} variant="outline" size="sm" fullWidth disabled={sessBusy}>
          {sessBusy ? "Starting..." : "Choose cluster & sign in"}
        </Button>
      )}
      {sessError && <p role="alert" className="text-[11px] text-red-700 dark:text-red-400">{sessError}</p>}
    </div>
  );

  return (
    <Modal isOpen={isOpen} title="Connect Xiaomi MiMo" onClose={onClose}>
      <div className="flex flex-col gap-4">
        {/* Detecting */}
        {phase === "detecting" && (
          <div className="text-center py-6">
            <div className="size-16 mx-auto mb-4 rounded-full bg-primary/10 flex items-center justify-center">
              <span aria-hidden="true" className="material-symbols-outlined text-3xl text-primary animate-spin">
                progress_activity
              </span>
            </div>
            <h3 className="text-lg font-semibold mb-2">Reading local credentials...</h3>
            <p className="text-sm text-text-muted">
              Checking ~/.local/share/mimocode/auth.json
            </p>
          </div>
        )}

        {/* Found — one-click import */}
        {phase === "found" && detectResult && (
          <>
            <div className="bg-green-50 dark:bg-green-900/20 p-3 rounded-lg border border-green-200 dark:border-green-800">
              <div className="flex gap-2">
                <span aria-hidden="true" className="material-symbols-outlined text-green-800 dark:text-green-400">check_circle</span>
                <div className="text-sm text-green-800 dark:text-green-200">
                  <p className="font-medium">Xiaomi MiMo Desktop credentials found!</p>
                  <p className="mt-1 opacity-80">
                    UID: {detectResult.uid || "—"} · Source: {detectResult.source?.split(/[\\/]/).pop()}
                  </p>
                </div>
              </div>
            </div>

            {error && (
              <div role="alert" className="bg-red-50 dark:bg-red-900/20 p-3 rounded-lg border border-red-200 dark:border-red-800">
                <p className="text-sm text-red-700 dark:text-red-400">{error}</p>
              </div>
            )}

            <div className="flex gap-2">
              <Button onClick={handleImport} fullWidth>
                Connect with Local Credentials
              </Button>
              <Button onClick={onClose} variant="ghost" fullWidth>
                Cancel
              </Button>
            </div>

            <div className="relative my-1">
              <div className="absolute inset-0 flex items-center">
                <div className="w-full border-t border-border" />
              </div>
              <div className="relative flex justify-center text-xs text-text-muted">
                <span className="bg-card px-2">or</span>
              </div>
            </div>

            {renderServerLogin()}
          </>
        )}

        {/* Importing */}
        {phase === "importing" && (
          <div className="text-center py-6">
            <div className="size-16 mx-auto mb-4 rounded-full bg-primary/10 flex items-center justify-center">
              <span aria-hidden="true" className="material-symbols-outlined text-3xl text-primary animate-spin">
                progress_activity
              </span>
            </div>
            <h3 className="text-lg font-semibold mb-2">Connecting...</h3>
          </div>
        )}

        {/* Not found — offer OAuth fallback */}
        {phase === "not-found" && (
          <>
            <div className="bg-amber-50 dark:bg-amber-900/20 p-3 rounded-lg border border-amber-200 dark:border-amber-800">
              <div className="flex gap-2 items-start">
                <span aria-hidden="true" className="material-symbols-outlined text-amber-800 dark:text-amber-400">info</span>
                <div className="text-sm text-amber-800 dark:text-amber-200">
                  <p className="font-medium">Local credentials not found</p>
                  <p className="mt-1 opacity-80">{error}</p>
                  <p className="mt-2 opacity-80">
                    Make sure Xiaomi MiMo Desktop is installed and you are signed in, then retry.
                    Or sign in via browser below.
                  </p>
                </div>
              </div>
            </div>

            {!oauthUrl ? (
              <div className="flex gap-2">
                <Button
                  onClick={() => {
                    setPhase("detecting");
                    // Re-trigger detect
                    fetch("/api/oauth/xiaomi-mimo/auto-import")
                      .then((r) => r.json())
                      .then((data) => {
                        if (data.found && data.apiKey) {
                          setDetectResult(data);
                          setPhase("found");
                        } else {
                          setPhase("not-found");
                          setError(data.error || "Still not found.");
                        }
                      })
                      .catch(() => setPhase("not-found"));
                  }}
                  variant="outline"
                  fullWidth
                >
                  Retry Local Detect
                </Button>
                <Button onClick={handleStartOAuth} fullWidth>
                  Sign in via Browser
                </Button>
              </div>
            ) : (
              <div className="flex flex-col gap-2">
                <div className="bg-blue-50 dark:bg-blue-900/20 p-3 rounded-lg border border-blue-200 dark:border-blue-800">
                  <p className="text-sm text-blue-800 dark:text-blue-200">
                    Browser opened. Complete the Xiaomi sign-in, then click{" "}
                    <strong>Check Again</strong>.
                  </p>
                </div>
                <div className="flex gap-2">
                  <Button onClick={handlePollOAuth} fullWidth>
                    Check Again
                  </Button>
                  <Button onClick={onClose} variant="ghost" fullWidth>
                    Cancel
                  </Button>
                </div>
              </div>
            )}

            {renderServerLogin()}
          </>
        )}
      </div>

      {/* Cluster selection sub-modal (9router XiaomiMimoAuthModal.js:345-389) */}
      {showClusterModal && (
        <div className="fixed inset-0 z-[60] flex items-center justify-center p-4 bg-black/60 backdrop-blur-xs animate-in fade-in duration-150">
          <div className="relative w-full max-w-sm bg-card border border-border rounded-[14px] shadow-2xl p-5 flex flex-col gap-3.5 animate-in zoom-in-95 duration-150">
            <div className="flex items-center justify-between">
              <div className="flex items-center gap-2">
                <span aria-hidden="true" className="material-symbols-outlined text-primary text-lg">public</span>
                <h3 className="text-sm font-semibold">Select account cluster</h3>
              </div>
              <button aria-label="Close"
                type="button"
                onClick={() => setShowClusterModal(false)}
                className="text-text-muted hover:text-text-primary p-1 rounded-md transition-colors cursor-pointer"
              >
                <span aria-hidden="true" className="material-symbols-outlined text-lg">close</span>
              </button>
            </div>

            <p className="text-xs text-text-muted">Choose the region cluster of your Xiaomi account:</p>

            <div className="flex flex-col gap-2">
              {CLUSTERS.map((c) => (
                <button
                  key={c.id}
                  type="button"
                  onClick={() => startSessionLogin(c.id)}
                  className="p-3 rounded-lg border border-border hover:border-primary hover:bg-primary/5 transition-all text-left flex items-start gap-3 group cursor-pointer"
                >
                  <span aria-hidden="true" className="material-symbols-outlined text-primary mt-0.5">public</span>
                  <div className="flex-1 min-w-0">
                    <div className="text-sm font-semibold group-hover:text-primary transition-colors">
                      {c.name}
                    </div>
                    <div className="text-xs text-text-muted mt-0.5">{c.host}</div>
                  </div>
                </button>
              ))}
            </div>

            <Button onClick={() => setShowClusterModal(false)} variant="ghost" size="sm" fullWidth>
              Cancel
            </Button>
          </div>
        </div>
      )}
    </Modal>
  );
}
