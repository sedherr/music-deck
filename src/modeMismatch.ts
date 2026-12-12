// Persistent notice for "Standalone mode, but the library lives in music-core".
//
// v0.6.0 let one stray click on Settings' mode toggle flip the app to Standalone. With music-core
// paths still configured and no local catalog, every play then failed with a raw
// "catalog open … unable to open database file" error. This notice names the cause and offers
// a one-click way back instead.

import { api } from "./api";
import { isModeMismatch } from "./modeMismatchRule";
import { loadLibrary, store } from "./store";
import { toast } from "./toast";

let noticeEl: HTMLElement | null = null;
let dismissedForSession = false;

export { isModeMismatch };

function hideNotice() {
  noticeEl?.remove();
  noticeEl = null;
}

function showNotice() {
  if (noticeEl) return;
  const el = document.createElement("div");
  el.className = "mode-mismatch";
  el.setAttribute("role", "alert");
  el.innerHTML = `
    <span>You're in Standalone mode, but your library lives in music-core.</span>
    <button type="button" class="mode-mismatch-switch">Switch back</button>
    <button type="button" class="mode-mismatch-close" aria-label="Dismiss">×</button>`;
  el.querySelector(".mode-mismatch-switch")?.addEventListener("click", () => void switchBack());
  el.querySelector(".mode-mismatch-close")?.addEventListener("click", () => {
    dismissedForSession = true;
    hideNotice();
  });
  document.body.append(el);
  noticeEl = el;
}

async function switchBack() {
  const cur = store.appConfig;
  if (!cur) return;
  try {
    const next = await api.saveAppConfig({ ...cur.config, mode: "external_core" });
    store.appConfig = next;
    store.emit("config");
    toast("Switched back to AI Engine (music-core) mode");
    await loadLibrary().catch(() => {});
  } catch (e) {
    toast(`Could not switch mode: ${e}`, "error");
  }
}

/** The user chose Standalone on purpose in Settings: don't offer to switch back this session. */
export function acknowledgeStandalone(): void {
  dismissedForSession = true;
  hideNotice();
}

/** Shows or hides the notice for the current config. */
export function syncModeMismatchNotice(): void {
  if (isModeMismatch(store.appConfig) && !dismissedForSession) showNotice();
  else hideNotice();
}

/** Call once at startup: checks now and again whenever the config changes. */
export function mountModeMismatchNotice(): () => void {
  syncModeMismatchNotice();
  return store.sub("config", syncModeMismatchNotice);
}
