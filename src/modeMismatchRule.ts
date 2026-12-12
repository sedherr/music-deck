// Pure rule behind the mode-mismatch notice (src/modeMismatch.ts); no DOM, so it is unit-tested.

import type { AppConfigPayload } from "./bindings/AppConfigPayload";

/** True when the app is in Standalone mode but its library is configured to come from music-core. */
export function isModeMismatch(payload: Pick<AppConfigPayload, "config" | "catalog_exists"> | null): boolean {
  if (!payload) return false;
  const cfg = payload.config;
  if (cfg.mode !== "standalone" || payload.catalog_exists) return false;
  return Boolean(cfg.external_index_root || cfg.core_dir || cfg.core_url);
}
