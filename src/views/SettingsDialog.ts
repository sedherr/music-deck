// Tabbed Settings dialog (Ctrl+,) with Folders, Shortcuts recorder, AI/Engine setup,
// Updates, and Diagnostics, plus the live `?` Hotkey Sheet.

import {
  api,
  IS_TAURI,
  type AiReadiness,
  type AppConfig,
  type AudioDeviceInfo,
  type Diagnostics,
  type MovePreviewResult,
  type ShellMenuStatus,
  type StemCacheStats,
  type TailscaleStatus,
  type Track,
} from "../api";
import { escapeStack, uiPrefs, type RowDensity } from "../dom";
import {
  eventToChord,
  findConflicts,
  formatChord,
  keymap,
  SHORTCUT_ACTIONS,
  type ActionId,
} from "../keymap";
import {
  codecLabel,
  enqueueAfterCurrent,
  fmtRate,
  installAvailableUpdate,
  loadLibrary,
  playFrom,
  reconnectDaemon,
  setFollowPlaying,
  setRowHeight,
  setSurpriseScope,
  store,
  toast,
  toastAction,
} from "../store";

export type SettingsTab = "audio" | "playback" | "library" | "shortcuts" | "core" | "diag";

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);

function fmtBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${bytes} B`;
}

const kv = (obj: Record<string, unknown>) =>
  `<dl class="kv">${Object.entries(obj)
    .map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(typeof v === "object" && v !== null ? JSON.stringify(v) : v)}</dd>`)
    .join("")}</dl>`;

export class SettingsController {
  private dialog: HTMLDialogElement;
  private hotkeyDialog: HTMLDialogElement;
  private activeTab: SettingsTab = "audio";
  private lastDiag: Diagnostics | null = null;
  private devices: AudioDeviceInfo[] = [];
  private stemStats: StemCacheStats | null = null;
  private aiReadiness: AiReadiness | null = null;
  private shellMenuStatus: ShellMenuStatus | null = null;
  private moveSources: string[] = [];
  private moveDestRoot = "";
  private moveTemplate = "";
  private movePreview: MovePreviewResult | null = null;
  private moveConfirming = false;
  private moveQueueAfter = true;
  private lastMoveOpId: string | null = null;
  private lastMovedCount = 0;
  private lastMovedTracks: Track[] = [];
  private moveBusy = false;
  private tailscaleStatus: TailscaleStatus | null = null;
  private showCoreToken = false;
  private recordingTarget: { kind: "window"; id: ActionId } | { kind: "global"; id: "previous" | "toggle" | "next" } | null =
    null;
  private onIssueCount: (count: number) => void;
  private onTracksMoved?: (tracks: Track[]) => Promise<string | null>;

  constructor(
    onIssueCount: (count: number) => void,
    onTracksMoved?: (tracks: Track[]) => Promise<string | null>,
  ) {
    this.onIssueCount = onIssueCount;
    this.onTracksMoved = onTracksMoved;

    this.dialog = document.createElement("dialog");
    this.dialog.id = "settings-dialog";
    this.dialog.className = "settings-dialog";
    this.dialog.setAttribute("aria-labelledby", "settings-title");
    this.dialog.innerHTML = `
      <div class="settings-head">
        <div class="settings-title-wrap">
          <h2 id="settings-title">Settings</h2>
          <kbd class="settings-kbd" id="settings-kbd-hint">${esc(formatChord(keymap.get("open_settings")))}</kbd>
        </div>
        <button type="button" class="ibtn" id="settings-close" aria-label="Close settings">✕</button>
      </div>
      <div class="settings-shell">
        <nav class="settings-nav" role="tablist" aria-label="Settings sections">
          <button type="button" role="tab" class="stab" data-stab="audio" aria-selected="true">Audio &amp; Output</button>
          <button type="button" role="tab" class="stab" data-stab="playback" aria-selected="false">Playback &amp; Surprise Me</button>
          <button type="button" role="tab" class="stab" data-stab="library" aria-selected="false">Library &amp; Folders</button>
          <button type="button" role="tab" class="stab" data-stab="shortcuts" aria-selected="false">Shortcuts</button>
          <button type="button" role="tab" class="stab" data-stab="core" aria-selected="false">AI Engine &amp; Studio</button>
          <button type="button" role="tab" class="stab" data-stab="diag" aria-selected="false">Diagnostics <span id="stab-diag-count" class="muted">(0)</span></button>
        </nav>
        <div class="settings-body" id="settings-body"></div>
      </div>
    `;
    document.body.append(this.dialog);

    this.hotkeyDialog = document.createElement("dialog");
    this.hotkeyDialog.id = "hotkey-dialog";
    this.hotkeyDialog.className = "hotkey-dialog";
    this.hotkeyDialog.setAttribute("aria-labelledby", "hotkey-title");
    document.body.append(this.hotkeyDialog);
    this.renderHotkeySheet();

    this.bindEvents();
  }

  private renderHotkeySheet() {
    const gh = store.appConfig?.config.global_hotkeys ?? { previous: "F9", toggle: "F10", next: "F11" };
    const playbackRows = SHORTCUT_ACTIONS.filter((a) => a.group === "Playback")
      .map((a) => `<div class="hotkey-row"><span>${esc(a.label)}</span><kbd>${esc(formatChord(keymap.get(a.id)))}</kbd></div>`)
      .join("");
    const navRows = SHORTCUT_ACTIONS.filter((a) => a.group === "Navigation & Workbench")
      .map((a) => `<div class="hotkey-row"><span>${esc(a.label)}</span><kbd>${esc(formatChord(keymap.get(a.id)))}</kbd></div>`)
      .join("");
    this.hotkeyDialog.innerHTML = `
      <div class="settings-head">
        <h2 id="hotkey-title">Keyboard Shortcuts</h2>
        <button type="button" class="ibtn" id="hotkey-close" aria-label="Close shortcuts">✕</button>
      </div>
      <div class="hotkey-body">
        <div class="hotkey-group">
          <h3>Playback</h3>
          ${playbackRows}
          <div class="hotkey-row"><span>Global Play / Pause</span><kbd>${esc(formatChord(gh.toggle ?? ""))}</kbd></div>
          <div class="hotkey-row"><span>Global Previous / Next</span><kbd>${esc(formatChord(gh.previous ?? ""))} / ${esc(formatChord(gh.next ?? ""))}</kbd></div>
        </div>
        <div class="hotkey-group">
          <h3>Navigation &amp; Workbench</h3>
          ${navRows}
          <div class="hotkey-row"><span>Close top overlay</span><kbd>Esc</kbd></div>
        </div>
      </div>
      <div class="hotkey-foot">
        <button type="button" class="settings-btn" id="hotkey-customize">Customize in Settings →</button>
      </div>
    `;
    this.hotkeyDialog.querySelector("#hotkey-close")?.addEventListener("click", () => this.closeHotkeys());
    this.hotkeyDialog.querySelector("#hotkey-customize")?.addEventListener("click", () => {
      this.closeHotkeys();
      void this.open("shortcuts");
    });
  }

  private stopRecording() {
    this.recordingTarget = null;
    keymap.recording = false;
  }

