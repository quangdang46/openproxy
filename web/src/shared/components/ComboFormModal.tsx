"use client";

import { useState, useEffect, useCallback } from "react";
import { Button, Modal, Input, ModelSelectModal } from "@/shared/components";
import { translate } from "@/i18n/runtime";

// Validate combo name: only a-z, A-Z, 0-9, -, _
const VALID_NAME_REGEX = /^[a-zA-Z0-9_.\-]+$/;

// Per-row result of the \`/api/combos/test-model\` ping. Kept in the
// edit modal's local state only; the backend doesn't persist it because
// "did this model just respond?" is meaningful for ~seconds, not across
// sessions.
type ModelTestStatus = "idle" | "testing" | "ok" | "failed";

interface ModelTestResult {
  status: ModelTestStatus;
  latencyMs?: number;
  error?: string;
}

// Snapshot of \`GET /api/combos/{id}/health\` - purely UI surface so the
// operator can see which members are currently auto-quarantined after a
// recent failure and how long until they get retried.
export interface ComboHealthEntry {
  model: string;
  remainingSeconds: number;
}

/**
 * Aggregated capability envelope emitted by `GET /api/combos` per combo
 * (9router `aggregateComboCapabilities`, commit 5c217d3; serialized by Rust
 * `capabilities_json`). Union fields are `any` across seats, `tools` is
 * `all`, `contextWindow` is min and `maxOutput` is max.
 */
interface ComboCapabilities {
  vision?: boolean;
  pdf?: boolean;
  audioInput?: boolean;
  videoInput?: boolean;
  imageOutput?: boolean;
  audioOutput?: boolean;
  search?: boolean;
  tools?: boolean;
  reasoning?: boolean;
  thinkingFormat?: string | null;
  thinkingCanDisable?: boolean | null;
  thinkingEffortSupported?: boolean;
  thinkingOffType?: string | null;
  forcedToolChoice?: boolean;
  thinkingRange?: { min?: number | null; max?: number | null } | null;
  contextWindow?: number;
  maxOutput?: number;
}

export interface Combo {
  id: string;
  name: string;
  models: string[];
  disabledModels?: string[];
  kind?: string;
  /** Server-computed aggregate capability envelope (absent when the combo
   * has no resolvable members). */
  capabilities?: ComboCapabilities;
}

export interface ComboFormProvider {
  id: string;
  provider: string;
  isActive?: boolean;
}

// Inline editable model item
interface ModelItemProps {
  index: number;
  model: string;
  isDragging: boolean;
  isDragOver: boolean;
  // Per-combo-member health state. `disabled` is the persisted manual
  // mute that the dispatcher enforces; `testResult` is transient state
  // from clicking the test icon; `quarantineSeconds` is how long the
  // server says the model is auto-quarantined after a recent failure.
  disabled: boolean;
  testResult: ModelTestResult;
  quarantineSeconds?: number;
  isFirst: boolean;
  isLast: boolean;
  onEdit: (newVal: string) => void;
  onToggleDisabled: () => void;
  onTest: () => void;
  onMoveUp: () => void;
  onMoveDown: () => void;
  onDragStart: (index: number) => void;
  onDragEnter: (index: number) => void;
  onDragEnd: () => void;
  onDrop: (index: number, from: number | null) => void;
  onRemove: () => void;
}

