"use client";

import { useState, useCallback, useRef } from "react";

/**
 * Polite live-region announcer for clipboard feedback.
 *
 * Copy buttons only swap their icon/label to "Copied" — a visual change
 * screen readers do not announce (the button's accessible name often
 * stays "Copy", and even when the label text changes, nothing marks it
 * as a live region). One shared visually-hidden role="status" node is
 * appended to <body> on first use and reused for every copy, so all
 * useCopyToClipboard callers (and the two tool cards that write to the
 * clipboard directly) announce without each rendering its own region.
 *
 * data-live-region marks it exempt from useDialogFocus's inert
 * background: copying from inside a modal must still announce even
 * though the announcer lives outside the dialog.
 */
let announcer: HTMLDivElement | null = null;
let announceTimer: ReturnType<typeof setTimeout> | null = null;

export function announceCopy(message: string = "Copied"): void {
  if (typeof document === "undefined") return;
  if (!announcer || !document.contains(announcer)) {
    announcer = document.createElement("div");
    announcer.setAttribute("role", "status");
    announcer.setAttribute("aria-live", "polite");
    announcer.setAttribute("aria-atomic", "true");
    announcer.setAttribute("data-live-region", "true");
    // Inline visually-hidden styles: the node is created imperatively,
    // so it must not depend on a utility class surviving CSS pruning.
    announcer.style.cssText =
      "position:absolute;width:1px;height:1px;padding:0;margin:-1px;" +
      "overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border:0";
    document.body.appendChild(announcer);
  }
  // Clear first, then set on a later tick, so copying the same thing
  // twice re-announces instead of being a no-op text change.
  announcer.textContent = "";
  if (announceTimer) clearTimeout(announceTimer);
  const node = announcer;
  announceTimer = setTimeout(() => {
    node.textContent = message;
  }, 30);
}

/**
 * Hook for copy to clipboard with feedback
 * @param resetDelay - Time in ms before resetting copied state (default: 2000)
 * @returns {{ copied: string|null, copy: (text: string, id?: string) => void }}
 */
export function useCopyToClipboard(resetDelay: number = 2000) {
  const [copied, setCopied] = useState<string | null>(null);
  const timeoutRef = useRef<NodeJS.Timeout | null>(null);

  const copy = useCallback((text: string, id: string = "default") => {
    const write = async () => {
      if (navigator?.clipboard?.writeText) {
        await navigator.clipboard.writeText(text);
      } else {
        const textarea = document.createElement("textarea");
        textarea.value = text;
        textarea.style.position = "fixed";
        textarea.style.opacity = "0";
        document.body.appendChild(textarea);
        textarea.select();
        const ok = document.execCommand("copy");
        document.body.removeChild(textarea);
        if (!ok) throw new Error("copy command rejected");
      }
    };
    // Only claim success (icon swap + announcement) once the write
    // actually lands; a rejected clipboard permission used to show
    // "Copied" anyway.
    write().then(
      () => {
        setCopied(id);
        announceCopy();
        if (timeoutRef.current) {
          clearTimeout(timeoutRef.current);
        }
        timeoutRef.current = setTimeout(() => {
          setCopied(null);
        }, resetDelay);
      },
      () => announceCopy("Copy failed"),
    );
  }, [resetDelay]);

  return { copied, copy };
}