  private bindEvents() {
    this.dialog.querySelector("#settings-close")?.addEventListener("click", () => this.close());
    this.dialog.addEventListener("click", (e) => {
      if (e.target === this.dialog) this.close();
    });
    this.dialog.addEventListener("close", () => {
      this.stopRecording();
      escapeStack.remove("settings-dialog");
    });
    this.dialog.querySelectorAll<HTMLButtonElement>(".stab").forEach((btn) => {
      btn.addEventListener("click", () => {
        const tab = btn.dataset.stab as SettingsTab;
        if (tab) this.selectTab(tab);
      });
    });

    this.hotkeyDialog.addEventListener("click", (e) => {
      if (e.target === this.hotkeyDialog) this.closeHotkeys();
    });
    this.hotkeyDialog.addEventListener("close", () => escapeStack.remove("hotkey-dialog"));

    // Capture-phase key recorder when actively binding a shortcut inside Settings -> Shortcuts.
    window.addEventListener(
      "keydown",
      (e) => {
        if (!this.recordingTarget || !this.dialog.open) return;
        e.preventDefault();
        e.stopImmediatePropagation();
        if (e.key === "Escape") {
          this.stopRecording();
          this.renderBody();
          return;
        }
        const target = this.recordingTarget;
        if (e.key === "Backspace" || e.key === "Delete") {
          this.stopRecording();
          if (target.kind === "window") {
            keymap.set(target.id, "");
          } else {
            void this.saveGlobalHotkey(target.id, "");
          }
          this.renderBody();
          return;
        }
        const chord = eventToChord(e);
        if (!chord) return;
        this.stopRecording();
        if (target.kind === "window") {
          keymap.set(target.id, chord);
        } else {
          void this.saveGlobalHotkey(target.id, chord);
        }
        this.renderBody();
      },
      { capture: true },
    );

    keymap.sub(() => {
      const kbd = this.dialog.querySelector("#settings-kbd-hint");
      if (kbd) kbd.textContent = formatChord(keymap.get("open_settings"));
      this.renderHotkeySheet();
      if (this.dialog.open && this.activeTab === "shortcuts") this.renderBody();
    });

    store.sub("status", () => {
      if (this.dialog.open && this.activeTab === "audio") this.renderBody();
    });
    store.sub("daemon", () => {
      if (this.dialog.open && this.activeTab === "core") this.renderBody();
    });
    store.sub("density", () => {
      if (this.dialog.open && this.activeTab === "library") this.renderBody();
    });
    store.sub("optional-cols", () => {
      if (this.dialog.open && this.activeTab === "library") this.renderBody();
    });
    store.sub("prefs", () => {
      if (this.dialog.open && this.activeTab === "playback") this.renderBody();
    });
    store.sub("config", () => {
      this.renderHotkeySheet();
      if (this.dialog.open && (this.activeTab === "library" || this.activeTab === "core" || this.activeTab === "shortcuts")) {
        this.renderBody();
      }
    });
    store.sub("scan", () => {
      if (this.dialog.open && this.activeTab === "library") this.renderBody();
    });
    store.sub("update", () => {
      if (this.dialog.open && this.activeTab === "diag") this.renderBody();
    });
  }

  private async saveConfigPatch(patch: Partial<AppConfig>): Promise<boolean> {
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
    try {
      const next = await api.saveAppConfig({ ...base, ...patch });
      store.appConfig = next;
      store.emit("config");
      return true;
    } catch (e) {
      toast(`Could not save settings: ${e}`, "error");
      return false;
    }
  }

  private async saveGlobalHotkey(action: "previous" | "toggle" | "next", chord: string) {
    const cur = { ...(store.appConfig?.config.global_hotkeys ?? { previous: "F9", toggle: "F10", next: "F11" }) };
    if (chord) cur[action] = chord;
    else delete cur[action];
    const ok = await this.saveConfigPatch({ global_hotkeys: cur });
    if (ok) toast(chord ? `Global ${action} bound to ${formatChord(chord)}` : `Global ${action} unbound`);
  }

  async open(tab: SettingsTab = this.activeTab, trigger?: HTMLElement | null) {
    this.activeTab = tab;
    this.syncTabs();
    this.renderBody();
    if (!this.dialog.open) {
      this.dialog.showModal();
      escapeStack.push("settings-dialog", () => this.close(), trigger ?? null);
    }
    await this.loadTabData(tab);
  }

  close() {
    this.stopRecording();
    if (this.dialog.open) this.dialog.close();
    escapeStack.remove("settings-dialog");
  }

  openHotkeys(trigger?: HTMLElement | null) {
    this.renderHotkeySheet();
    if (!this.hotkeyDialog.open) {
      this.hotkeyDialog.showModal();
      escapeStack.push("hotkey-dialog", () => this.closeHotkeys(), trigger ?? null);
    }
  }

  closeHotkeys() {
    if (this.hotkeyDialog.open) this.hotkeyDialog.close();
    escapeStack.remove("hotkey-dialog");
  }

  private selectTab(tab: SettingsTab) {
    this.stopRecording();
    this.activeTab = tab;
    this.syncTabs();
    this.renderBody();
    void this.loadTabData(tab);
  }

  private syncTabs() {
    this.dialog.querySelectorAll<HTMLButtonElement>(".stab").forEach((btn) => {
      const on = btn.dataset.stab === this.activeTab;
      btn.setAttribute("aria-selected", String(on));
    });
  }

  private async loadTabData(tab: SettingsTab) {
    if (tab === "audio") {
      try {
        this.devices = await api.listAudioDevices();
        if (this.dialog.open && this.activeTab === "audio") this.renderBody();
      } catch (e) {
        toast(`Could not list audio devices: ${e}`, "error");
      }
    } else if (tab === "library") {
      try {
        this.shellMenuStatus = await api.getShellMenuStatus();
        if (this.dialog.open && this.activeTab === "library") this.renderBody();
      } catch {
        /* ignore */
      }
    } else if (tab === "core") {
      try {
        const [st, hw, ts] = await Promise.all([
          api.getStemCacheStats().catch(() => null),
          api.detectAiReadiness().catch(() => null),
          api.detectTailscaleStatus().catch(() => null),
        ]);
        this.stemStats = st;
        this.aiReadiness = hw;
        this.tailscaleStatus = ts;
        if (this.dialog.open && this.activeTab === "core") this.renderBody();
      } catch {
        /* ignore */
      }
    } else if (tab === "diag") {
      await this.refreshDiagnostics();
      if (this.dialog.open && this.activeTab === "diag") this.renderBody();
    }
  }

  async refreshDiagnostics(): Promise<Diagnostics | null> {
    try {
      this.lastDiag = await api.diagnostics();
    } catch (e) {
      toast(`Diagnostics failed: ${e}`, "error");
      return null;
    }
    const n = this.lastDiag.anomalies.length + this.lastDiag.log.length;
    const badge = this.dialog.querySelector("#stab-diag-count");
    if (badge) badge.textContent = `(${n})`;
    this.onIssueCount(n);
    return this.lastDiag;
  }

  private renderBody() {
    const body = this.dialog.querySelector<HTMLElement>("#settings-body");
    if (!body) return;
    if (this.activeTab === "audio") this.renderAudio(body);
    else if (this.activeTab === "playback") this.renderPlayback(body);
    else if (this.activeTab === "library") this.renderLibrary(body);
    else if (this.activeTab === "shortcuts") this.renderShortcuts(body);
    else if (this.activeTab === "core") this.renderCore(body);
    else this.renderDiag(body);
  }

  private renderAudio(body: HTMLElement) {
    const s = store.status;
    const supportsExcl = store.appConfig?.supports_wasapi_exclusive ?? true;
    const pref = uiPrefs.load().preferredDevice ?? s?.preferred_device ?? "";
    const devOpts = [
      `<option value=""${!pref ? " selected" : ""}>System Default</option>`,
      ...this.devices.map((d) => {
        const tag = [d.is_default ? "Default" : "", d.is_virtual ? "Virtual" : ""].filter(Boolean).join(", ");
        const label = tag ? `${d.name} (${tag})` : d.name;
        return `<option value="${esc(d.name)}"${pref === d.name ? " selected" : ""}>${esc(label)}</option>`;
      }),
    ].join("");

    body.innerHTML = `
      <div class="settings-section">
        <h3>${supportsExcl ? "Windows WASAPI Output" : "Native Audio Output"}</h3>
        <label class="settings-field">
          <span class="settings-label">Output Device</span>
          <div class="settings-row-inline">
            <select id="set-device" class="settings-select">${devOpts}</select>
            <button type="button" id="set-device-refresh" class="settings-btn">Refresh</button>
          </div>
          <span class="settings-hint">Active endpoint: <strong>${esc(s?.device ?? "Default")}</strong> · ${esc(s?.mode ?? "Shared")}</span>
        </label>
        ${
          supportsExcl
            ? `<label class="settings-toggle-card">
                <div>
                  <div class="settings-card-title">Exclusive Mode (Bit-Perfect DAC Lock)</div>
                  <div class="settings-hint">Bypasses the Windows mixer and matches the hardware DAC to each track's native sample rate.</div>
                </div>
                <input type="checkbox" id="set-dac-lock" ${s?.dac_locked ? "checked" : ""} />
              </label>`
            : `<div class="settings-info-card">
                <div class="settings-card-title">Native Shared Audio Output</div>
                <div class="settings-hint">Uses your OS native audio stack (CoreAudio on macOS, PipeWire/ALSA on Linux). Bit-perfect WASAPI Exclusive mode is Windows-specific.</div>
              </div>`
        }
        ${s?.note ? `<p class="settings-note">${esc(s.note)}</p>` : ""}
      </div>
    `;

    body.querySelector<HTMLSelectElement>("#set-device")?.addEventListener("change", async (e) => {
      const val = (e.target as HTMLSelectElement).value || null;
      uiPrefs.save({ preferredDevice: val });
      try {
        await api.setAudioDevice(val);
        toast(val ? `Audio output set to ${val}` : "Audio output set to System Default");
      } catch (err) {
        toast(`Output switch failed: ${err}`, "error");
      }
    });
    body.querySelector("#set-device-refresh")?.addEventListener("click", () => void this.loadTabData("audio"));
    body.querySelector<HTMLInputElement>("#set-dac-lock")?.addEventListener("change", async (e) => {
      const locked = (e.target as HTMLInputElement).checked;
      try {
        await api.setDacLock(locked);
      } catch (err) {
        toast(`Exclusive mode failed: ${err}`, "error");
      }
    });
  }