function ModelItem({
  index,
  model,
  isDragging,
  isDragOver,
  disabled,
  testResult,
  quarantineSeconds,
  isFirst,
  isLast,
  onEdit,
  onToggleDisabled,
  onTest,
  onMoveUp,
  onMoveDown,
  onDragStart,
  onDragEnter,
  onDragEnd,
  onDrop,
  onRemove,
}: ModelItemProps) {
  const [editing, setEditing] = useState<boolean>(false);
  const [draft, setDraft] = useState<string>(model);

  const commit = () => {
    const trimmed = draft.trim();
    if (trimmed && trimmed !== model) onEdit(trimmed);
    else setDraft(model); // revert if empty or unchanged
    setEditing(false);
  };

  const handleKeyDown = (e) => {
    if (e.key === "Enter") commit();
    if (e.key === "Escape") { setDraft(model); setEditing(false); }
  };

  return (
    <div
      draggable={!editing}
      onDragStart={(e) => {
        e.dataTransfer.effectAllowed = "move";
        e.dataTransfer.setData("text/plain", String(index));
        onDragStart(index);
      }}
      onDragEnter={(e) => {
        e.preventDefault();
        onDragEnter(index);
      }}
      onDragOver={(e) => {
        e.preventDefault();
        e.dataTransfer.dropEffect = "move";
      }}
      onDrop={(e) => {
        e.preventDefault();
        const fromStr = e.dataTransfer.getData("text/plain");
        const from = fromStr === "" ? NaN : Number(fromStr);
        onDrop(index, Number.isFinite(from) ? from : null);
      }}
      onDragEnd={onDragEnd}
      className={`group flex min-w-0 items-center gap-1.5 rounded-md px-2 py-1 transition-all ${
        disabled
          ? "bg-red-500/[0.05] hover:bg-red-500/[0.08] dark:bg-red-500/[0.08] dark:hover:bg-red-500/[0.12]"
          : "bg-black/[0.02] hover:bg-black/[0.04] dark:bg-white/[0.02] dark:hover:bg-white/[0.04]"
      } ${isDragging ? "opacity-40" : ""} ${
        isDragOver && !isDragging
          ? "ring-2 ring-primary/60 ring-offset-1 ring-offset-bg dark:ring-offset-canvas"
          : ""
      }`}
    >
      {/* Drag handle. Focusable and arrow-keyable so reordering is reachable
          without a mouse — model order IS the fallback priority. */}
      <span
        role="button"
        tabIndex={0}
        onKeyDown={(e) => {
          if (e.key === "ArrowUp") {
            e.preventDefault();
            onMoveUp();
          } else if (e.key === "ArrowDown") {
            e.preventDefault();
            onMoveDown();
          }
        }}
        aria-label={translate("Reorder {0}. Use arrow keys to move.", model)}
        className="material-symbols-outlined text-text-muted/70 cursor-grab active:cursor-grabbing text-[14px] shrink-0 hover:text-primary focus:outline-none focus:text-primary"
        title="Drag to reorder"
      >
        drag_indicator
      </span>

      {/* Index badge */}
      <span className="text-[10px] font-medium text-text-muted w-3 text-center shrink-0">{index + 1}</span>

      {/* Inline editable model value */}
      {editing ? (
        <input
          autoFocus
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onBlur={commit}
          onKeyDown={handleKeyDown}
          className="min-w-0 flex-1 rounded border border-primary/40 bg-white px-1.5 py-0.5 font-mono text-xs text-text-main outline-none dark:bg-black/20"
        />
      ) : (
        <div
          className={`min-w-0 flex-1 cursor-text truncate rounded px-1.5 py-0.5 font-mono text-xs hover:bg-black/5 dark:hover:bg-white/5 ${
            disabled ? "text-text-muted line-through" : "text-text-main"
          }`}
          onClick={() => setEditing(true)}
          title={disabled ? translate("{0} — disabled, never dispatched", model) : "Click to edit"}
        >
          {model}
        </div>
      )}

      {/* Test status badge (only shown after a test run) */}
      {testResult.status === "ok" && (
        <span
          className="inline-flex items-center gap-0.5 rounded bg-emerald-500/10 px-1 py-0.5 text-[10px] font-medium text-emerald-800 dark:text-emerald-400 shrink-0"
          title={translate("Last test ok in {0}ms", testResult.latencyMs)}
        >
          <span aria-hidden="true" className="material-symbols-outlined text-[10px]">check_circle</span>
          {testResult.latencyMs}ms
        </span>
      )}
      {testResult.status === "failed" && (
        <span
          className="inline-flex items-center gap-0.5 rounded bg-red-500/10 px-1 py-0.5 text-[10px] font-medium text-red-700 dark:text-red-400 shrink-0 max-w-[160px] truncate"
          title={testResult.error || "Test failed"}
        >
          <span aria-hidden="true" className="material-symbols-outlined text-[10px]">error</span>
          {testResult.error ? testResult.error.slice(0, 24) : "failed"}
        </span>
      )}

      {/* Auto-quarantine indicator (server-driven) */}
      {!disabled && quarantineSeconds !== undefined && quarantineSeconds > 0 && (
        <span
          className="inline-flex items-center gap-0.5 rounded bg-amber-500/10 px-1 py-0.5 text-[10px] font-medium text-amber-800 dark:text-amber-400 shrink-0"
          title={translate("Auto-quarantined after recent failure. Retries unlock in {0}s.", quarantineSeconds)}
        >
          <span aria-hidden="true" className="material-symbols-outlined text-[10px]">schedule</span>
          {quarantineSeconds}s
        </span>
      )}

      {/* Reorder */}
      <div className="flex shrink-0 items-center gap-0.5">
        <button aria-label="Move up"
          onClick={onMoveUp}
          disabled={isFirst}
          className={`p-0.5 rounded ${isFirst ? "text-text-muted/20 cursor-not-allowed" : "text-text-muted hover:text-primary hover:bg-black/5 dark:hover:bg-white/5"}`}
          title="Move up"
        >
          <span aria-hidden="true" className="material-symbols-outlined text-[12px]">arrow_upward</span>
        </button>
        <button aria-label="Move down"
          onClick={onMoveDown}
          disabled={isLast}
          className={`p-0.5 rounded ${isLast ? "text-text-muted/20 cursor-not-allowed" : "text-text-muted hover:text-primary hover:bg-black/5 dark:hover:bg-white/5"}`}
          title="Move down"
        >
          <span aria-hidden="true" className="material-symbols-outlined text-[12px]">arrow_downward</span>
        </button>
      </div>

      {/* Test */}
      <button
        onClick={(e) => {
          e.stopPropagation();
          onTest();
        }}
        disabled={testResult.status === "testing"}
        className={`p-0.5 rounded transition-all ${
          testResult.status === "testing"
            ? "text-primary animate-pulse"
            : "text-text-muted hover:text-primary hover:bg-primary/10"
        }`}
        title={testResult.status === "testing" ? "Testing…" : "Test this model"}
      >
        <span aria-hidden="true" className="material-symbols-outlined text-[12px]">
          {testResult.status === "testing" ? "progress_activity" : "speed"}
        </span>
      </button>

      {/* Mute / unmute */}
      <button
        onClick={(e) => {
          e.stopPropagation();
          onToggleDisabled();
        }}
        className={`p-0.5 rounded transition-all ${
          disabled
            ? "text-red-700 dark:text-red-400 hover:bg-red-500/10"
            : "text-text-muted hover:text-amber-800 dark:hover:text-amber-400 hover:bg-amber-500/10"
        }`}
        title={
          disabled
            ? "Re-enable this combo member"
            : "Disable — keep in list but never dispatch to it"
        }
      >
        <span aria-hidden="true" className="material-symbols-outlined text-[12px]">
          {disabled ? "block" : "visibility"}
        </span>
      </button>

      {/* Remove */}
      <button aria-label="Remove"
        onClick={onRemove}
        className="p-0.5 hover:bg-red-500/10 rounded text-text-muted hover:text-red-700 dark:hover:text-red-400 transition-all"
        title="Remove"
      >
        <span aria-hidden="true" className="material-symbols-outlined text-[12px]">close</span>
      </button>
    </div>
  );
}

