// Reusable calm Opt-In Gate card for optional Tier-2 AI & Studio tabs
// (3D Galaxy, DJ Mode, Sample Jar) when running in Tier-1 Standalone mode.

import { api, type AiReadiness } from "../api";
import { store } from "../store";

export interface Tier2GateSpec {
  id: string;
  badge: string;
  title: string;
  description: string;
  bullets: string[];
  ctaLabel: string;
  onEnable: () => void;
  onBackToLibrary: () => void;
}

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);

let cachedReadiness: Promise<AiReadiness | null> | null = null;
function getReadiness(): Promise<AiReadiness | null> {
  if (!cachedReadiness) {
    cachedReadiness = api.detectAiReadiness().catch(() => null);
  }
  return cachedReadiness;
}

export function mountTier2Gate(host: HTMLElement, spec: Tier2GateSpec): { sync: () => void } {
  const overlay = document.createElement("div");
  overlay.className = "tier2-gate";
  overlay.id = `tier2-gate-${spec.id}`;
  overlay.hidden = true;
  host.append(overlay);

  let renderedHw = false;

  const render = (hw: AiReadiness | null) => {
    const accelLabel = hw
      ? hw.accelerator === "cuda"
        ? `NVIDIA CUDA Ready (${hw.gpu_name ?? "GPU"})`
        : hw.accelerator === "mps"
          ? "Apple Silicon (MPS) Ready"
          : "CPU Mode Available"
      : "Checking hardware…";

    const abletonBadge =
      spec.id === "jar" && hw
        ? `<span class="tier2-chip">${hw.ableton_detected ? "Ableton Live Detected" : "Ableton Live Optional"}</span>`
        : "";

    overlay.innerHTML = `
      <div class="tier2-card">
        <div class="tier2-badge-row">
          <span class="tier2-badge">${esc(spec.badge)}</span>
          <span class="tier2-chip">${esc(accelLabel)}</span>
          ${abletonBadge}
        </div>
        <h2>${esc(spec.title)}</h2>
        <p class="tier2-desc">${esc(spec.description)}</p>
        <ul class="tier2-list">
          ${spec.bullets.map((b) => `<li>${esc(b)}</li>`).join("")}
        </ul>
        <div class="tier2-actions">
          <button type="button" class="onboard-cta tier2-enable">${esc(spec.ctaLabel)}</button>
          <button type="button" class="settings-btn tier2-back">Back to Library</button>
        </div>
      </div>
    `;
    overlay.querySelector(".tier2-enable")?.addEventListener("click", spec.onEnable);
    overlay.querySelector(".tier2-back")?.addEventListener("click", spec.onBackToLibrary);
  };

  const sync = () => {
    const shouldGate = store.isStandalone;
    overlay.hidden = !shouldGate;
    if (shouldGate && !renderedHw) {
      renderedHw = true;
      render(null);
      void getReadiness().then((hw) => {
        if (!overlay.hidden) render(hw);
      });
    }
  };

  store.sub("config", sync);
  store.sub("daemon", sync);
  sync();
  return { sync };
}