  private renderPlayback(body: HTMLElement) {
    body.innerHTML = `
      <div class="settings-section">
        <h3>Playback &amp; Surprise Me</h3>
        <label class="settings-toggle-card">
          <div>
            <div class="settings-card-title">Follow playing track in Library</div>
            <div class="settings-hint">Automatically scroll to the playing track within your active filter without clearing filters.</div>
          </div>
          <input type="checkbox" id="set-follow" ${store.followPlaying ? "checked" : ""} />
        </label>
        <label class="settings-field">
          <span class="settings-label">Surprise Me Scope</span>
          <select id="set-surprise-scope" class="settings-select">
            <option value="library"${store.surpriseScope === "library" ? " selected" : ""}>Whole Library (all unplayed &amp; high-match tracks)</option>
            <option value="filter"${store.surpriseScope === "filter" ? " selected" : ""}>Active Library Filter (pick from currently filtered rows)</option>
          </select>
          <span class="settings-hint">You can also toggle this on the fly from the Surprise Me card in the Inspector drawer.</span>
        </label>
        <div class="settings-info-card">
          <div class="settings-card-title">Likes &amp; Dislikes</div>
          <div class="settings-hint">Thumbs Up (Like) and Thumbs Down (Dislike) are stored locally in telemetry.sqlite and carry over automatically if you enable AI mapping later.</div>
        </div>
      </div>
    `;

    body.querySelector<HTMLInputElement>("#set-follow")?.addEventListener("change", (e) => {
      setFollowPlaying((e.target as HTMLInputElement).checked);
    });
    body.querySelector<HTMLSelectElement>("#set-surprise-scope")?.addEventListener("change", (e) => {
      const val = (e.target as HTMLSelectElement).value === "filter" ? "filter" : "library";
      setSurpriseScope(val);
    });
  }

