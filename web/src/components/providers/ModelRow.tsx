import { CapacityBadges } from "@/shared/components";
import type { ModelCaps } from "@/shared/constants/models";

interface Model {
  id: string;
  name?: string;
}

interface ModelRowProps {
  model: Model;
  fullModel: string;
  alias?: string;
  copied?: string;
  onCopy: (fullModel: string, id: string) => void;
  testStatus?: "ok" | "error";
  isCustom?: boolean;
  isFree?: boolean;
  onDeleteAlias?: () => void;
  /** Disable built-in catalog model (9router parity). */
  onDisable?: () => void;
  onTest?: () => void;
  isTesting?: boolean;
  caps?: ModelCaps | null;
  thinkingSuffix?: string;
  /** Favorite (star) state + toggle, shared with ModelSelectModal. */
  isFavorite?: boolean;
  onToggleFavorite?: () => void;
}

export default function ModelRow({ model, fullModel, alias, copied, onCopy, testStatus, isCustom, isFree, onDeleteAlias, onDisable, onTest, isTesting, caps, thinkingSuffix, isFavorite, onToggleFavorite }: ModelRowProps): React.ReactNode {
  const borderColor = testStatus === "ok"
    ? "border-green-500/40"
    : testStatus === "error"
    ? "border-red-500/40"
    : "border-border";

  const iconColor = testStatus === "ok"
    ? "#22c55e"
    : testStatus === "error"
    ? "#ef4444"
    : undefined;

  const displayModel = thinkingSuffix ? `${fullModel}(${thinkingSuffix})` : fullModel;

  return (
    <div className={`group min-w-0 max-w-full rounded-lg border px-3 py-2 ${borderColor} hover:bg-sidebar/50`}>
      <div className="flex min-w-0 items-start gap-2 sm:items-center">
        {onToggleFavorite && (
          <button
            type="button"
            onClick={onToggleFavorite}
            className="shrink-0 rounded p-0.5 hover:bg-sidebar"
            title={isFavorite ? "Remove from favorites" : "Add to favorites"}
            aria-label={isFavorite ? "Remove from favorites" : "Add to favorites"}
          >
            <span aria-hidden="true" className={`material-symbols-outlined text-[16px] ${isFavorite ? "text-yellow-800 dark:text-yellow-400" : "text-text-muted"}`}>
              {isFavorite ? "star" : "star_outline"}
            </span>
          </button>
        )}
        <span aria-hidden="true"
          className="material-symbols-outlined shrink-0 text-base"
          style={iconColor ? { color: iconColor } : undefined}
        >
          {testStatus === "ok" ? "check_circle" : testStatus === "error" ? "cancel" : "smart_toy"}
        </span>
        <div className="flex min-w-0 flex-1 flex-col gap-1">
          <code className="max-w-[72vw] truncate rounded bg-sidebar px-1.5 py-0.5 font-mono text-xs text-text-muted sm:max-w-[360px]">{displayModel}</code>
          <span className="flex min-w-0 items-center text-[9px] gap-1 pl-1">
            {model.name && <span className="truncate text-[9px] italic text-text-muted/70">{model.name}</span>}
            <CapacityBadges caps={caps} colorOverride="text-text-muted/70" size={12} />
          </span>
        </div>
        {onTest && (
          <div className="relative shrink-0 group/btn">
            <button aria-label="Test model"
              onClick={onTest}
              disabled={isTesting}
              className={`rounded p-0.5 text-text-muted transition-opacity hover:bg-sidebar hover:text-primary ${isTesting ? "opacity-100" : "opacity-100 sm:opacity-0 sm:group-hover:opacity-100 sm:focus-visible:opacity-100 sm:group-focus-within:opacity-100"}`}
            >
              <span aria-hidden="true" className="material-symbols-outlined text-sm" style={isTesting ? { animation: "spin 1s linear infinite" } : undefined}>
                {isTesting ? "progress_activity" : "science"}
              </span>
            </button>
            <span className="pointer-events-none absolute mt-1 top-5 left-1/2 -translate-x-1/2 text-[10px] text-text-muted whitespace-nowrap opacity-0 group-hover/btn:opacity-100 transition-opacity">
              {isTesting ? "Testing..." : "Test"}
            </span>
          </div>
        )}
        <div className="relative shrink-0 group/btn">
          <button aria-label="Copy"
            onClick={() => onCopy(displayModel, `model-${model.id}`)}
            className="rounded p-0.5 text-text-muted hover:bg-sidebar hover:text-primary"
          >
            <span aria-hidden="true" className="material-symbols-outlined text-sm">
              {copied === `model-${model.id}` ? "check" : "content_copy"}
            </span>
          </button>
          <span className="pointer-events-none absolute mt-1 top-5 left-1/2 -translate-x-1/2 text-[10px] text-text-muted whitespace-nowrap opacity-0 group-hover/btn:opacity-100 transition-opacity">
            {copied === `model-${model.id}` ? "Copied!" : "Copy"}
          </span>
        </div>
        {isCustom && onDeleteAlias && (
          <button aria-label="Remove"
            onClick={onDeleteAlias}
            className="ml-auto rounded p-0.5 text-text-muted opacity-100 transition-opacity hover:bg-red-500/10 hover:text-red-700 dark:hover:text-red-400 sm:opacity-0 sm:group-hover:opacity-100 sm:focus-visible:opacity-100 sm:group-focus-within:opacity-100"
            title="Remove custom model"
          >
            <span aria-hidden="true" className="material-symbols-outlined text-sm">close</span>
          </button>
        )}
        {onDisable && (
          <button
            onClick={onDisable}
            className="ml-auto rounded p-0.5 text-text-muted opacity-100 transition-opacity hover:bg-red-500/10 hover:text-red-700 dark:hover:text-red-400 sm:opacity-0 sm:group-hover:opacity-100 sm:focus-visible:opacity-100 sm:group-focus-within:opacity-100"
            title="Disable model"
          >
            <span aria-hidden="true" className="material-symbols-outlined text-sm">block</span>
          </button>
        )}
      </div>
    </div>
  );
}