interface ComboFormModalProps {
  isOpen: boolean;
  combo?: Combo | null;
  onClose: () => void;
  onSave: (data: { name: string; models: string[]; disabledModels?: string[] }) => void;
  activeProviders: ComboFormProvider[];
  kindFilter?: string | null;
  /** Auto-prepended to the combo name on save (9router parity). */
  forcePrefix?: string;
  title?: string;
}

export function ComboFormModal({ isOpen, combo, onClose, onSave, activeProviders, kindFilter = null, forcePrefix = "", title }: ComboFormModalProps) {
  // Initialize state with combo values - key prop on parent handles reset on remount.
  // With forcePrefix, strip it when editing so the user only edits the suffix.
  const [name, setName] = useState<string>(
    combo?.name
      ? (forcePrefix && combo.name.startsWith(forcePrefix) ? combo.name.slice(forcePrefix.length) : combo.name)
      : "",
  );
  const [models, setModels] = useState<string[]>(combo?.models || []);
  const [disabledModels, setDisabledModels] = useState<string[]>(combo?.disabledModels || []);
  const [showModelSelect, setShowModelSelect] = useState<boolean>(false);
  const [saving, setSaving] = useState<boolean>(false);
  const [nameError, setNameError] = useState<string>("");
  const [modelAliases, setModelAliases] = useState<Record<string, any>>({});
  const [dragIndex, setDragIndex] = useState<number | null>(null);
  const [dragOverIndex, setDragOverIndex] = useState<number | null>(null);
  // Map of `<model>` → last test result; local to this modal lifecycle.
  const [testResults, setTestResults] = useState<Record<string, ModelTestResult>>({});
  // Map of `<model>` → remaining auto-quarantine seconds (server-driven).
  const [quarantine, setQuarantine] = useState<Record<string, number>>({});

  const fetchModalData = async () => {
    try {
      const aliasesRes = await fetch("/api/models/alias");
      if (!aliasesRes.ok) return;
      const aliasesData = await aliasesRes.json();
      setModelAliases(aliasesData.aliases || {});
    } catch (error) {
      console.error("Error fetching modal data:", error);
    }
  };

  // Refresh combo health (auto-quarantine map) so the modal mirrors what
  // the dispatcher would do on the next request. We only do this in edit
  // mode — the create flow doesn't have an id to look up yet.
  const fetchHealth = useCallback(async () => {
    if (!combo?.id) return;
    try {
      const res = await fetch(`/api/combos/${combo.id}/health`);
      if (!res.ok) return;
      const data = await res.json();
      const next: Record<string, number> = {};
      for (const entry of data.quarantined || []) {
        next[entry.model] = entry.remainingSeconds;
      }
      setQuarantine(next);
    } catch {
      // silent
    }
  }, [combo?.id]);

  useEffect(() => {
    if (isOpen) {
      fetchModalData();
      fetchHealth();
    }
  }, [isOpen, fetchHealth]);

  const runTest = async (model: string) => {
    setTestResults((prev) => ({ ...prev, [model]: { status: "testing" } }));
    try {
      const res = await fetch("/api/combos/test-model", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ model }),
      });
      const data = await res.json();
      setTestResults((prev) => ({
        ...prev,
        [model]: {
          status: data.ok ? "ok" : "failed",
          latencyMs: data.latencyMs,
          error: data.error,
        },
      }));
    } catch (error) {
      setTestResults((prev) => ({
        ...prev,
        [model]: {
          status: "failed",
          error: error instanceof Error ? error.message : "Test failed",
        },
      }));
    }
  };

  const runTestAll = async () => {
    await Promise.all(models.map((model) => runTest(model)));
  };

  const clearQuarantine = async () => {
    if (!combo?.id) return;
    try {
      await fetch(`/api/combos/${combo.id}/health`, { method: "DELETE" });
      await fetchHealth();
    } catch (error) {
      console.error("Error clearing quarantine:", error);
    }
  };

  const toggleDisabled = (model: string) => {
    setDisabledModels((prev) =>
      prev.includes(model) ? prev.filter((m) => m !== model) : [...prev, model],
    );
  };

  const validateName = (value: string): boolean => {
    if (!value.trim()) {
      setNameError("Name is required");
      return false;
    }
    const full = forcePrefix + value;
    if (!VALID_NAME_REGEX.test(full)) {
      setNameError("Only letters, numbers, -, _ and . allowed");
      return false;
    }
    setNameError("");
    return true;
  };

  const handleNameChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    let value = e.target.value;
    // If user types prefix manually, strip it (we always prepend)
    if (forcePrefix && value.startsWith(forcePrefix)) value = value.slice(forcePrefix.length);
    setName(value);
    if (value) validateName(value);
    else setNameError("");
  };

  // Toggle in/out of combo so the modal can stay open while operators
  // pick several models, including unpicking ones added by mistake.
  const handleAddModel = (model: { value: string }) => {
    setModels((prev) =>
      prev.includes(model.value)
        ? prev.filter((m) => m !== model.value)
        : [...prev, model.value],
    );
  };

  const handleRemoveModel = (index: number) => {
    setModels(models.filter((_, i) => i !== index));
  };

  const handleReorder = (from: number, to: number) => {
    if (from === to || from < 0 || to < 0 || from >= models.length || to >= models.length) return;
    const next = [...models];
    const [moved] = next.splice(from, 1);
    next.splice(to, 0, moved);
    setModels(next);
  };

  const handleMoveUp = (index: number) => handleReorder(index, index - 1);

  const handleMoveDown = (index: number) => handleReorder(index, index + 1);

  const handleSave = async () => {
    if (!validateName(name)) return;
    setSaving(true);
    // Filter `disabledModels` down to only members that are still in the
    // configured list — anything removed via the trash icon shouldn't
    // linger in the disabled set on disk.
    const cleanedDisabled = disabledModels.filter((m) => models.includes(m));
    await onSave({ name: forcePrefix + name.trim(), models, disabledModels: cleanedDisabled });
    setSaving(false);
  };

  const isEdit = !!combo;
  const hasQuarantine = Object.keys(quarantine).length > 0;

  return (
    <>
      <Modal
        isOpen={isOpen}
        onClose={onClose}
        title={title || (isEdit ? "Edit Combo" : "Create Combo")}
        size="lg"
      >
        <div className="flex flex-col gap-3">
          {/* Name */}
          <div>
            {forcePrefix ? (
              <>
                <label className="text-sm font-medium mb-1 block">Combo Name</label>
                <div className="flex items-stretch">
                  <span className="inline-flex items-center px-2 rounded-l border border-r-0 border-black/10 dark:border-white/10 bg-black/[0.04] dark:bg-white/[0.04] text-text-muted font-mono text-sm">{forcePrefix}</span>
                  <input value={name} onChange={handleNameChange} placeholder="my-combo"
                    className="flex-1 min-w-0 rounded-r border border-black/10 dark:border-white/10 bg-white dark:bg-black/20 px-2 py-1.5 font-mono text-sm outline-none focus:border-primary" />
                </div>
                {nameError && <p role="alert" className="text-[11px] text-red-700 dark:text-red-400 mt-0.5">{nameError}</p>}
              </>
            ) : (
              <Input
                label="Combo Name"
                value={name}
                onChange={handleNameChange}
                placeholder="my-combo"
                error={nameError}
              />
            )}
            <p className="text-[10px] text-text-muted mt-0.5">
              {forcePrefix ? <>{translate('Auto-prefixed with "{0}".', forcePrefix)}{" "}</> : ""}Only letters, numbers, -, _ and . allowed
            </p>
          </div>

          {/* Models */}
          <div>
            <div className="flex items-center justify-between mb-1.5">
              <label className="text-sm font-medium block">Models</label>
              {models.length > 0 && (
                <div className="flex items-center gap-1">
                  {hasQuarantine && isEdit && (
                    <button
                      type="button"
                      onClick={clearQuarantine}
                      className="inline-flex items-center gap-1 rounded-md border border-amber-500/30 bg-amber-500/5 px-2 py-1 text-[11px] font-medium text-amber-800 hover:bg-amber-500/10 dark:text-amber-400"
                      title="Clear the auto-quarantine cooldowns so the dispatcher retries those members on the next request."
                    >
                      <span aria-hidden="true" className="material-symbols-outlined text-[12px]">refresh</span>
                      Clear cooldowns
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={runTestAll}
                    className="inline-flex items-center gap-1 rounded-md border border-primary/30 bg-primary/5 px-2 py-1 text-[11px] font-medium text-primary hover:bg-primary/10"
                    title="Ping every member with max_tokens=1 to spot broken ones quickly."
                  >
                    <span aria-hidden="true" className="material-symbols-outlined text-[12px]">speed</span>
                    Test all
                  </button>
                </div>
              )}
            </div>

            {models.length === 0 ? (
              <div className="text-center py-4 border border-dashed border-black/10 dark:border-white/10 rounded-lg bg-black/[0.01] dark:bg-white/[0.01]">
                <span aria-hidden="true" className="material-symbols-outlined text-text-muted text-xl mb-1">layers</span>
                <p className="text-xs text-text-muted">No models added yet</p>
              </div>
            ) : (
            <div className="flex max-h-[55vh] min-w-0 flex-col gap-1 overflow-y-auto sm:max-h-[350px]">
                {models.map((model, index) => (
                  <ModelItem
                    key={index}
                    index={index}
                    model={model}
                    isDragging={dragIndex === index}
                    isDragOver={dragOverIndex === index}
                    disabled={disabledModels.includes(model)}
                    testResult={testResults[model] || { status: "idle" }}
                    quarantineSeconds={quarantine[model]}
                    isFirst={index === 0}
                    isLast={index === models.length - 1}
                    onEdit={(newVal) => {
                      const updated = [...models];
                      updated[index] = newVal;
                      // Migrate disabled flag if the user renamed in
                      // place so we don't strand the old entry.
                      setDisabledModels((prev) =>
                        prev.map((m) => (m === model ? newVal : m)),
                      );
                      setModels(updated);
                    }}
                    onToggleDisabled={() => toggleDisabled(model)}
                    onTest={() => runTest(model)}
                    onMoveUp={() => handleMoveUp(index)}
                    onMoveDown={() => handleMoveDown(index)}
                    onDragStart={setDragIndex}
                    onDragEnter={setDragOverIndex}
                    onDragEnd={() => {
                      setDragIndex(null);
                      setDragOverIndex(null);
                    }}
                    onDrop={(target, from) => {
                      const src = from ?? dragIndex;
                      if (src !== null && src !== undefined) handleReorder(src, target);
                      setDragIndex(null);
                      setDragOverIndex(null);
                    }}
                    onRemove={() => handleRemoveModel(index)}
                  />
                ))}
              </div>
            )}

            {/* Add Model button */}
            <button
              onClick={() => setShowModelSelect(true)}
              className="w-full mt-2 py-2 border border-dashed border-black/10 dark:border-white/10 rounded-lg text-xs text-primary font-medium hover:text-primary hover:border-primary/50 transition-colors flex items-center justify-center gap-1"
            >
              <span aria-hidden="true" className="material-symbols-outlined text-[16px]">add</span>
              Add Model
            </button>
          </div>

          {/* Actions */}
          <div className="flex flex-col gap-2 pt-1 sm:flex-row">
            <Button onClick={onClose} variant="ghost" fullWidth size="sm">
              Cancel
            </Button>
            <Button
              onClick={handleSave}
              fullWidth
              size="sm"
              disabled={!name.trim() || !!nameError || saving}
            >
              {saving ? "Saving..." : isEdit ? "Save" : "Create"}
            </Button>
          </div>
        </div>
      </Modal>

      {/* Model Select Modal */}
      <ModelSelectModal
        isOpen={showModelSelect}
        onClose={() => setShowModelSelect(false)}
        onSelect={handleAddModel}
        selectedModel={models}
        addedModelValues={models}
        closeOnSelect={false}
        activeProviders={activeProviders}
        modelAliases={modelAliases}
        title="Add Models to Combo"
        kindFilter={kindFilter}
      />
    </>
  );
}