  private renderLibrary(body: HTMLElement) {
    const cfg = store.appConfig?.config;
    const isExt = cfg?.mode === "external_core";
    const folders = cfg?.library_folders ?? [];
    const sp = store.scanProgress;
    const scanning = sp?.phase === "scanning" || sp?.phase === "covers";
    const pct = sp && sp.total > 0 ? Math.min(100, Math.round((sp.scanned / sp.total) * 100)) : 0;

    const densities: { px: RowDensity; label: string }[] = [
      { px: 26, label: "Compact (26px)" },
      { px: 30, label: "Normal (30px)" },
      { px: 34, label: "Relaxed (34px)" },
    ];

    const folderRows = folders.length
      ? folders
          .map(
            (f, i) => `
            <div class="onboard-folder-row">
              <span class="onboard-folder-path" title="${esc(f)}">${esc(f)}</span>
              <button type="button" class="settings-btn set-rm-folder" data-idx="${i}">Remove</button>
            </div>`,
          )
          .join("")
      : `<div class="muted" style="font-size:12px">No standalone folders configured yet.</div>`;

    const defaultDest = this.moveDestRoot || cfg?.ingest_root || "";
    const activeTemplate =
      this.moveTemplate ||
      cfg?.move_template ||
      "{artist}/{album}/{track_num} - {title}";
    const movePresets: { label: string; tpl: string }[] = [
      { label: "Artist / Album", tpl: "{artist}/{album}/{track_num} - {title}" },
      { label: "Artist / [Year] Album", tpl: "{artist}/[{year}] {album}/{track_num} - {title}" },
      { label: "Genre / Artist / Album", tpl: "{genre}/{artist}/{album}/{track_num} - {title}" },
      { label: "Keep Folder", tpl: "{album}/{filename}" },
    ];
    const sm = this.shellMenuStatus;
    const mp = this.movePreview;
    const moveEnabled = Boolean(cfg?.move_to_library_enabled);

    body.innerHTML = `
      <div class="settings-section">
        <h3>Input / Library Folders</h3>
        <div class="settings-info-card">
          ${
            isExt
              ? `<div class="settings-kv-row"><span class="muted">Active Mode</span><span>External Engine (music-core)</span></div>
                 <div class="settings-kv-row"><span class="muted">Index Directory</span><span>${esc(store.appConfig?.index_root ?? "—")}</span></div>
                 <div class="settings-hint">In External Engine mode, music-core owns catalog.sqlite. Switch to Standalone Mode under AI Engine &amp; Studio to scan folders directly in music-deck.</div>`
              : `<div class="settings-folder-list">${folderRows}</div>
                 <div class="settings-row-inline" style="margin-top:8px">
                   <button type="button" id="set-add-folder" class="settings-btn">+ Add Music Folder</button>
                   <button type="button" id="set-rescan" class="settings-btn" ${!folders.length || scanning ? "disabled" : ""}>${scanning ? "Scanning…" : "Rescan Library Now"}</button>
                 </div>
                 ${
                   scanning && sp
                     ? `<div class="settings-bar"><div class="settings-bar-fill" style="width:${pct}%"></div></div>
                        <div class="settings-hint">${esc(sp.message)}</div>`
                     : `<div class="settings-hint">Index stored safely at ${esc(store.appConfig?.index_root ?? "AppData")}. Scanning never modifies your music files.</div>`
                 }`
          }
        </div>

        <h3>Target / Output Folder — Move Files to Library</h3>
        <label class="settings-toggle-card">
          <div>
            <div class="settings-card-title">Enable Move Files to Library (File Operations)</div>
            <div class="settings-hint">Off by default so music-deck never moves files unless you opt in. Includes dry-run preview, confirmation, and Undo.</div>
          </div>
          <input type="checkbox" id="set-move-enabled" ${moveEnabled ? "checked" : ""} />
        </label>
        ${
          moveEnabled
            ? `<div class="settings-info-card" style="margin-top:8px">
          <div class="settings-hint" style="margin-bottom:8px">Choose a dedicated output folder for verified Undo, or explicitly select D:\\Music for additive-only moves (no Undo). Existing files are never replaced. D:\\Music_Canonical is always read-only.</div>
          <div class="settings-field">
            <span class="settings-label">Target folder for new files</span>
            <div class="settings-row-inline">
              <input type="text" id="set-move-dest" class="settings-input" value="${esc(defaultDest)}" placeholder="e.g. D:\\Music_Ingest" />
              <button type="button" id="set-move-dest-pick" class="settings-btn">Browse…</button>
            </div>
          </div>
          <div class="settings-field">
            <span class="settings-label">Folder &amp; Filename Template</span>
            <div class="move-preset-row">
              ${movePresets
                .map(
                  (p) =>
                    `<button type="button" class="settings-seg-btn move-preset-btn${activeTemplate === p.tpl ? " is-active" : ""}" data-move-tpl="${esc(p.tpl)}">${esc(p.label)}</button>`,
                )
                .join("")}
            </div>
            <input type="text" id="set-move-tpl" class="settings-input" value="${esc(activeTemplate)}" spellcheck="false" />
            <div class="settings-hint">Tokens: <code>{artist}</code> <code>{album}</code> <code>{year}</code> <code>{genre}</code> <code>{track_num}</code> <code>{title}</code> <code>{filename}</code></div>
          </div>
          <div class="settings-row-inline" style="margin-top:8px">
            <button type="button" id="set-move-pick-folders" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>Pick Source Folders…</button>
            <button type="button" id="set-move-pick-files" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>Pick Audio Files…</button>
            ${
              this.moveSources.length
                ? `<button type="button" id="set-move-clear" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>Clear</button>`
                : ""
            }
          </div>
          ${
            mp
              ? `<div class="move-preview-box">
                   <div class="move-preview-summary">
                     <span><strong>${mp.ready_count}</strong> ready (${fmtBytes(mp.total_bytes)})</span>
                     ${mp.conflict_count ? `<span class="move-badge-warn">${mp.conflict_count} conflict (skipped)</span>` : ""}
                     ${mp.blocked_count ? `<span class="move-badge-err">${mp.blocked_count} protected (blocked)</span>` : ""}
                   </div>
                   <div class="move-preview-list">
                     ${mp.items
                       .slice(0, 60)
                       .map(
                         (it) => `<div class="move-preview-row move-st-${esc(it.status)}">
                           <span class="move-st-dot" title="${esc(it.reason ?? it.status)}"></span>
                           <span class="move-path" title="${esc(it.source)} → ${esc(it.destination)}">${esc(it.destination)}</span>
                         </div>`,
                       )
                       .join("")}
                     ${mp.items.length > 60 ? `<div class="muted" style="font-size:11px;padding:4px">…and ${mp.items.length - 60} more files</div>` : ""}
                   </div>
                   ${
                     this.moveConfirming
                       ? `<div class="move-confirm-bar">
                            <div class="move-confirm-text">Move <strong>${mp.ready_count}</strong> file${mp.ready_count === 1 ? "" : "s"} (${fmtBytes(mp.total_bytes)}) into <code>${esc(mp.destination_root)}</code> and remove empty source folders? Existing library files will never be overwritten.</div>
                            <label class="move-queue-opt"><input type="checkbox" id="set-move-queue-after" ${this.moveQueueAfter ? "checked" : ""} /> Add moved tracks to current playlist (or Queue)</label>
                            <div class="settings-row-inline">
                              <button type="button" id="set-move-confirm" class="settings-btn settings-btn-primary" ${this.moveBusy ? "disabled" : ""}>${this.moveBusy ? "Moving files…" : "Confirm Move"}</button>
                              <button type="button" id="set-move-cancel" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>Cancel</button>
                            </div>
                          </div>`
                       : `<div class="settings-row-inline" style="margin-top:8px">
                            <button type="button" id="set-move-review" class="settings-btn settings-btn-primary" ${this.moveBusy || mp.ready_count === 0 ? "disabled" : ""}>
                              Review &amp; Move ${mp.ready_count} File${mp.ready_count === 1 ? "" : "s"}…
                            </button>
                          </div>`
                   }
                 </div>`
              : ""
          }
          ${
            this.lastMoveOpId && this.lastMovedCount > 0
              ? `<div class="move-undo-bar">
                   <span>Last move: <strong>${this.lastMovedCount}</strong> file${this.lastMovedCount === 1 ? "" : "s"} moved into ingestion folder.</span>
                   <div class="settings-row-inline">
                     ${this.lastMovedTracks.length ? `<button type="button" id="set-move-play-now" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>Play Now</button>` : ""}
                     <button type="button" id="set-move-undo" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>${this.moveBusy ? "Undoing…" : "Undo Last Move"}</button>
                   </div>
                 </div>`
              : ""
          }
        </div>`
            : ""
        }

        <h3>OS File Manager Context Menu</h3>
        <label class="settings-toggle-card">
          <div>
            <div class="settings-card-title">Right-click "Play in music-deck" &amp; "Add to current playlist"</div>
            <div class="settings-hint">${esc(sm?.detail ?? "Registers on audio files and folders without admin privileges.")}</div>
          </div>
          <input type="checkbox" id="set-shell-menu" ${sm?.enabled ? "checked" : ""} ${sm && !sm.supported ? "disabled" : ""} />
        </label>

        <h3>Library Table &amp; Row Density</h3>
        <div class="settings-field">
          <span class="settings-label">Row Height (integer-locked for smooth scrolling)</span>
          <div class="settings-seg">
            ${densities
              .map(
                (d) =>
                  `<button type="button" class="settings-seg-btn${store.rowHeight === d.px ? " is-active" : ""}" data-rowh="${d.px}">${d.label}</button>`,
              )
              .join("")}
          </div>
        </div>
        <label class="settings-toggle-card">
          <div>
            <div class="settings-card-title">Show Extended Columns (BPM, Key, Dynamic Range)</div>
            <div class="settings-hint">Adds harmonic and loudness metadata columns to the Library table.</div>
          </div>
          <input type="checkbox" id="set-opt-cols" ${store.optionalCols ? "checked" : ""} />
        </label>
      </div>
    `;

    body.querySelector("#set-add-folder")?.addEventListener("click", async () => {
      try {
        const picked = await api.pickMusicFolder();
        if (!picked) return;
        const nextFolders = folders.some((f) => f.toLowerCase() === picked.toLowerCase())
          ? folders
          : [...folders, picked];
        const ok = await this.saveConfigPatch({ library_folders: nextFolders, onboarding_completed: true });
        if (ok) {
          await api.startLibraryScan();
          toast("Added folder — scanning in background…");
        }
      } catch (e) {
        toast(`Could not add folder: ${e}`, "error");
      }
    });

    body.querySelectorAll<HTMLButtonElement>(".set-rm-folder").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const idx = Number(btn.dataset.idx);
        if (Number.isNaN(idx)) return;
        const nextFolders = folders.filter((_, i) => i !== idx);
        const ok = await this.saveConfigPatch({ library_folders: nextFolders });
        if (ok && nextFolders.length > 0) {
          void api.startLibraryScan().catch(() => {});
          toast("Folder removed — updating library…");
        }
      });
    });

    body.querySelector("#set-rescan")?.addEventListener("click", async () => {
      try {
        await api.startLibraryScan();
        toast("Rescanning music folders…");
      } catch (e) {
        toast(`Rescan failed: ${e}`, "error");
      }
    });

    body.querySelectorAll<HTMLButtonElement>("[data-rowh]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const px = Number(btn.dataset.rowh) as RowDensity;
        if (px === 26 || px === 30 || px === 34) setRowHeight(px);
      });
    });
    body.querySelector<HTMLInputElement>("#set-opt-cols")?.addEventListener("change", (e) => {
      store.optionalCols = (e.target as HTMLInputElement).checked;
      uiPrefs.save({ optionalCols: store.optionalCols });
      store.emit("optional-cols");
    });

    body.querySelector<HTMLInputElement>("#set-move-enabled")?.addEventListener("change", async (e) => {
      const enabled = (e.target as HTMLInputElement).checked;
      this.moveConfirming = false;
      const ok = await this.saveConfigPatch({ move_to_library_enabled: enabled });
      if (!ok) (e.target as HTMLInputElement).checked = !enabled;
    });

    const runUndoLastMove = async (opId: string | null) => {
      if (!opId || this.moveBusy) return;
      this.moveBusy = true;
      this.renderBody();
      try {
        const res = await api.undoMoveToLibrary(opId);
        this.moveBusy = false;
        this.lastMoveOpId = null;
        this.lastMovedCount = 0;
        if (res.failed > 0 || res.skipped > 0) {
          toast(`Undo restored ${res.moved}, skipped ${res.skipped}, failed ${res.failed}: ${res.errors[0] ?? ""}`, "error");
        } else {
          toast(`Restored ${res.moved} file${res.moved === 1 ? "" : "s"} back to original location`);
        }
        this.renderBody();
      } catch (err) {
        this.moveBusy = false;
        toast(`Undo failed: ${err}`, "error");
        this.renderBody();
      }
    };

    const refreshMovePreview = async (destOverride?: string) => {
      const dest = (destOverride ?? body.querySelector<HTMLInputElement>("#set-move-dest")?.value ?? defaultDest).trim();
      const tpl = (body.querySelector<HTMLInputElement>("#set-move-tpl")?.value ?? activeTemplate).trim();
      this.moveDestRoot = dest;
      this.moveTemplate = tpl;
      this.moveConfirming = false;
      if (!dest) {
        this.movePreview = null;
        this.renderBody();
        return;
      }
      if (dest !== (cfg?.ingest_root ?? "")) {
        const saved = await this.saveConfigPatch({ ingest_root: dest });
        if (!saved) {
          this.moveDestRoot = store.appConfig?.config.ingest_root ?? "";
          this.movePreview = null;
          this.renderBody();
          return;
        }
      }
      if (!this.moveSources.length) {
        this.movePreview = null;
        this.renderBody();
        return;
      }
      try {
        this.movePreview = await api.previewMoveToLibrary(this.moveSources, dest, tpl);
        this.renderBody();
      } catch (e) {
        this.movePreview = null;
        toast(`Preview failed: ${e}`, "error");
        this.renderBody();
      }
    };

    body.querySelector("#set-move-dest-pick")?.addEventListener("click", async () => {
      try {
        const picked = await api.pickMusicFolder();
        if (!picked) return;
        this.moveDestRoot = picked;
        const inp = body.querySelector<HTMLInputElement>("#set-move-dest");
        if (inp) inp.value = picked;
        await refreshMovePreview(picked);
      } catch (e) {
        toast(`Folder picker failed: ${e}`, "error");
      }
    });

    body.querySelector<HTMLInputElement>("#set-move-dest")?.addEventListener("change", () => {
      void refreshMovePreview();
    });

    body.querySelector<HTMLInputElement>("#set-move-tpl")?.addEventListener("change", () => {
      void refreshMovePreview();
    });

    body.querySelectorAll<HTMLButtonElement>(".move-preset-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        const tpl = btn.dataset.moveTpl;
        if (!tpl) return;
        this.moveTemplate = tpl;
        const inp = body.querySelector<HTMLInputElement>("#set-move-tpl");
        if (inp) inp.value = tpl;
        if (this.moveSources.length) void refreshMovePreview();
        else this.renderBody();
      });
    });

    const pickSources = async (filesMode: boolean) => {
      try {
        const picked = await api.pickMoveSources(filesMode);
        if (!picked.length) return;
        this.moveSources = picked;
        await refreshMovePreview();
      } catch (e) {
        toast(`Could not pick sources: ${e}`, "error");
      }
    };
    body.querySelector("#set-move-pick-folders")?.addEventListener("click", () => void pickSources(false));
    body.querySelector("#set-move-pick-files")?.addEventListener("click", () => void pickSources(true));
    body.querySelector("#set-move-clear")?.addEventListener("click", () => {
      this.moveSources = [];
      this.movePreview = null;
      this.moveConfirming = false;
      this.renderBody();
    });

    body.querySelector("#set-move-review")?.addEventListener("click", () => {
      this.moveConfirming = true;
      this.renderBody();
    });
    body.querySelector("#set-move-cancel")?.addEventListener("click", () => {
      this.moveConfirming = false;
      this.renderBody();
    });
    body.querySelector<HTMLInputElement>("#set-move-queue-after")?.addEventListener("change", (e) => {
      this.moveQueueAfter = (e.target as HTMLInputElement).checked;
    });
    body.querySelector("#set-move-play-now")?.addEventListener("click", () => {
      if (!this.lastMovedTracks.length) return;
      for (const t of this.lastMovedTracks) store.byId.set(t.id, t);
      void playFrom(this.lastMovedTracks.map((t) => t.id), 0);
      this.close();
    });
    body.querySelector("#set-move-undo")?.addEventListener("click", () => {
      void runUndoLastMove(this.lastMoveOpId);
    });

    body.querySelector("#set-move-confirm")?.addEventListener("click", async () => {
      if (this.moveBusy || !this.moveSources.length) return;
      const dest = (body.querySelector<HTMLInputElement>("#set-move-dest")?.value ?? defaultDest).trim();
      const tpl = (body.querySelector<HTMLInputElement>("#set-move-tpl")?.value ?? activeTemplate).trim();
      this.moveBusy = true;
      this.renderBody();
      try {
        const res = await api.executeMoveToLibrary(this.moveSources, dest, tpl);
        this.moveBusy = false;
        this.moveConfirming = false;
        this.moveSources = [];
        this.movePreview = null;
        this.lastMoveOpId = res.undo_available && res.moved > 0 ? res.operation_id : null;
        this.lastMovedCount = res.moved;
        this.lastMovedTracks = res.moved_tracks ?? [];
        let addedTarget: string | null = null;
        if (this.lastMovedTracks.length) {
          for (const t of this.lastMovedTracks) store.byId.set(t.id, t);
          if (this.moveQueueAfter) {
            addedTarget = this.onTracksMoved ? await this.onTracksMoved(this.lastMovedTracks) : null;
            if (!addedTarget) {
              enqueueAfterCurrent(this.lastMovedTracks.map((t) => t.id));
              addedTarget = "Queue";
            }
          }
        }
        const lockedCount = res.locked_sources?.length ?? 0;
        if (lockedCount > 0) {
          toast(
            `${lockedCount} file${lockedCount === 1 ? "" : "s"} copied safely, but original source was locked (stop playback and retry cleanup).`,
            "error",
          );
        } else if (res.failed > 0) {
          toast(`Moved ${res.moved}, skipped ${res.skipped}, failed ${res.failed}: ${res.errors[0] ?? ""}`, "error");
        } else if (this.lastMoveOpId && res.moved > 0) {
          const opIdSnapshot = this.lastMoveOpId;
          const qNote = addedTarget ? ` & added to ${addedTarget}` : "";
          toastAction({
            message: `Moved ${res.moved} file${res.moved === 1 ? "" : "s"}${qNote}`,
            onUndo: () => void runUndoLastMove(opIdSnapshot),
          });
        } else {
          toast(`Moved ${res.moved} file${res.moved === 1 ? "" : "s"}`);
        }
        this.renderBody();
      } catch (e) {
        this.moveBusy = false;
        this.moveConfirming = false;
        toast(`Move failed: ${e}`, "error");
        this.renderBody();
      }
    });

    body.querySelector<HTMLInputElement>("#set-shell-menu")?.addEventListener("change", async (e) => {
      const checked = (e.target as HTMLInputElement).checked;
      try {
        this.shellMenuStatus = await api.setShellMenuEnabled(checked);
        toast(this.shellMenuStatus.enabled ? "OS context menu registered" : "OS context menu removed");
        this.renderBody();
      } catch (err) {
        toast(`Context menu update failed: ${err}`, "error");
        (e.target as HTMLInputElement).checked = !checked;
      }
    });
  }

  private renderShortcuts(body: HTMLElement) {
    const bindings = keymap.getAll();
    const conflicts = findConflicts(bindings);
    const gh = store.appConfig?.config.global_hotkeys ?? { previous: "F9", toggle: "F10", next: "F11" };
    const globalDefs: { id: "toggle" | "previous" | "next"; label: string }[] = [
      { id: "toggle", label: "Global Play / Pause" },
      { id: "previous", label: "Global Previous track" },
      { id: "next", label: "Global Next track" },
    ];

    const renderGlobalRow = (g: { id: "toggle" | "previous" | "next"; label: string }) => {
      const rec = this.recordingTarget?.kind === "global" && this.recordingTarget.id === g.id;
      const val = gh[g.id] ?? "";
      return `
        <div class="shortcut-row">
          <span>${esc(g.label)}</span>
          <button type="button" class="shortcut-btn${rec ? " is-recording" : ""}" data-rec-global="${g.id}">
            ${rec ? "Press keys… (Esc cancel · Backspace clear)" : esc(formatChord(val))}
          </button>
        </div>`;
    };

    const renderWinRow = (id: ActionId, label: string) => {
      const rec = this.recordingTarget?.kind === "window" && this.recordingTarget.id === id;
      const hasConflict = conflicts.has(id);
      return `
        <div class="shortcut-row">
          <span>${esc(label)}${hasConflict ? ` <span class="shortcut-conflict">Conflict</span>` : ""}</span>
          <button type="button" class="shortcut-btn${rec ? " is-recording" : ""}${hasConflict ? " is-conflict" : ""}" data-rec-win="${id}">
            ${rec ? "Press keys… (Esc cancel · Backspace clear)" : esc(formatChord(bindings[id]))}
          </button>
        </div>`;
    };

    body.innerHTML = `
      <div class="settings-section">
        <div class="settings-head-inline">
          <h3>System-Wide Global Transport Hotkeys</h3>
          <button type="button" class="settings-btn" id="set-reset-shortcuts">Reset All to Defaults</button>
        </div>
        <p class="settings-hint">Work even when music-deck is minimized or in the background (Windows, macOS, Linux). Click any shortcut to rebind.</p>
        <div class="settings-info-card">
          ${globalDefs.map(renderGlobalRow).join("")}
        </div>

        <h3>In-Window Shortcuts</h3>
        <div class="settings-info-card">
          ${SHORTCUT_ACTIONS.map((a) => renderWinRow(a.id, a.label)).join("")}
        </div>
      </div>
    `;

    body.querySelectorAll<HTMLButtonElement>("[data-rec-global]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const id = btn.dataset.recGlobal as "previous" | "toggle" | "next";
        this.recordingTarget = { kind: "global", id };
        keymap.recording = true;
        this.renderBody();
      });
    });

    body.querySelectorAll<HTMLButtonElement>("[data-rec-win]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const id = btn.dataset.recWin as ActionId;
        this.recordingTarget = { kind: "window", id };
        keymap.recording = true;
        this.renderBody();
      });
    });

    body.querySelector("#set-reset-shortcuts")?.addEventListener("click", async () => {
      this.stopRecording();
      keymap.resetAll();
      await this.saveConfigPatch({ global_hotkeys: { previous: "F9", toggle: "F10", next: "F11" } });
      toast("All shortcuts reset to defaults");
      this.renderBody();
    });
  }

  private renderCore(body: HTMLElement) {
    const cfg = store.appConfig?.config;
    const isExt = cfg?.mode === "external_core";
    const d = store.daemon;
    const hw = this.aiReadiness;
    const statusText = !isExt
      ? "Disabled (Running in Standalone Local Mode)"
      : d.status === "online"
        ? `Online${d.wsConnected ? " (Live WebSocket)" : " (HTTP)"}${d.lastSyncAt ? ` · synced ${d.lastSyncAt.slice(11, 19)}` : ""}`
        : d.status === "connecting"
          ? "Connecting…"
          : `Offline${d.lastError ? ` · ${d.lastError}` : ""}`;
    const st = this.stemStats;
    const pct = st && st.cap_bytes > 0 ? Math.min(100, Math.round((st.bytes / st.cap_bytes) * 100)) : 0;

    const hwLabel = hw
      ? hw.accelerator === "cuda"
        ? `NVIDIA CUDA (${hw.gpu_name ?? "GPU"})`
        : hw.accelerator === "mps"
          ? "Apple Silicon (MPS)"
          : "CPU Mode"
      : "Detecting…";

    const tsIpResolved = cfg?.core_tailscale_ip ?? this.tailscaleStatus?.ipv4 ?? null;
    const mobileUrl = this.tailscaleStatus?.mobile_url ?? (tsIpResolved ? `http://${tsIpResolved}:7700/mobile` : null);
    const step1Done = Boolean(tsIpResolved);
    const step2Done = Boolean(cfg?.core_tailscale_enabled && cfg?.core_bearer_token && tsIpResolved);

    body.innerHTML = `
      <div class="settings-section">
        <h3>Library &amp; AI Mode</h3>
        <div class="settings-seg">
          <button type="button" class="settings-seg-btn${!isExt ? " is-active" : ""}" data-mode="standalone">Standalone Player (No Python)</button>
          <button type="button" class="settings-seg-btn${isExt ? " is-active" : ""}" data-mode="external_core">AI Engine (music-core)</button>
        </div>

        <div class="settings-info-card">
          <div class="settings-kv-row"><span class="muted">AI Engine Status</span><span>${esc(statusText)}</span></div>
          <div class="settings-kv-row"><span class="muted">Hardware Acceleration</span><span>${esc(hwLabel)}</span></div>
          <div class="settings-kv-row"><span class="muted">uv Python Manager</span><span>${hw ? (hw.uv_available ? "Detected on PATH" : "Not installed") : "Checking…"}</span></div>
          <div class="settings-kv-row"><span class="muted">Ableton Live</span><span>${hw ? (hw.ableton_detected ? esc(hw.ableton_path) : "Not detected") : "Checking…"}</span></div>
          <div class="settings-kv-row"><span class="muted">M4L Bridge Device</span><span>${hw ? (hw.m4l_bridge_installed ? "Installed (Music Core Bridge.amxd)" : "Not installed") : "Checking…"}</span></div>
          <div class="settings-kv-row"><span class="muted">Tracks Indexed</span><span>${store.tracks.length.toLocaleString()}</span></div>
        </div>

        <h3>Tailscale &amp; Mobile Stream</h3>
        <div class="settings-info-card">
          <div class="settings-kv-row">
            <span class="muted">Tailscale IPv4</span>
            <span>${this.tailscaleStatus ? (this.tailscaleStatus.ipv4 ? esc(this.tailscaleStatus.ipv4) : this.tailscaleStatus.installed ? "Installed (not connected)" : "Not detected") : "Detecting…"}</span>
          </div>
          <label class="settings-field" style="margin-top:8px">
            <div class="settings-row-inline" style="justify-content:space-between">
              <span class="settings-label">Bind Tailscale &amp; Enable /mobile PWA</span>
              <input type="checkbox" id="set-ts-enabled"${cfg?.core_tailscale_enabled ? " checked" : ""} />
            </div>
          </label>
          <label class="settings-field" style="margin-top:8px">
            <span class="settings-label">Tailscale Bind IP</span>
            <input type="text" id="set-ts-ip" class="settings-input" value="${esc(cfg?.core_tailscale_ip ?? this.tailscaleStatus?.ipv4 ?? "")}" placeholder="e.g. 100.x.y.z" />
          </label>
          <label class="settings-field" style="margin-top:8px">
            <span class="settings-label">Capability Bearer Token (required for non-loopback bind)</span>
            <div class="settings-row-inline">
              <input type="${this.showCoreToken ? "text" : "password"}" id="set-core-token" class="settings-input" value="${esc(cfg?.core_bearer_token ?? "")}" placeholder="64-char hex secret token" autocomplete="off" />
              <button type="button" id="set-toggle-token" class="settings-btn">${this.showCoreToken ? "Hide" : "Reveal"}</button>
              <button type="button" id="set-gen-token" class="settings-btn">Generate</button>
              <button type="button" id="set-copy-token" class="settings-btn">Copy</button>
            </div>
          </label>
          <div class="settings-row-inline" style="margin-top:10px">
            <button type="button" id="set-save-ts" class="settings-btn">Save &amp; Restart Engine</button>
            <button type="button" id="set-copy-mobile-url" class="settings-btn"${tsIpResolved ? "" : " disabled"}>Copy /mobile URL</button>
            <button type="button" id="set-copy-phone-setup" class="settings-btn"${tsIpResolved ? "" : " disabled"}>Copy Phone Setup</button>
          </div>
          <div class="settings-hint">Mobile URL: ${esc(mobileUrl ?? "Detect Tailscale IP to enable")}</div>

          <div class="settings-steps">
            <div class="settings-steps-title">iPhone &amp; Android Quick-Start</div>
            <ol class="settings-steps-list">
              <li class="${step1Done ? "is-done" : ""}">
                <span class="settings-step-badge">${step1Done ? "✓" : "1"}</span>
                <span><strong>Install Tailscale</strong> on this PC and your phone, and sign into the same Tailscale account${tsIpResolved ? ` (detected <code>${esc(tsIpResolved)}</code>)` : ""}.</span>
              </li>
              <li class="${step2Done ? "is-done" : ""}">
                <span class="settings-step-badge">${step2Done ? "✓" : "2"}</span>
                <span><strong>Enable &amp; Save here:</strong> check <em>Bind Tailscale &amp; Enable /mobile PWA</em> above (auto-generates a secure Bearer Token) and click <em>Save &amp; Restart Engine</em>.</span>
              </li>
              <li>
                <span class="settings-step-badge">3</span>
                <span><strong>Open on your phone:</strong> visit <code>${esc(mobileUrl ?? "http://<tailscale-ip>:7700/mobile")}</code> in Safari (iPhone) or Chrome (Android) and paste your Bearer Token once to sign in.</span>
              </li>
              <li>
                <span class="settings-step-badge">4</span>
                <span><strong>Add to Home Screen:</strong> in Safari tap <em>Share → Add to Home Screen</em> for full-screen playback, lock-screen controls, and automatic AAC 160k / Opus / FLAC streaming.</span>
              </li>
            </ol>
          </div>
        </div>

        <div class="settings-info-card">
          <label class="settings-field">
            <span class="settings-label">External music-core Index Folder</span>
            <div class="settings-row-inline">
              <input type="text" id="set-ext-root" class="settings-input" value="${esc(cfg?.external_index_root ?? "")}" placeholder="e.g. D:\\Music_Index or ~/Music_Index" />
              <button type="button" id="set-pick-ext" class="settings-btn">Browse…</button>
            </div>
          </label>
          <label class="settings-field" style="margin-top:8px">
            <span class="settings-label">music-core Checkout Folder (optional, for auto-start)</span>
            <div class="settings-row-inline">
              <input type="text" id="set-core-dir" class="settings-input" value="${esc(cfg?.core_dir ?? "")}" placeholder="e.g. C:\\path\\to\\music-core (or set MUSIC_CORE_DIR)" />
              <button type="button" id="set-pick-core-dir" class="settings-btn">Browse…</button>
            </div>
          </label>
          <label class="settings-field" style="margin-top:8px">
            <span class="settings-label">music-core Server URL (optional)</span>
            <input type="text" id="set-core-url" class="settings-input" value="${esc(cfg?.core_url ?? "")}" placeholder="Leave blank for default local server" />
          </label>
          <div class="settings-row-inline" style="margin-top:10px">
            <button type="button" id="set-save-core" class="settings-btn">Save &amp; Apply</button>
            ${isExt ? `<button type="button" id="set-sync-now" class="settings-btn">Sync Library Now</button>` : ""}
          </div>
          <div class="settings-hint">Tracks use identical content-addressed IDs in both modes, so your likes, play counts, and crates carry over seamlessly.</div>
        </div>

        <h3>Stem Cache</h3>
        <div class="settings-info-card">
          <div class="settings-kv-row">
            <span class="muted">Cache usage</span>
            <span>${st ? `${fmtBytes(st.bytes)} / ${fmtBytes(st.cap_bytes)} (${st.file_count} files)` : "Reading…"}</span>
          </div>
          <div class="settings-bar"><div class="settings-bar-fill" style="width:${pct}%"></div></div>
          <div class="settings-hint">${esc(st?.path ?? store.appConfig?.index_root ?? "Local Data")} · automatically pruned when approaching 40 GB</div>
        </div>
      </div>
    `;

    body.querySelectorAll<HTMLButtonElement>("[data-mode]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const mode = btn.dataset.mode === "external_core" ? "external_core" : "standalone";
        const ok = await this.saveConfigPatch({ mode });
        if (ok) {
          toast(mode === "external_core" ? "Switched to AI Engine (music-core) mode" : "Switched to Standalone mode");
          try {
            await loadLibrary();
          } catch {
            /* catalog may not be scanned yet */
          }
        }
      });
    });

    body.querySelector("#set-pick-ext")?.addEventListener("click", async () => {
      const picked = await api.pickMusicFolder().catch(() => null);
      if (picked) {
        const inp = body.querySelector<HTMLInputElement>("#set-ext-root");
        if (inp) inp.value = picked;
      }
    });

    body.querySelector("#set-pick-core-dir")?.addEventListener("click", async () => {
      const picked = await api.pickMusicFolder().catch(() => null);
      if (picked) {
        const inp = body.querySelector<HTMLInputElement>("#set-core-dir");
        if (inp) inp.value = picked;
      }
    });

    body.querySelector("#set-save-core")?.addEventListener("click", async () => {
      const extRoot = body.querySelector<HTMLInputElement>("#set-ext-root")?.value.trim() || null;
      const coreDir = body.querySelector<HTMLInputElement>("#set-core-dir")?.value.trim() || null;
      const coreUrl = body.querySelector<HTMLInputElement>("#set-core-url")?.value.trim() || null;
      const ok = await this.saveConfigPatch({
        external_index_root: extRoot,
        core_dir: coreDir,
        core_url: coreUrl,
        mode: extRoot || coreDir || coreUrl ? "external_core" : cfg?.mode ?? "standalone",
      });
      if (ok) {
        toast("Engine settings saved");
        try {
          await loadLibrary();
        } catch {
          /* ignore if not yet built */
        }
      }
    });

    body.querySelector("#set-sync-now")?.addEventListener("click", async () => {
      toast("Syncing library…");
      const ok = await reconnectDaemon();
      if (ok) toast("Library sync complete");
    });

    body.querySelector("#set-toggle-token")?.addEventListener("click", () => {
      this.showCoreToken = !this.showCoreToken;
      const inp = body.querySelector<HTMLInputElement>("#set-core-token");
      const btn = body.querySelector<HTMLButtonElement>("#set-toggle-token");
      if (inp) inp.type = this.showCoreToken ? "text" : "password";
      if (btn) btn.textContent = this.showCoreToken ? "Hide" : "Reveal";
    });

    body.querySelector("#set-gen-token")?.addEventListener("click", async () => {
      try {
        const tok = await api.generateCoreToken();
        const inp = body.querySelector<HTMLInputElement>("#set-core-token");
        if (inp) inp.value = tok;
        toast("Generated 64-char bearer token (click Save & Restart Engine to apply)");
      } catch (e) {
        toast(`Could not generate token: ${e}`, "error");
      }
    });

    body.querySelector("#set-copy-token")?.addEventListener("click", async () => {
      const tok = body.querySelector<HTMLInputElement>("#set-core-token")?.value.trim() ?? "";
      if (!tok) {
        toast("No bearer token to copy", "error");
        return;
      }
      await navigator.clipboard.writeText(tok).catch(() => {});
      toast("Bearer token copied");
    });

    body.querySelector("#set-ts-enabled")?.addEventListener("change", async (e) => {
      const checked = (e.target as HTMLInputElement).checked;
      if (checked) {
        const tokInp = body.querySelector<HTMLInputElement>("#set-core-token");
        if (tokInp && !tokInp.value.trim()) {
          const tok = await api.generateCoreToken().catch(() => "");
          if (tok) tokInp.value = tok;
        }
        const ipInp = body.querySelector<HTMLInputElement>("#set-ts-ip");
        if (ipInp && !ipInp.value.trim() && this.tailscaleStatus?.ipv4) {
          ipInp.value = this.tailscaleStatus.ipv4;
        }
      }
    });

    body.querySelector("#set-save-ts")?.addEventListener("click", async () => {
      const enabled = Boolean(body.querySelector<HTMLInputElement>("#set-ts-enabled")?.checked);
      let token = body.querySelector<HTMLInputElement>("#set-core-token")?.value.trim() || null;
      const tsIp = body.querySelector<HTMLInputElement>("#set-ts-ip")?.value.trim() || this.tailscaleStatus?.ipv4 || null;
      if (enabled && !token) {
        token = await api.generateCoreToken().catch(() => null);
      }
      const ok = await this.saveConfigPatch({
        core_tailscale_enabled: enabled,
        core_tailscale_ip: tsIp,
        core_bearer_token: token,
      });
      if (ok) {
        toast(enabled ? "Tailscale & Bearer auth saved — restarting music-core" : "Auth settings saved — restarting music-core");
      }
    });

    body.querySelector("#set-copy-mobile-url")?.addEventListener("click", async () => {
      const ip = body.querySelector<HTMLInputElement>("#set-ts-ip")?.value.trim() || this.tailscaleStatus?.ipv4;
      const url = this.tailscaleStatus?.mobile_url ?? (ip ? `http://${ip}:7700/mobile` : null);
      if (!url) {
        toast("Tailscale IP not detected", "error");
        return;
      }
      await navigator.clipboard.writeText(url).catch(() => {});
      toast(`Copied ${url}`);
    });

    body.querySelector("#set-copy-phone-setup")?.addEventListener("click", async () => {
      const ip = body.querySelector<HTMLInputElement>("#set-ts-ip")?.value.trim() || this.tailscaleStatus?.ipv4;
      const url = this.tailscaleStatus?.mobile_url ?? (ip ? `http://${ip}:7700/mobile` : null);
      const tok = body.querySelector<HTMLInputElement>("#set-core-token")?.value.trim() || "";
      if (!url) {
        toast("Tailscale IP not detected", "error");
        return;
      }
      const text = [
        "Music Deck Mobile Setup",
        `URL: ${url}`,
        tok ? `Token: ${tok}` : "Token: (generate & save in Settings -> AI Engine & Studio first)",
        "iPhone: Open URL in Safari -> paste Token -> Share -> Add to Home Screen",
      ].join("\n");
      await navigator.clipboard.writeText(text).catch(() => {});
      toast("Copied mobile URL & setup instructions");
    });
  }

  private renderDiag(body: HTMLElement) {
    const d = this.lastDiag;
    const upd = store.updateInfo;
    const cfg = store.appConfig?.config;
    if (!d) {
      body.innerHTML = `<p class="muted">Loading diagnostics…</p>`;
      return;
    }
    const renderTable = (rows: Record<string, unknown>[], emptyMsg: string) => {
      const cols = rows.length ? Object.keys(rows[0]) : [];
      return rows.length
        ? `<div class="diag-table-wrap"><table class="diag-table"><thead><tr>${cols.map((c) => `<th scope="col">${esc(c)}</th>`).join("")}</tr></thead><tbody>${rows
            .map((a) => `<tr>${cols.map((c) => `<td>${esc(a[c])}</td>`).join("")}</tr>`)
            .join("")}</tbody></table></div>`
        : `<p class="muted">${emptyMsg}</p>`;
    };
    const anomalies = renderTable(d.anomalies, "No quarantine anomalies.");
    const tasteGaps = renderTable(d.taste_gaps ?? [], "All matched liked favorites are lossless.");
    const log = d.log.length
      ? `<ul class="diag-log">${d.log
          .slice()
          .reverse()
          .map((l) => `<li><time>${esc(l.at.slice(11, 19))}</time> <b>${esc(l.source)}</b> ${esc(l.message)}</li>`)
          .join("")}</ul>`
      : `<p class="muted">No runtime errors.</p>`;
    const e = d.engine;
    const updPct =
      store.updateProgress?.total && store.updateProgress.total > 0
        ? Math.min(100, Math.round((store.updateProgress.downloaded / store.updateProgress.total) * 100))
        : null;
    const updStageLabel = store.updateInstalling
      ? store.updateProgress?.stage === "installing"
        ? "Installing & relaunching…"
        : updPct != null
          ? `Downloading update (${updPct}%)…`
          : "Downloading update…"
      : null;

    body.innerHTML = `
      <div class="diag-body">
        <section>
          <h3>App Version &amp; Updates</h3>
          <div class="settings-info-card">
            <div class="settings-kv-row"><span class="muted">Installed version</span><span>v${esc(store.appConfig?.app_version ?? "0.5.3")} (${esc(store.appConfig?.platform ?? "desktop")})</span></div>
            <div class="settings-kv-row"><span class="muted">Update status</span><span>${
              updStageLabel
                ? esc(updStageLabel)
                : upd?.update_available
                  ? `Update available: v${esc(upd.latest_version)}${upd.can_auto_install ? " (signed)" : ""}`
                  : upd?.note ?? (upd?.latest_version ? `Up to date (v${esc(upd.latest_version)})` : "Not checked yet")
            }</span></div>
            ${
              store.updateInstalling
                ? `<div class="settings-bar"><div class="settings-bar-fill" style="width:${updPct ?? 100}%"></div></div>`
                : ""
            }
            ${
              upd?.update_available && upd.release_notes
                ? `<div class="settings-hint" style="margin-top:6px;white-space:pre-line">${esc(upd.release_notes.slice(0, 280))}</div>`
                : ""
            }
            <div class="settings-row-inline" style="margin-top:8px">
              ${
                upd?.update_available && upd.can_auto_install
                  ? `<button type="button" id="set-install-update" class="settings-btn settings-btn-primary"${store.updateInstalling ? " disabled" : ""}>${
                      store.updateInstalling ? esc(updStageLabel ?? "Updating…") : `Update &amp; Relaunch (v${esc(upd.latest_version)})`
                    }</button>`
                  : upd?.update_available && upd.release_url
                    ? `<button type="button" id="set-open-release" class="settings-btn">Open Release Page</button>`
                    : ""
              }
              <button type="button" id="set-check-updates" class="settings-btn"${store.updateInstalling ? " disabled" : ""}>Check for Updates</button>
              <label style="display:flex;align-items:center;gap:6px;font-size:12px">
                <input type="checkbox" id="set-auto-updates" ${cfg?.check_updates !== false ? "checked" : ""} />
                <span>Check on startup</span>
              </label>
            </div>
          </div>
        </section>
        <section><h3>Audio engine</h3>${kv({
          mode: e.mode,
          device: e.device,
          container: e.container,
          source: e.sample_rate ? `${codecLabel(e.codec)} ${e.bit_depth}-bit / ${fmtRate(e.sample_rate)}` : "—",
          dac_locked: e.dac_locked,
          note: e.note ?? "—",
        })}</section>
        <section><h3>music-core</h3>${kv({
          reachable: d.core.reachable,
          events_ws: d.core.ws_connected,
          last_sync_at: d.core.last_sync_at ?? "—",
          last_error: d.core.last_error ?? "—",
        })}</section>
        <section><h3>Catalog</h3>${kv(d.catalog)}</section>
        <section><h3>Telemetry</h3>${kv(d.telemetry)}</section>
        <section><h3>Favorites Lossless Gaps <span class="muted">(${(d.taste_gaps ?? []).length})</span></h3>${tasteGaps}</section>
        <section><h3>Quarantine anomalies <span class="muted">(${d.anomalies.length})</span></h3>${anomalies}</section>
        <section><h3>Runtime log <span class="muted">(${d.log.length})</span></h3>${log}</section>
        ${IS_TAURI ? "" : `<p class="muted">Browser preview — data is synthetic and transport is simulated.</p>`}
      </div>
    `;

    body.querySelector("#set-install-update")?.addEventListener("click", () => {
      void installAvailableUpdate();
    });
    body.querySelector("#set-open-release")?.addEventListener("click", () => {
      if (upd?.release_url) void api.openExternalUrl(upd.release_url).catch(() => {});
    });
    body.querySelector("#set-check-updates")?.addEventListener("click", async () => {
      try {
        const res = await api.checkForUpdates();
        store.updateInfo = res;
        store.emit("update");
        toast(res.update_available ? `Version v${res.latest_version} available!` : res.note ?? "music-deck is up to date");
      } catch (err) {
        toast(`Update check failed: ${err}`, "error");
      }
    });
    body.querySelector<HTMLInputElement>("#set-auto-updates")?.addEventListener("change", (ev) => {
      void this.saveConfigPatch({ check_updates: (ev.target as HTMLInputElement).checked });
    });
  }
}
