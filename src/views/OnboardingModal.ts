// First-Run Welcome & Library Setup dialog.
// Shown cleanly when no library folders and no external music-core catalog are configured.

import { api, type AppConfig } from "../api";
import { escapeStack } from "../dom";
import { loadLibrary, store, toast } from "../store";

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);

export class OnboardingModal {
  private dialog: HTMLDialogElement;
  private folders: string[] = [];
  private externalMode = false;
  private externalIndex = "";
  private coreUrl = "";
  private busy = false;

  constructor() {
    this.dialog = document.createElement("dialog");
    this.dialog.id = "onboarding-dialog";
    this.dialog.className = "onboarding-dialog";
    this.dialog.setAttribute("aria-labelledby", "onboard-title");
    document.body.append(this.dialog);

    this.dialog.addEventListener("close", () => escapeStack.remove("onboarding-dialog"));
  }

  open(canDismiss = false) {
    const existing = store.appConfig?.config;
    this.folders = existing?.library_folders ? [...existing.library_folders] : [];
    this.externalMode = existing?.mode === "external_core";
    this.externalIndex = existing?.external_index_root ?? "";
    this.coreUrl = existing?.core_url ?? "";
    this.busy = false;
    this.render(canDismiss);
    if (!this.dialog.open) {
      this.dialog.showModal();
      if (canDismiss) {
        escapeStack.push("onboarding-dialog", () => this.close(), null);
      }
    }
  }

  close() {
    if (this.dialog.open) this.dialog.close();
    escapeStack.remove("onboarding-dialog");
  }

