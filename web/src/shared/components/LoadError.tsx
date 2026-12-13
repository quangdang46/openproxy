"use client";

/**
 * LoadError — inline banner for a failed page-data fetch.
 *
 * A failed mount fetch must not render as an empty list / zeroed cards:
 * that reads as a real account state (the providers page established this
 * pattern). Pages show this instead of — or above, when stale data is
 * still on screen — their empty state, with a retry when the fetch can
 * simply be re-run.
 *
 * The retry label reuses the existing "Retry" literal so it goes through
 * the runtime i18n DOM translation like every other string; callers pass
 * messages that are likewise existing literals where possible.
 */
export default function LoadError({
  message,
  onRetry,
}: {
  message: string;
  onRetry?: () => void;
}) {
  return (
    <div
      role="alert"
      className="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-red-500/40 bg-red-500/5 px-4 py-3"
    >
      <span
        aria-hidden="true"
        className="material-symbols-outlined text-[20px] text-red-700 dark:text-red-400"
      >
        cloud_off
      </span>
      <p className="min-w-0 flex-1 text-sm text-red-700 dark:text-red-400">
        {message}
      </p>
      {onRetry && (
        <button
          type="button"
          onClick={onRetry}
          className="text-sm font-medium text-primary hover:underline"
        >
          Retry
        </button>
      )}
    </div>
  );
}
