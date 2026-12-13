// Model catalog accessors. The actual data is loaded asynchronously from the
// Rust backend via GET /api/catalog (see src/core/model/provider_catalog.json,
// served by api_catalog in src/server/api/mod.rs).
//
// useEnsureCatalog() is the React hook components call so they re-render when
// the data arrives. The plain accessors below read the latest snapshot.

import { useCatalogStore, useEnsureCatalog } from "@/store/catalogStore";
import type { Model } from "../../types";

export { useEnsureCatalog };

function snapshot() {
  return useCatalogStore.getState();
}

function aliasFor(providerId: string): string {
  const { providerIdToAlias } = snapshot();
  return providerIdToAlias[providerId] || providerId;
}

export function getModelsByProviderId(providerId: string): Model[] {
  const { modelsByAlias } = snapshot();
  const alias = aliasFor(providerId);
  return (modelsByAlias[alias] || []) as unknown as Model[];
}

export const PROVIDER_ID_TO_ALIAS: Record<string, string> = new Proxy(
  {},
  {
    get: (_target, key: string) => snapshot().providerIdToAlias[key],
    ownKeys: () => Object.keys(snapshot().providerIdToAlias),
    getOwnPropertyDescriptor: () => ({ enumerable: true, configurable: true }),
  }
) as Record<string, string>;

// ── Capacity badges ─────────────────────────────────────────────
// Metadata for UI badges — icon + label + color per capability.
// Keep in sync with 9router CAPACITY_META; search is shown now that
// /v1/search is wired server-side (oracle still hides it).

export type CapacityKey = "vision" | "search" | "reasoning";

export interface ModelCaps {
  vision?: boolean;
  search?: boolean;
  reasoning?: boolean;
  [key: string]: boolean | undefined;
}

interface CapacityMetaEntry {
  icon: string;
  label: string;
  desc: string;
  color: string;
}

export const CAPACITY_META: Record<CapacityKey, CapacityMetaEntry> = {
  vision: {
    icon: "visibility",
    label: "Vision",
    desc: "Supports image input",
    color: "text-blue-700 dark:text-blue-400",
  },
  search: {
    icon: "search",
    label: "Search",
    desc: "Supports web search",
    color: "text-emerald-800 dark:text-emerald-400",
  },
  reasoning: {
    icon: "neurology",
    label: "Reasoning",
    desc: "Supports reasoning / thinking",
    color: "text-amber-800 dark:text-amber-400",
  },
};