  private render(canDismiss: boolean) {
    const folderItems = this.folders.length
      ? this.folders
          .map(
            (f, i) => `
            <li class="onboard-folder-row">
              <span class="onboard-folder-path" title="${esc(f)}">${esc(f)}</span>
              <button type="button" class="settings-btn onboard-rm" data-idx="${i}" aria-label="Remove folder">Remove</button>
            </li>`,
          )
          .join("")
      : `<li class="onboard-folder-empty muted">No music folders selected yet.</li>`;

    this.dialog.innerHTML = `
      <div class="onboard-head">
        <div>
          <h2 id="onboard-title">Welcome to music-deck</h2>
          <p class="muted onboard-sub">Choose your local music folders to start listening right away.</p>
        </div>
        ${canDismiss ? `<button type="button" class="ibtn" id="onboard-close" aria-label="Close">✕</button>` : ""}
      </div>

      <div class="onboard-body">
        <div class="onboard-guarantee">
          <strong>Strictly Read-Only Guarantee:</strong>
          music-deck never moves, renames, retags, or writes files inside your music folders. Your library index and play history live safely in your user app data folder.
        </div>

        ${
          !this.externalMode
            ? `
          <div class="onboard-section">
            <div class="onboard-section-head">
              <h3>Your Music Folders</h3>
              <button type="button" class="settings-btn onboard-primary-outline" id="onboard-add">+ Add Music Folder</button>
            </div>
            <ul class="onboard-folder-list">${folderItems}</ul>
            <p class="settings-hint">Supports FLAC, MP3, M4A/ALAC, WAV, AIFF, OGG, Opus, WavPack, and .cue sheets. Playback unlocks within seconds while cover art builds quietly in the background.</p>
          </div>
          <div class="onboard-foot">
            <button type="button" class="onboard-link" id="onboard-toggle-ext">Already run music-core? Attach an existing index</button>
            <button type="button" class="onboard-cta" id="onboard-start" ${this.folders.length === 0 || this.busy ? "disabled" : ""}>
              ${this.busy ? "Starting scan…" : "Scan & Open Library"}
            </button>
          </div>`
            : `
          <div class="onboard-section">
            <h3>Attach Existing music-core Index</h3>
            <label class="settings-field">
              <span class="settings-label">Index Directory (containing catalog.sqlite)</span>
              <div class="settings-row-inline">
                <input type="text" id="onboard-ext-idx" class="settings-input" value="${esc(this.externalIndex)}" placeholder="e.g. D:\\Music_Index or /path/to/music_index" />
                <button type="button" class="settings-btn" id="onboard-pick-ext">Browse…</button>
              </div>
            </label>
            <label class="settings-field">
              <span class="settings-label">music-core Server URL (optional)</span>
              <input type="text" id="onboard-ext-url" class="settings-input" value="${esc(this.coreUrl)}" placeholder="Leave blank for default local server" />
            </label>
          </div>
          <div class="onboard-foot">
            <button type="button" class="onboard-link" id="onboard-toggle-ext">← Back to standalone folder setup</button>
            <button type="button" class="onboard-cta" id="onboard-connect" ${!this.externalIndex.trim() || this.busy ? "disabled" : ""}>
              ${this.busy ? "Connecting…" : "Attach Index"}
            </button>
          </div>`
        }
      </div>
    `;

    this.dialog.querySelector("#onboard-close")?.addEventListener("click", () => this.close());
    this.dialog.querySelector("#onboard-toggle-ext")?.addEventListener("click", () => {
      this.externalMode = !this.externalMode;
      this.render(canDismiss);
    });

    this.dialog.querySelector("#onboard-add")?.addEventListener("click", async () => {
      try {
        const picked = await api.pickMusicFolder();
        if (picked && !this.folders.some((f) => f.toLowerCase() === picked.toLowerCase())) {
          this.folders.push(picked);
          this.render(canDismiss);
        }
      } catch (e) {
        toast(`Could not open folder picker: ${e}`, "error");
      }
    });

    this.dialog.querySelectorAll<HTMLButtonElement>(".onboard-rm").forEach((btn) => {
      btn.addEventListener("click", () => {
        const idx = Number(btn.dataset.idx);
        if (!Number.isNaN(idx)) {
          this.folders.splice(idx, 1);
          this.render(canDismiss);
        }
      });
    });

    this.dialog.querySelector("#onboard-start")?.addEventListener("click", async () => {
      if (!this.folders.length || this.busy) return;
      this.busy = true;
      this.render(canDismiss);
      try {
        const base: AppConfig = store.appConfig?.config ?? {
          version: 1,
          mode: "standalone",
          library_folders: [],
          external_index_root: null,
          core_url: null,
          core_dir: null,
          stems_root: null,
          packs_root: null,
          ableton_path: null,
          global_hotkeys: { previous: "F9", toggle: "F10", next: "F11" },
          check_updates: true,
          onboarding_completed: true,
        };
        const updated = await api.saveAppConfig({
          ...base,
          mode: "standalone",
          library_folders: this.folders,
          onboarding_completed: true,
        });
        store.appConfig = updated;
        store.emit("config");
        await api.startLibraryScan();
        this.close();
        toast("Scanning your music folders in the background…");
      } catch (e) {
        this.busy = false;
        this.render(canDismiss);
        toast(`Setup failed: ${e}`, "error");
      }
    });

    const extIdxInput = this.dialog.querySelector<HTMLInputElement>("#onboard-ext-idx");
    const extUrlInput = this.dialog.querySelector<HTMLInputElement>("#onboard-ext-url");
    extIdxInput?.addEventListener("input", () => {
      this.externalIndex = extIdxInput.value;
      const btn = this.dialog.querySelector<HTMLButtonElement>("#onboard-connect");
      if (btn) btn.disabled = !this.externalIndex.trim() || this.busy;
    });
    extUrlInput?.addEventListener("input", () => {
      this.coreUrl = extUrlInput.value;
    });
    this.dialog.querySelector("#onboard-pick-ext")?.addEventListener("click", async () => {
      try {
        const picked = await api.pickMusicFolder();
        if (picked) {
          this.externalIndex = picked;
          this.render(canDismiss);
        }
      } catch (e) {
        toast(`Could not open folder picker: ${e}`, "error");
      }
    });
    this.dialog.querySelector("#onboard-connect")?.addEventListener("click", async () => {
      if (!this.externalIndex.trim() || this.busy) return;
      this.busy = true;
      this.render(canDismiss);
      try {
        const base = store.appConfig?.config;
        const updated = await api.saveAppConfig({
          ...(base ?? {
            version: 1,
            library_folders: [],
            core_dir: null,
            stems_root: null,
            packs_root: null,
            ableton_path: null,
            global_hotkeys: { previous: "F9", toggle: "F10", next: "F11" },
            check_updates: true,
          }),
          mode: "external_core",
          external_index_root: this.externalIndex.trim(),
          core_url: this.coreUrl.trim() || null,
          onboarding_completed: true,
        });
        store.appConfig = updated;
        store.emit("config");
        await loadLibrary();
        this.close();
        toast("Attached external music-core index");
      } catch (e) {
        this.busy = false;
        this.render(canDismiss);
        toast(`Could not attach index: ${e}`, "error");
      }
    });
  }
}
