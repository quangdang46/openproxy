// Provider-specific default pricing overrides for the dashboard pricing
// editor (PricingModal fallback when /api/pricing is unavailable).
// Canonical model pricing, pattern pricing, and cost calculation live
// server-side in crates/usage/pricing-data.json + crates/usage/src/pricing.rs;
// only entries that DIFFER from the canonical model price belong here.
// Keyed by provider alias (cc, cx, gc, gh, ...) or provider id (openai, anthropic, ...).
// All rates in $/1M tokens.

interface PricingEntry {
  input: number;
  output: number;
  cached?: number;
  reasoning?: number;
  cache_creation?: number;
}

const PROVIDER_PRICING: Record<string, Record<string, PricingEntry>> = {
  // GitHub Copilot (gh) — gpt-5.3-codex has different rate than canonical
  gh: {
    "gpt-5.3-codex": { input: 1.75, output: 14.00, cached: 0.175, reasoning: 14.00, cache_creation: 1.75 },
  },
};

/**
 * Get all provider pricing overrides (for UI / API fallback).
 * Consumers should fall back to server-side canonical pricing for unlisted models.
 */
export function getDefaultPricing(): Record<string, Record<string, PricingEntry>> {
  return PROVIDER_PRICING;
}
