// Tabbed Settings dialog (Ctrl+,) with Folders, Shortcuts recorder, AI/Engine setup,
// Updates, and Diagnostics, plus the live `?` Hotkey Sheet.

import {
  api,
  IS_TAURI,
  type AiReadiness,
  type AppConfig,
  type ApprovedMovePair,
  type AudioDeviceInfo,
  type CudaRuntimeStatus,
  type Diagnostics,
  type LocalSidecarStatus,
  type MovePreviewItem,
  type MovePreviewResult,
  type MoveProgress,
  type ShellMenuStatus,
  type StemCacheStats,
  type TailscaleStatus,
  type TasteHeadStatus,
  type Track,
} from "../api";
import { escapeStack, uiPrefs, type RowDensity } from "../dom";
import { FREE_SPACE_HEADROOM_BYTES, heldCompanions, moveSpaceShortfall } from "../moveOps";
import {
  eventToChord,
  findConflicts,
  formatChord,
  keymap,
  SHORTCUT_ACTIONS,
  type ActionId,
} from "../keymap";
import {
  enqueueAfterCurrent,
  installAvailableUpdate,
  loadLibrary,
  playFrom,
  recordMovedPaths,
  forgetMovedPaths,
  refreshCoreHealth,
  reconnectDaemon,
  setFollowPlaying,
  setRowHeight,
  setSurpriseScope,
  store,
  saveConfigPatch as saveConfigPatchToDisk,
} from "../store";
import { toast, toastAction } from "../toast";
import { acknowledgeStandalone } from "../modeMismatch";
import { codecLabel, fmtRate } from "../format";
import { esc } from "../html";
import { pathKey, samePath } from "../pathKey";

export type SettingsTab = "audio" | "playback" | "library" | "shortcuts" | "core" | "mobile" | "diag";

function normalizeTab(tab: SettingsTab): Exclude<SettingsTab, "playback"> {
  return tab === "playback" ? "audio" : tab;
}

function statusDot(tone: "ok" | "warn" | "err" | "muted"): string {
  return `<span class="settings-status-dot is-${tone}" aria-hidden="true"></span>`;
}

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
  /** Mode the user clicked but hasn't confirmed yet: a stray click on the toggle only previews. */
  private pendingMode: AppConfig["mode"] | null = null;
  private lastDiag: Diagnostics | null = null;
  private devices: AudioDeviceInfo[] = [];
  private stemStats: StemCacheStats | null = null;
  private cudaRuntime: CudaRuntimeStatus | null = null;
  private confirmingCudaRemove = false;
  private confirmingStemClear = false;
  private confirmingTasteReset = false;
  private aiReadiness: AiReadiness | null = null;
  private localSidecar: LocalSidecarStatus | null = null;
  private tasteHead: TasteHeadStatus | null = null;
  private shellMenuStatus: ShellMenuStatus | null = null;
  /** Whether a Discogs token is stored in the OS credential store (never the token itself). */
  private discogsTokenSaved: boolean | null = null;
  private moveSources: string[] = [];
  private autoPreviewOnOpen = false;
  private moveDestRoot = "";
  private moveTemplate = "";
  private movePreview: MovePreviewResult | null = null;
  private movePreviewLoading = false;
  private moveExcludedSources = new Set<string>();
  private moveExpandedGroups = new Set<string>();
  private moveFilter: "all" | "ready" | "upgrade" | "duplicate" | "issues" = "all";
  private moveConfirming = false;
  private moveQueueAfter = true;
  private lastMoveOpId: string | null = null;
  private lastMoveUndoAvailable = false;
  private lastMovedCount = 0;
  private lastPublishedCount = 0;
  private lastMovedTracks: Track[] = [];
  private moveBusy = false;
  private moveActiveOpId: string | null = null;
  private moveCancelling = false;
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
          <button type="button" role="tab" class="stab" data-stab="audio" aria-selected="true">Audio &amp; Playback</button>
          <button type="button" role="tab" class="stab" data-stab="library" aria-selected="false">Library &amp; Files</button>
          <button type="button" role="tab" class="stab" data-stab="shortcuts" aria-selected="false">Shortcuts</button>
          <button type="button" role="tab" class="stab" data-stab="core" aria-selected="false">AI Engine</button>
          <button type="button" role="tab" class="stab" data-stab="mobile" aria-selected="false">Mobile Stream</button>
          <button type="button" role="tab" class="stab" data-stab="diag" aria-selected="false">Updates &amp; Diagnostics <span id="stab-diag-count" class="muted">(0)</span></button>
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
    store.sub("core-health", () => {
      if (this.dialog.open && this.activeTab === "core") this.renderBody();
    });
    store.sub("density", () => {
      if (this.dialog.open && this.activeTab === "library") this.renderBody();
    });
    store.sub("optional-cols", () => {
      if (this.dialog.open && this.activeTab === "library") this.renderBody();
    });
    store.sub("prefs", () => {
      if (this.dialog.open && this.activeTab === "audio") this.renderBody();
    });
    store.sub("config", () => {
      this.renderHotkeySheet();
      if (
        this.dialog.open &&
        (this.activeTab === "audio" ||
          this.activeTab === "library" ||
          this.activeTab === "core" ||
          this.activeTab === "mobile" ||
          this.activeTab === "shortcuts")
      ) {
        this.renderBody();
      }
    });
    store.sub("scan", () => {
      if (this.dialog.open && this.activeTab === "library") this.renderBody();
    });
    store.sub("move-progress", () => {
      this.updateMoveProgressUi();
    });
    store.sub("update", () => {
      if (this.dialog.open && this.activeTab === "diag") this.renderBody();
    });
    store.sub("cuda-runtime", () => {
      const p = store.cudaRuntimeProgress;
      if (p && (p.stage === "ready" || p.stage === "cancelled" || p.stage === "error")) {
        void api.getCudaRuntimeStatus().then((st) => {
          this.cudaRuntime = st;
          if (this.dialog.open && this.activeTab === "audio") this.renderBody();
        }).catch(() => {});
      } else if (this.dialog.open && this.activeTab === "audio") {
        this.updateCudaProgressUi();
      }
    });
  }

  private updateCudaProgressUi() {
    const p = store.cudaRuntimeProgress;
    if (!p) return;
    const statusEl = this.dialog.querySelector<HTMLElement>("#set-cuda-status-text");
    const barFill = this.dialog.querySelector<HTMLElement>("#set-cuda-bar-fill");
    const progEl = this.dialog.querySelector<HTMLElement>("#set-cuda-progress-text");
    if (!statusEl || !barFill || !progEl) {
      // Transitioned into downloading state (progress bar not yet rendered): re-render once.
      this.renderBody();
      return;
    }
    const pct = p.total_bytes > 0 ? Math.min(100, Math.round((p.downloaded_bytes / p.total_bytes) * 100)) : 0;
    const verb =
      p.stage === "verifying" ? "Verifying SHA-256" : p.stage === "extracting" ? "Extracting DLLs" : "Downloading";
    statusEl.textContent = `${verb} ${p.component_index}/${p.component_count} · ${p.component_name}`;
    barFill.style.width = `${pct}%`;
    progEl.textContent = `${fmtBytes(p.downloaded_bytes)} / ${fmtBytes(p.total_bytes)} (${pct}%)`;
  }

  private isMoveProgressActive(prog: MoveProgress | null): boolean {
    return Boolean(
      prog &&
        (prog.phase === "planning" ||
          prog.phase === "moving" ||
          prog.phase === "pruning" ||
          prog.phase === "undoing"),
    );
  }

  private formatMoveProgress(prog: MoveProgress | null): {
    title: string;
    stats: string;
    pct: number;
    indeterminate: boolean;
    detail: string;
  } {
    if (!prog) {
      return {
        title: "Preparing move…",
        stats: "",
        pct: 0,
        indeterminate: true,
        detail: "Starting file operation…",
      };
    }
    const indeterminate = prog.phase === "planning" || (prog.total === 0 && prog.bytes_total === 0);
    const pct = indeterminate
      ? 100
      : prog.bytes_total > 0
        ? Math.min(100, Math.round((prog.bytes_done / prog.bytes_total) * 100))
        : prog.total > 0
          ? Math.min(100, Math.round((prog.current / prog.total) * 100))
          : 0;
    const title =
      prog.phase === "planning"
        ? "Planning move…"
        : prog.phase === "pruning"
          ? "Cleaning up empty folders…"
          : prog.phase === "undoing"
            ? "Undoing move…"
            : "Moving files…";
    const parts: string[] = [];
    if (prog.total > 0) parts.push(`${prog.current} / ${prog.total} files`);
    if (prog.bytes_total > 0) parts.push(`${fmtBytes(prog.bytes_done)} / ${fmtBytes(prog.bytes_total)}`);
    if (!indeterminate) parts.push(`${pct}%`);
    const extra: string[] = [];
    if (prog.skipped > 0) extra.push(`${prog.skipped} skipped`);
    if (prog.failed > 0) extra.push(`${prog.failed} failed`);
    const fileNote = prog.current_file ? prog.current_file : prog.message;
    const detail = extra.length ? `${fileNote} (${extra.join(", ")})` : fileNote;
    return { title, stats: parts.join(" · "), pct, indeterminate, detail };
  }

  private updateMoveProgressUi() {
    const prog = store.moveProgress;
    if (prog?.operation_id) this.moveActiveOpId = prog.operation_id;
    if (!this.dialog.open || this.activeTab !== "library") return;
    const active = this.moveBusy || this.isMoveProgressActive(prog);
    const box = this.dialog.querySelector<HTMLElement>("#move-progress-box");
    if (!active) {
      if (box) this.renderBody();
      return;
    }
    if (!box) {
      this.renderBody();
      return;
    }
    const fmt = this.formatMoveProgress(prog);
    const titleEl = box.querySelector<HTMLElement>("#move-progress-title");
    const statsEl = box.querySelector<HTMLElement>("#move-progress-stats");
    const fillEl = box.querySelector<HTMLElement>("#move-progress-fill");
    const msgEl = box.querySelector<HTMLElement>("#move-progress-msg");
    if (titleEl) titleEl.textContent = fmt.title;
    if (statsEl) statsEl.textContent = fmt.stats;
    if (fillEl) {
      fillEl.classList.toggle("is-indeterminate", fmt.indeterminate);
      fillEl.style.width = fmt.indeterminate ? "35%" : `${fmt.pct}%`;
    }
    if (msgEl) {
      msgEl.textContent = fmt.detail;
      msgEl.title = fmt.detail;
    }
  }

  private groupMovePreview(mp: MovePreviewResult): Array<{
    key: string;
    label: string;
    items: MovePreviewItem[];
    readyItems: MovePreviewItem[];
    selectedReady: MovePreviewItem[];
    duplicateCount: number;
    upgradeCount: number;
    issueCount: number;
    selectedBytes: number;
  }> {
    const rootNorm = mp.destination_root.replace(/[\\/]+$/, "");
    const rootKey = pathKey(rootNorm);
    const map = new Map<string, { label: string; items: MovePreviewItem[] }>();
    for (const it of mp.items) {
      const lastSep = Math.max(it.destination.lastIndexOf("\\"), it.destination.lastIndexOf("/"));
      const dir = lastSep >= 0 ? it.destination.slice(0, lastSep) : mp.destination_root;
      const key = pathKey(dir);
      let grp = map.get(key);
      if (!grp) {
        let rel = dir;
        // Slice the raw string only when its own prefix is the root (same raw form on both sides).
        if (key.startsWith(`${rootKey}/`) && pathKey(dir.slice(0, rootNorm.length)) === rootKey) {
          rel = dir.slice(rootNorm.length).replace(/^[\\/]+/, "");
        }
        grp = { label: rel || dir, items: [] };
        map.set(key, grp);
      }
      grp.items.push(it);
    }
    const off = this.moveExcludedEffective(mp);
    return [...map.entries()].map(([key, g]) => {
      const readyItems = g.items.filter((i) => i.status === "ready");
      const selectedReady = readyItems.filter((i) => !off.has(i.source));
      const duplicateCount = g.items.filter((i) => i.catalog_match === "duplicate").length;
      const upgradeCount = g.items.filter((i) => i.catalog_match === "upgrade").length;
      const issueCount = g.items.length - readyItems.length;
      const selectedBytes = selectedReady.reduce((acc, i) => acc + i.size_bytes, 0);
      return {
        key,
        label: g.label,
        items: g.items,
        readyItems,
        selectedReady,
        duplicateCount,
        upgradeCount,
        issueCount,
        selectedBytes,
      };
    });
  }

  /** Unchecked sources plus companions held back with a partially selected folder. */
  private moveExcludedEffective(mp: MovePreviewResult): Set<string> {
    const held = heldCompanions(mp.items, this.moveExcludedSources);
    return new Set([...this.moveExcludedSources, ...held]);
  }

  private selectedApprovedPairs(mp: MovePreviewResult | null): ApprovedMovePair[] {
    if (!mp) return [];
    const off = this.moveExcludedEffective(mp);
    return mp.items
      .filter((it) => it.status === "ready" && !off.has(it.source))
      .map((it) => ({
        source: it.source,
        destination: it.destination,
        is_companion: it.is_companion,
        expected_size_bytes: it.size_bytes,
      }));
  }

  private async saveConfigPatch(patch: Partial<AppConfig>): Promise<boolean> {
    // Saves on top of the config as it is now (never stale, never guessed defaults); see store.ts.
    try {
      await saveConfigPatchToDisk(patch);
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
    const resolved = normalizeTab(tab);
    this.activeTab = resolved;
    this.pendingMode = null;
    this.syncTabs();
    this.renderBody();
    if (!this.dialog.open) {
      this.dialog.showModal();
      escapeStack.push("settings-dialog", () => this.close(), trigger ?? null);
    }
    await this.loadTabData(resolved);
  }

  /** Opens Move Files pre-loaded with external/incoming source paths and runs preview immediately. */
  async openMoveWithSources(sources: string[], trigger?: HTMLElement | null) {
    const unique = Array.from(new Set(sources.map((s) => s.trim()).filter(Boolean)));
    if (!unique.length) return;
    if (store.appConfig && !store.appConfig.config.move_to_library_enabled) {
      await this.saveConfigPatch({ move_to_library_enabled: true });
    }
    this.moveSources = unique;
    this.movePreview = null;
    this.moveConfirming = false;
    this.moveExcludedSources.clear();
    this.moveExpandedGroups.clear();
    this.autoPreviewOnOpen = true;
    await this.open("library", trigger);
    const anchor = this.dialog.querySelector<HTMLElement>("#set-move-dest, #set-move-pick-folders");
    anchor?.scrollIntoView({ behavior: "smooth", block: "center" });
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
    const resolved = normalizeTab(tab);
    this.stopRecording();
    this.activeTab = resolved;
    this.pendingMode = null;
    this.syncTabs();
    this.renderBody();
    void this.loadTabData(resolved);
  }

  private syncTabs() {
    this.dialog.querySelectorAll<HTMLButtonElement>(".stab").forEach((btn) => {
      const on = btn.dataset.stab === this.activeTab;
      btn.setAttribute("aria-selected", String(on));
    });
  }

  private async loadTabData(tab: SettingsTab) {
    const resolved = normalizeTab(tab);
    if (resolved === "audio") {
      try {
        const [devs, st, sidecar, taste, cudaSt] = await Promise.all([
          api.listAudioDevices().catch((e) => {
            toast(`Could not list audio devices: ${e}`, "error");
            return this.devices;
          }),
          api.getStemCacheStats().catch(() => null),
          api.localSidecarStatus().catch(() => null),
          api.getTasteHeadStatus().catch(() => null),
          api.getCudaRuntimeStatus().catch(() => null),
        ]);
        this.devices = devs;
        this.stemStats = st;
        this.localSidecar = sidecar;
        this.tasteHead = taste;
        this.cudaRuntime = cudaSt;
        if (this.dialog.open && this.activeTab === "audio") this.renderBody();
      } catch {
        /* ignore */
      }
    } else if (resolved === "library") {
      void api
        .discogsTokenStatus()
        .then((saved) => {
          this.discogsTokenSaved = saved;
          if (this.dialog.open && this.activeTab === "library") this.renderBody();
        })
        .catch(() => {});
      try {
        this.shellMenuStatus = await api.getShellMenuStatus();
        if (this.dialog.open && this.activeTab === "library") this.renderBody();
      } catch {
        /* ignore */
      }
    } else if (resolved === "core") {
      try {
        const [hw] = await Promise.all([
          api.detectAiReadiness().catch(() => null),
          refreshCoreHealth(),
        ]);
        this.aiReadiness = hw;
        if (this.dialog.open && this.activeTab === "core") this.renderBody();
      } catch {
        /* ignore */
      }
    } else if (resolved === "mobile") {
      try {
        this.tailscaleStatus = await api.detectTailscaleStatus().catch(() => null);
        if (this.dialog.open && this.activeTab === "mobile") this.renderBody();
      } catch {
        /* ignore */
      }
    } else if (resolved === "diag") {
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
    if (this.activeTab === "audio" || this.activeTab === "playback") this.renderAudio(body);
    else if (this.activeTab === "library") {
      this.renderLibrary(body);
      this.appendTaggingSection(body);
    } else if (this.activeTab === "shortcuts") this.renderShortcuts(body);
    else if (this.activeTab === "core") this.renderCore(body);
    else if (this.activeTab === "mobile") this.renderMobile(body);
    else this.renderDiag(body);
  }

  /** Settings → Library → Tagging: Discogs personal access token (OS credential store). */
  private appendTaggingSection(body: HTMLElement) {
    const sec = document.createElement("div");
    sec.className = "settings-section";
    const saved = this.discogsTokenSaved;
    sec.innerHTML = `
      <h3>Tagging</h3>
      <div class="settings-info-card">
        <div class="settings-hint settings-hint-top">Find Tags (right-click tracks, or Incoming → Find Tags…) looks up MusicBrainz, and Discogs when a token is set. Tags are edited in place; files are never renamed or moved.</div>
        <label class="settings-field">
          <span class="settings-label">Discogs personal access token</span>
          <input type="password" id="set-discogs-token" class="settings-input" autocomplete="off" spellcheck="false"
            placeholder="${saved ? "Saved in the system credential store (enter a new one to replace)" : "Paste your token"}" />
          <span class="settings-hint">Stored in ${navigator.userAgent.includes("Mac") ? "the macOS Keychain" : "the system credential store"}, never in config.json. Status: ${
            saved == null ? "checking…" : saved ? "saved" : "not set"
          }.</span>
        </label>
        <div class="settings-row">
          <button type="button" class="settings-btn" id="set-discogs-save">Save</button>
          <button type="button" class="settings-btn" id="set-discogs-test" ${saved ? "" : "disabled"}>Test</button>
          <button type="button" class="settings-btn" id="set-discogs-clear" ${saved ? "" : "disabled"}>Remove</button>
          <button type="button" class="settings-btn" id="set-discogs-link">Get a token…</button>
        </div>
      </div>`;
    body.append(sec);
    const input = sec.querySelector<HTMLInputElement>("#set-discogs-token")!;
    sec.querySelector("#set-discogs-save")?.addEventListener("click", async () => {
      const token = input.value.trim();
      if (!token) return toast("Paste a token first", "error");
      try {
        this.discogsTokenSaved = await api.discogsTokenSet(token);
        input.value = "";
        if (this.discogsTokenSaved) toast("Discogs token saved");
        else toast("The credential store did not keep the token: check your system keychain", "error");
      } catch (e) {
        toast(String(e), "error");
      }
      this.renderBody();
    });
    sec.querySelector("#set-discogs-test")?.addEventListener("click", async () => {
      try {
        const user = await api.discogsTokenTest();
        toast(`Discogs token works (signed in as ${user})`);
      } catch (e) {
        toast(`Discogs test failed: ${e}`, "error");
      }
    });
    sec.querySelector("#set-discogs-clear")?.addEventListener("click", async () => {
      try {
        await api.discogsTokenClear();
        this.discogsTokenSaved = false;
        toast("Discogs token removed");
      } catch (e) {
        toast(String(e), "error");
      }
      this.renderBody();
    });
    sec.querySelector("#set-discogs-link")?.addEventListener("click", () => {
      void api.openExternalUrl("https://www.discogs.com/settings/developers").catch((e) => toast(String(e), "error"));
    });
  }

  private renderAudio(body: HTMLElement) {
    const s = store.status;
    const cfg = store.appConfig?.config;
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

    const st = this.stemStats;
    const stemPct = st && st.cap_bytes > 0 ? Math.min(100, Math.round((st.bytes / st.cap_bytes) * 100)) : 0;
    const curCap = cfg?.stem_cache_cap_gb ?? 2;
    const capPresets: [number, string][] = [
      [1, "1 GB (~12–16 songs)"],
      [2, "2 GB (~25–35 songs · Recommended)"],
      [5, "5 GB (~65–85 songs)"],
      [10, "10 GB (~125–170 songs)"],
      [25, "25 GB (~300–425 songs)"],
      [50, "50 GB (~625–850 songs)"],
    ];
    const capOpts = (capPresets.some(([gb]) => gb === curCap)
      ? capPresets
      : [...capPresets, [curCap, `${curCap} GB (custom)`] as [number, string]].sort((a, b) => a[0] - b[0]))
      .map(([gb, label]) => `<option value="${gb}"${gb === curCap ? " selected" : ""}>${label}</option>`)
      .join("");

    const sidecarTone: "ok" | "muted" = this.localSidecar?.loaded ? "ok" : "muted";
    const tasteTone: "ok" | "warn" | "muted" = !this.tasteHead
      ? "muted"
      : this.tasteHead.paused
        ? "warn"
        : this.tasteHead.active
          ? "ok"
          : "muted";

    const cr = this.cudaRuntime;
    const crProg = store.cudaRuntimeProgress;
    const crDownloading = Boolean(
      cr?.downloading ||
        (crProg && (crProg.stage === "downloading" || crProg.stage === "verifying" || crProg.stage === "extracting")),
    );
    const crPct =
      crProg && crProg.total_bytes > 0
        ? Math.min(100, Math.round((crProg.downloaded_bytes / crProg.total_bytes) * 100))
        : 0;
    const crEnabled = Boolean(cfg?.stem_gpu_cuda_enabled ?? cr?.enabled);
    const crTone: "ok" | "warn" | "err" | "muted" = !cr
      ? "muted"
      : crDownloading
        ? "warn"
        : cr.restart_required
          ? "warn"
          : cr.installed && crEnabled
            ? "ok"
            : cr.last_error
              ? "err"
              : "muted";
    const crStatusText = !cr
      ? "Checking…"
      : !cr.supported_platform
        ? "Windows x64 only (using CPU stems)"
        : crDownloading
          ? crProg
            ? `${crProg.stage === "verifying" ? "Verifying SHA-256" : crProg.stage === "extracting" ? "Extracting DLLs" : "Downloading"} ${crProg.component_index}/${crProg.component_count} · ${crProg.component_name}`
            : "Downloading CUDA runtime…"
          : cr.restart_required
            ? cr.installed && crEnabled
              ? "Installed · restart music-deck to switch active stem engine to CUDA"
              : cr.installed
                ? "Disabled · restart music-deck to switch active stem engine to CPU"
                : "Removed · restart music-deck to switch active stem engine to CPU"
            : cr.installed
              ? crEnabled
                ? `Ready (${cr.active_provider ?? "CUDA"} · ${fmtBytes(cr.installed_bytes)} on disk)`
                : `Installed (${fmtBytes(cr.installed_bytes)} on disk · disabled, using CPU)`
              : cr.nvidia_gpu_name
                ? "Not installed (using CPU stems)"
                : "No NVIDIA GPU detected (using CPU stems)";

    body.innerHTML = `
      <div class="settings-section">
        <h3>Audio Output</h3>
        <div class="settings-info-card">
          <label class="settings-field">
            <span class="settings-label">Output Device</span>
            <div class="settings-row-inline">
              <select id="set-device" class="settings-select">${devOpts}</select>
              <button type="button" id="set-device-refresh" class="settings-btn">Refresh</button>
            </div>
            <span class="settings-hint">Now using: <strong>${esc(s?.device ?? "Default")}</strong> (${esc(s?.mode ?? "Shared")})</span>
          </label>
        </div>
        ${
          supportsExcl
            ? `<label class="settings-toggle-card">
                <div>
                  <div class="settings-card-title">Exclusive Mode (Bit-Perfect)</div>
                  <div class="settings-hint">Bypasses the Windows mixer and matches your DAC to each track's native sample rate.</div>
                </div>
                <input type="checkbox" id="set-dac-lock" ${s?.dac_locked ? "checked" : ""} />
              </label>`
            : `<div class="settings-info-card">
                <div class="settings-card-title">Native Shared Audio Output</div>
                <div class="settings-hint">Uses your OS native audio stack (CoreAudio on macOS, PipeWire/ALSA on Linux). Bit-perfect WASAPI Exclusive mode is Windows-only.</div>
              </div>`
        }
        ${s?.note ? `<p class="settings-note">${esc(s.note)}</p>` : ""}
      </div>

      <div class="settings-section">
        <h3>Playback</h3>
        <label class="settings-toggle-card">
          <div>
            <div class="settings-card-title">Follow playing track in Library</div>
            <div class="settings-hint">Scroll to the playing track inside your active filter without clearing filters.</div>
          </div>
          <input type="checkbox" id="set-follow" ${store.followPlaying ? "checked" : ""} />
        </label>
        <label class="settings-toggle-card">
          <div>
            <div class="settings-card-title">Restore last session on startup</div>
            <div class="settings-hint">Reopen your last playlist with the last-played track highlighted and ready to play.</div>
          </div>
          <input type="checkbox" id="set-restore-session" ${uiPrefs.load().restoreSession ? "checked" : ""} />
        </label>
      </div>

      <div class="settings-section">
        <h3>Discovery &amp; Taste</h3>
        <div class="settings-info-card">
          <label class="settings-field">
            <span class="settings-label">Surprise Me Scope</span>
            <select id="set-surprise-scope" class="settings-select">
              <option value="library"${store.surpriseScope === "library" ? " selected" : ""}>Whole Library (unplayed &amp; high-match tracks)</option>
              <option value="filter"${store.surpriseScope === "filter" ? " selected" : ""}>Active Library Filter (pick from currently filtered rows)</option>
            </select>
            <span class="settings-hint">You can also switch this in the Inspector drawer. Likes and dislikes are saved locally on this device.</span>
          </label>
          <div class="settings-divider"></div>
          <div class="settings-kv-row">
            <span class="muted">Similarity Index</span>
            <span class="settings-kv-val">${statusDot(sidecarTone)}${
              this.localSidecar
                ? this.localSidecar.loaded
                  ? `Ready · ${this.localSidecar.mapped_tracks.toLocaleString()} tracks (${fmtBytes(this.localSidecar.hot_ram_bytes)} RAM)`
                  : "Not built yet (using fallback)"
                : "Checking…"
            }</span>
          </div>
          <div class="settings-kv-row">
            <span class="muted">Taste Learning</span>
            <span class="settings-kv-val">${statusDot(tasteTone)}${
              this.tasteHead
                ? this.tasteHead.paused
                  ? `Paused (${this.tasteHead.anchor_count} tracks, ${this.tasteHead.event_count} listens)`
                  : this.tasteHead.active
                    ? `Active · ${Math.round(this.tasteHead.alpha * 100)}% (${this.tasteHead.anchor_count} tracks, ${this.tasteHead.event_count} listens)`
                    : `Warming up · ${this.tasteHead.anchor_count} / ${this.tasteHead.min_events_gate} tracks`
                : "Checking…"
            }</span>
          </div>
          <div class="settings-kv-row">
            <span class="muted">Saved Profile</span>
            <span class="settings-kv-val">${this.tasteHead ? (this.tasteHead.file_bytes > 0 ? fmtBytes(this.tasteHead.file_bytes) : "Not saved yet (< 512 KB)") : "—"}</span>
          </div>
          <div class="settings-row">
            <button type="button" class="settings-btn" id="set-taste-toggle-pause">${this.tasteHead?.paused ? "Resume Learning" : "Pause Learning"}</button>
            ${
              this.confirmingTasteReset
                ? `<button type="button" class="settings-btn danger" id="set-taste-reset-confirm">Confirm Reset</button>
                   <button type="button" class="settings-btn" id="set-taste-reset-cancel">Cancel</button>`
                : `<button type="button" class="settings-btn" id="set-taste-reset">Reset Taste</button>`
            }
          </div>
          <div class="settings-hint">Learns privately on this device from full listens, ratings, and feedback. Zero cloud telemetry.</div>
        </div>
      </div>

      <div class="settings-section">
        <h3>GPU Stem Acceleration (NVIDIA CUDA)</h3>
        <div class="settings-info-card">
          <div class="settings-hint settings-hint-top">Opt-in NVIDIA CUDA 12 + cuDNN 9 runtime for real-time HTDemucs live stems. Falls back cleanly to CPU if unavailable.</div>
          <div class="settings-kv-row">
            <span class="muted">NVIDIA GPU</span>
            <span class="settings-kv-val">${esc(cr ? (cr.nvidia_gpu_name ?? "None detected") : "Checking…")}</span>
          </div>
          <div class="settings-kv-row">
            <span class="muted">Runtime Status</span>
            <span class="settings-kv-val">${statusDot(crTone)}<span id="set-cuda-status-text">${esc(crStatusText)}</span></span>
          </div>
          ${
            crDownloading
              ? `<div class="settings-bar"><div class="settings-bar-fill" id="set-cuda-bar-fill" style="width:${crPct}%"></div></div>
                 <div class="settings-kv-row">
                   <span class="muted">Progress</span>
                   <span class="settings-kv-val" id="set-cuda-progress-text">${crProg ? `${fmtBytes(crProg.downloaded_bytes)} / ${fmtBytes(crProg.total_bytes)} (${crPct}%)` : "Starting…"}</span>
                 </div>
                 <div class="settings-row">
                   <button type="button" class="settings-btn" id="set-cuda-cancel">Cancel Download</button>
                 </div>`
              : cr?.supported_platform
                ? cr.installed
                  ? `<label class="settings-toggle-card" style="margin-top:8px">
                       <div>
                         <div class="settings-card-title">Use NVIDIA CUDA for live stems</div>
                         <div class="settings-hint">Loads pinned ONNX Runtime GPU + CUDA 12 / cuDNN 9 DLLs from local app data.</div>
                       </div>
                       <input type="checkbox" id="set-cuda-enabled" ${crEnabled ? "checked" : ""} />
                     </label>
                     <div class="settings-row" style="margin-top:8px">
                       ${
                         this.confirmingCudaRemove
                           ? `<button type="button" class="settings-btn danger" id="set-cuda-remove-confirm">Confirm Remove (${fmtBytes(cr.installed_bytes)})</button>
                              <button type="button" class="settings-btn" id="set-cuda-remove-cancel">Cancel</button>`
                           : `<button type="button" class="settings-btn" id="set-cuda-remove">Remove Runtime</button>`
                       }
                     </div>`
                  : `<div class="settings-row">
                       <button type="button" class="settings-btn" id="set-cuda-install"${!cr.nvidia_gpu_name ? " disabled" : ""}>Download &amp; Enable (~1.9 GB)</button>
                     </div>`
                : ""
          }
          ${cr?.last_error ? `<div class="settings-hint" style="color:var(--danger,#e06c75)">${esc(cr.last_error)}</div>` : ""}
          ${cr?.install_dir ? `<div class="settings-hint">${esc(cr.install_dir)} · ${esc(cr.pack_version)} · SHA-256 verified</div>` : ""}
        </div>
      </div>

      <div class="settings-section">
        <h3>Saved Stems (Optional)</h3>
        <div class="settings-info-card">
          <div class="settings-hint settings-hint-top">Saves separated instrument tracks (Vocals, Drums, Bass, Other) only when you export or pre-split songs. Live Stem Strip (S) playback runs in memory and uses 0 MB on disk.</div>
          <div class="settings-kv-row">
            <span class="muted">Storage used</span>
            <span class="settings-kv-val">${st ? `${fmtBytes(st.bytes)} / ${fmtBytes(st.cap_bytes)} (${st.file_count} files)` : "Reading…"}</span>
          </div>
          <div class="settings-bar"><div class="settings-bar-fill" style="width:${stemPct}%"></div></div>
          <details class="settings-disclosure"${this.confirmingStemClear ? " open" : ""}>
            <summary>Manage save folder, storage limit &amp; cleanup</summary>
            <div class="settings-disclosure-body">
              <label class="settings-field">
                <span class="settings-label">Save folder</span>
                <div class="settings-row-inline">
                  <input type="text" id="set-stems-root" class="settings-input" value="${esc(cfg?.stems_root ?? "")}" placeholder="Default app data stems folder" />
                  <button type="button" id="set-pick-stems-root" class="settings-btn">Browse…</button>
                  <button type="button" id="set-save-stems-root" class="settings-btn">Save</button>
                </div>
              </label>
              <div class="settings-kv-row">
                <span class="muted">Storage limit</span>
                <select id="set-stem-cache-cap" class="settings-select settings-select-compact">${capOpts}</select>
              </div>
              <div class="settings-row">
                <button type="button" class="settings-btn" id="set-stem-prune"${!st || st.bytes <= st.cap_bytes ? " disabled" : ""}>Trim to Limit</button>
                ${
                  this.confirmingStemClear
                    ? `<button type="button" class="settings-btn danger" id="set-stem-clear-confirm">Confirm Clear (${st?.file_count ?? 0} files)</button>
                       <button type="button" class="settings-btn" id="set-stem-clear-cancel">Cancel</button>`
                    : `<button type="button" class="settings-btn" id="set-stem-clear"${!st || st.file_count === 0 ? " disabled" : ""}>Clear Saved Stems</button>`
                }
              </div>
              <div class="settings-hint">${esc(st?.path ?? store.appConfig?.index_root ?? "Local Data")} · ~60–80 MB per saved song. Lowering the limit automatically removes the oldest saved stems first.</div>
            </div>
          </details>
        </div>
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

    body.querySelector<HTMLInputElement>("#set-follow")?.addEventListener("change", (e) => {
      setFollowPlaying((e.target as HTMLInputElement).checked);
    });
    body.querySelector<HTMLInputElement>("#set-restore-session")?.addEventListener("change", (e) => {
      uiPrefs.save({ restoreSession: (e.target as HTMLInputElement).checked });
    });
    body.querySelector<HTMLSelectElement>("#set-surprise-scope")?.addEventListener("change", (e) => {
      const val = (e.target as HTMLSelectElement).value === "filter" ? "filter" : "library";
      setSurpriseScope(val);
    });

    body.querySelector("#set-taste-toggle-pause")?.addEventListener("click", async () => {
      const nextPaused = !(this.tasteHead?.paused ?? false);
      try {
        this.tasteHead = await api.setTasteHeadPaused(nextPaused);
        toast(nextPaused ? "Taste learning paused" : "Taste learning resumed");
        this.renderBody();
      } catch (e) {
        toast(`Could not update taste learning: ${e}`, "error");
      }
    });
    body.querySelector("#set-taste-reset")?.addEventListener("click", () => {
      this.confirmingTasteReset = true;
      this.renderBody();
    });
    body.querySelector("#set-taste-reset-cancel")?.addEventListener("click", () => {
      this.confirmingTasteReset = false;
      this.renderBody();
    });
    body.querySelector("#set-taste-reset-confirm")?.addEventListener("click", async () => {
      try {
        this.confirmingTasteReset = false;
        this.tasteHead = await api.resetTasteHead();
        toast("Taste profile reset");
        this.renderBody();
      } catch (e) {
        toast(`Could not reset taste profile: ${e}`, "error");
      }
    });

    body.querySelector("#set-cuda-install")?.addEventListener("click", async () => {
      try {
        toast("Downloading NVIDIA CUDA stem runtime (~1.9 GB)…");
        this.cudaRuntime = await api.installCudaRuntime();
        const saved = await this.saveConfigPatch({ stem_gpu_cuda_enabled: true });
        toast(saved ? "NVIDIA CUDA stem runtime installed and enabled" : "CUDA runtime installed, but saving preference failed", saved ? undefined : "error");
        this.renderBody();
      } catch (e) {
        this.cudaRuntime = await api.getCudaRuntimeStatus().catch(() => this.cudaRuntime);
        toast(`CUDA runtime install: ${e}`, "error");
        this.renderBody();
      }
    });
    body.querySelector("#set-cuda-cancel")?.addEventListener("click", async () => {
      try {
        await api.cancelCudaRuntimeInstall();
        toast("Cancelling CUDA runtime download…");
      } catch (e) {
        toast(`Could not cancel download: ${e}`, "error");
      }
    });
    body.querySelector<HTMLInputElement>("#set-cuda-enabled")?.addEventListener("change", async (e) => {
      const enabled = (e.target as HTMLInputElement).checked;
      const ok = await this.saveConfigPatch({ stem_gpu_cuda_enabled: enabled });
      if (ok) {
        this.cudaRuntime = await api.getCudaRuntimeStatus().catch(() => this.cudaRuntime);
        toast(enabled ? "NVIDIA CUDA stems enabled" : "Switched live stems to CPU");
        this.renderBody();
      }
    });
    body.querySelector("#set-cuda-remove")?.addEventListener("click", () => {
      this.confirmingCudaRemove = true;
      this.renderBody();
    });
    body.querySelector("#set-cuda-remove-cancel")?.addEventListener("click", () => {
      this.confirmingCudaRemove = false;
      this.renderBody();
    });
    body.querySelector("#set-cuda-remove-confirm")?.addEventListener("click", async () => {
      try {
        this.confirmingCudaRemove = false;
        this.cudaRuntime = await api.removeCudaRuntime();
        await this.saveConfigPatch({ stem_gpu_cuda_enabled: false });
        toast("NVIDIA CUDA stem runtime removed");
        this.renderBody();
      } catch (e) {
        toast(`Could not remove CUDA runtime: ${e}`, "error");
      }
    });

    const saveStemsRoot = async (raw: string) => {
      const next = raw.trim() || null;
      const ok = await this.saveConfigPatch({ stems_root: next });
      if (ok) {
        this.stemStats = await api.getStemCacheStats().catch(() => this.stemStats);
        toast(next ? `Saved stems folder set to ${next}` : "Saved stems folder reset to default");
        this.renderBody();
      }
    };
    body.querySelector("#set-pick-stems-root")?.addEventListener("click", async () => {
      const picked = await api.pickMusicFolder().catch(() => null);
      if (picked) {
        const inp = body.querySelector<HTMLInputElement>("#set-stems-root");
        if (inp) inp.value = picked;
        await saveStemsRoot(picked);
      }
    });
    body.querySelector("#set-save-stems-root")?.addEventListener("click", async () => {
      const raw = body.querySelector<HTMLInputElement>("#set-stems-root")?.value ?? "";
      await saveStemsRoot(raw);
    });
    body.querySelector<HTMLSelectElement>("#set-stem-cache-cap")?.addEventListener("change", async (ev) => {
      const gb = Number((ev.target as HTMLSelectElement).value);
      if (!Number.isFinite(gb) || gb < 1) return;
      const prevCap = store.appConfig?.config.stem_cache_cap_gb ?? gb;
      const ok = await this.saveConfigPatch({ stem_cache_cap_gb: gb });
      if (ok) {
        this.confirmingStemClear = false;
        this.stemStats =
          gb < prevCap
            ? await api.pruneStemCache(false).catch(() => this.stemStats)
            : await api.getStemCacheStats().catch(() => this.stemStats);
        toast(gb < prevCap ? `Saved stems limit set to ${gb} GB and trimmed` : `Saved stems limit set to ${gb} GB`);
        this.renderBody();
      }
    });
    body.querySelector("#set-stem-prune")?.addEventListener("click", async () => {
      try {
        this.confirmingStemClear = false;
        this.stemStats = await api.pruneStemCache(false);
        toast("Trimmed saved stems to limit");
        this.renderBody();
      } catch (e) {
        toast(`Could not trim saved stems: ${e}`, "error");
      }
    });
    body.querySelector("#set-stem-clear")?.addEventListener("click", () => {
      this.confirmingStemClear = true;
      this.renderBody();
    });
    body.querySelector("#set-stem-clear-cancel")?.addEventListener("click", () => {
      this.confirmingStemClear = false;
      this.renderBody();
    });
    body.querySelector("#set-stem-clear-confirm")?.addEventListener("click", async () => {
      try {
        this.confirmingStemClear = false;
        this.stemStats = await api.pruneStemCache(true);
        toast("Saved stems cleared");
        this.renderBody();
      } catch (e) {
        toast(`Could not clear saved stems: ${e}`, "error");
      }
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
    const moveProg = store.moveProgress;
    const showMoveProg = this.moveBusy || this.isMoveProgressActive(moveProg);
    const moveProgFmt = showMoveProg ? this.formatMoveProgress(moveProg) : null;
    const moveGroups = mp ? this.groupMovePreview(mp) : [];
    const heldSet = mp ? heldCompanions(mp.items, this.moveExcludedSources) : new Set<string>();
    const selectedReadyCount = moveGroups.reduce((acc, g) => acc + g.selectedReady.length, 0);
    const selectedBytes = moveGroups.reduce((acc, g) => acc + g.selectedBytes, 0);
    const spaceShortfall = mp
      ? moveSpaceShortfall(
          moveGroups.flatMap((g) =>
            g.selectedReady.map((i) => ({ size_bytes: i.size_bytes, sameVolume: i.same_volume ?? Boolean(mp.same_volume) })),
          ),
          mp.free_bytes,
        )
      : null;
    const totalIssues = mp ? mp.conflict_count + mp.blocked_count : 0;
    const totalDups = mp?.duplicate_count ?? 0;
    const totalUpgrades = mp?.upgrade_count ?? 0;
    const dupItems = mp ? mp.items.filter((i) => i.status === "ready" && i.catalog_match === "duplicate") : [];
    const allDupsExcluded = dupItems.length > 0 && dupItems.every((i) => this.moveExcludedSources.has(i.source));
    const filteredGroups = moveGroups.filter((g) => {
      if (this.moveFilter === "ready") return g.readyItems.length > 0;
      if (this.moveFilter === "upgrade") return g.upgradeCount > 0;
      if (this.moveFilter === "duplicate") return g.duplicateCount > 0;
      if (this.moveFilter === "issues") return g.issueCount > 0;
      return true;
    });
    const canUndoLastMove = Boolean(this.lastMoveOpId && this.lastMoveUndoAvailable && this.lastMovedCount > 0);
    const showPostMoveBar = this.lastMovedTracks.length > 0 || canUndoLastMove;
    const isUndoing = moveProg?.phase === "undoing";

    body.innerHTML = `
      <div class="settings-section">
        <h3>Music Folders</h3>
        <div class="settings-info-card">
          ${
            isExt
              ? `<div class="settings-kv-row"><span class="muted">Library Source</span><span class="settings-kv-val">Managed by music-core</span></div>
                 <div class="settings-kv-row"><span class="muted">Index Directory</span><span class="settings-kv-val">${esc(store.appConfig?.index_root ?? "—")}</span></div>
                 <div class="settings-hint">Switch to Standalone Player under AI Engine to scan local folders directly in music-deck.</div>`
              : `<div class="settings-folder-list">${folderRows}</div>
                 <div class="settings-row">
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
      </div>

      <div class="settings-section">
        <h3>Table Appearance</h3>
        <div class="settings-info-card">
          <div class="settings-field">
            <span class="settings-label">Row Density</span>
            <div class="settings-seg">
              ${densities
                .map(
                  (d) =>
                    `<button type="button" class="settings-seg-btn${store.rowHeight === d.px ? " is-active" : ""}" data-rowh="${d.px}">${d.label}</button>`,
                )
                .join("")}
            </div>
            <span class="settings-hint">Adjusts vertical spacing in the Library track list.</span>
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

      <div class="settings-section">
        <h3>Move Files to Library</h3>
        <label class="settings-toggle-card">
          <div>
            <div class="settings-card-title">Enable Move Files to Library</div>
            <div class="settings-hint">Off by default so music-deck never moves files unless you opt in. Includes dry-run preview, confirmation, and Undo.</div>
          </div>
          <input type="checkbox" id="set-move-enabled" ${moveEnabled ? "checked" : ""} />
        </label>
        ${
          moveEnabled
            ? `<div class="settings-info-card">
          <div class="settings-hint settings-hint-top">Choose a dedicated output folder for verified Undo, or explicitly select D:\\Music for additive-only moves (no Undo). Existing files are never replaced. D:\\Music_Canonical is always read-only.</div>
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
            <div class="settings-hint">Tokens: <code>{artist}</code> <code>{album}</code> <code>{year}</code> <code>{genre}</code> <code>{disc}</code> <code>{track_num}</code> <code>{title}</code> <code>{filename}</code></div>
          </div>
          <div class="settings-row">
            <button type="button" id="set-move-pick-folders" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>Pick Source Folders…</button>
            <button type="button" id="set-move-pick-files" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>Pick Audio Files…</button>
            ${
              this.moveSources.length
                ? `<button type="button" id="set-move-clear" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>Clear</button>`
                : ""
            }
          </div>
          ${
            this.movePreviewLoading
              ? `<div class="move-preview-loading" role="status" aria-live="polite">
                   <div>Scanning ${this.moveSources.length} source item${this.moveSources.length === 1 ? "" : "s"} &amp; checking library…</div>
                   <div class="settings-bar"><div class="settings-bar-fill is-indeterminate" style="width:35%"></div></div>
                 </div>`
              : mp
              ? `<div class="move-preview-box">
                   <div class="move-preview-summary">
                     <span><strong>${selectedReadyCount}</strong>${selectedReadyCount !== mp.ready_count ? ` / ${mp.ready_count}` : ""} ready (${fmtBytes(selectedBytes)}) across <strong>${moveGroups.length}</strong> folder${moveGroups.length === 1 ? "" : "s"}</span>
                     ${totalUpgrades ? `<span class="move-badge-up">${totalUpgrades} lossy→FLAC upgrade${totalUpgrades === 1 ? "" : "s"}</span>` : ""}
                     ${totalDups ? `<span class="move-badge-warn">${totalDups} possible dup${totalDups === 1 ? "" : "s"}</span>` : ""}
                     ${mp.conflict_count ? `<span class="move-badge-warn">${mp.conflict_count} conflict (skipped)</span>` : ""}
                     ${mp.blocked_count ? `<span class="move-badge-err">${mp.blocked_count} protected (blocked)</span>` : ""}
                   </div>
                   ${
                     spaceShortfall
                       ? `<div class="move-space-warning" role="alert">Not enough free space on the destination drive: this move needs ${fmtBytes(spaceShortfall.requiredBytes)} (plus ${fmtBytes(FREE_SPACE_HEADROOM_BYTES)} headroom) but only ${fmtBytes(spaceShortfall.freeBytes)} is free. Uncheck some files or free up space first.</div>`
                       : ""
                   }
                   ${
                     totalIssues > 0 || totalDups > 0 || totalUpgrades > 0
                       ? `<div class="move-filter-row">
                            <button type="button" class="settings-seg-btn move-filter-btn${this.moveFilter === "all" ? " is-active" : ""}" data-move-filter="all">All <span class="move-filter-cnt">${moveGroups.length}</span></button>
                            <button type="button" class="settings-seg-btn move-filter-btn${this.moveFilter === "ready" ? " is-active" : ""}" data-move-filter="ready">Ready <span class="move-filter-cnt">${mp.ready_count}</span></button>
                            ${totalUpgrades ? `<button type="button" class="settings-seg-btn move-filter-btn${this.moveFilter === "upgrade" ? " is-active" : ""}" data-move-filter="upgrade">Upgrades <span class="move-filter-cnt">${totalUpgrades}</span></button>` : ""}
                            ${totalDups ? `<button type="button" class="settings-seg-btn move-filter-btn${this.moveFilter === "duplicate" ? " is-active" : ""}" data-move-filter="duplicate">Duplicates <span class="move-filter-cnt">${totalDups}</span></button>` : ""}
                            ${totalIssues ? `<button type="button" class="settings-seg-btn move-filter-btn${this.moveFilter === "issues" ? " is-active" : ""}" data-move-filter="issues">Conflicts <span class="move-filter-cnt">${totalIssues}</span></button>` : ""}
                            ${
                              dupItems.length > 0
                                ? `<button type="button" id="set-move-toggle-dups" class="settings-btn move-toggle-dups-btn" ${this.moveBusy ? "disabled" : ""}>${allDupsExcluded ? "Re-check Duplicates" : "Uncheck Duplicates"}</button>`
                                : ""
                            }
                          </div>`
                       : ""
                   }
                   <div class="move-preview-list">
                     ${filteredGroups
                       .map((g) => {
                         const expanded = this.moveExpandedGroups.has(g.key);
                         const allChecked = g.readyItems.length > 0 && g.selectedReady.length === g.readyItems.length;
                         const partial = g.selectedReady.length > 0 && g.selectedReady.length < g.readyItems.length;
                         const visibleRows = expanded
                           ? g.items.filter((it) => {
                               if (this.moveFilter === "ready") return it.status === "ready";
                               if (this.moveFilter === "upgrade") return it.catalog_match === "upgrade";
                               if (this.moveFilter === "duplicate") return it.catalog_match === "duplicate";
                               if (this.moveFilter === "issues") return it.status !== "ready";
                               return true;
                             })
                           : [];
                         return `<div class="move-group">
                           <div class="move-group-head">
                             <input type="checkbox" class="move-group-chk" data-group-key="${esc(g.key)}" ${allChecked ? "checked" : ""} ${partial ? 'data-indeterminate="1"' : ""} ${g.readyItems.length === 0 || this.moveBusy ? "disabled" : ""} aria-label="Include folder ${esc(g.label)}" />
                             <button type="button" class="move-group-toggle" data-group-key="${esc(g.key)}" aria-expanded="${expanded ? "true" : "false"}">
                               <span class="move-group-chev">${expanded ? "▾" : "▸"}</span>
                               <span class="move-group-title" title="${esc(g.label)}">${esc(g.label)}</span>
                             </button>
                             <span class="move-group-meta">${g.selectedReady.length}/${g.readyItems.length} ready${g.upgradeCount ? ` · <span class="move-badge-up">${g.upgradeCount} upg</span>` : ""}${g.duplicateCount ? ` · <span class="move-badge-warn">${g.duplicateCount} dup</span>` : ""}${g.issueCount ? ` · <span class="move-badge-err">${g.issueCount} issue${g.issueCount === 1 ? "" : "s"}</span>` : ""} · ${fmtBytes(g.selectedBytes)}</span>
                           </div>
                           ${
                             expanded
                               ? `<div class="move-group-rows">
                                    ${visibleRows
                                      .map((it) => {
                                        const isReady = it.status === "ready";
                                        const held = isReady && heldSet.has(it.source);
                                        const excluded = isReady && (held || this.moveExcludedSources.has(it.source));
                                        const fname = it.destination.slice(Math.max(it.destination.lastIndexOf("\\"), it.destination.lastIndexOf("/")) + 1);
                                        const matchBadge =
                                          it.catalog_match === "upgrade"
                                            ? `<span class="move-pill-tag move-pill-up" title="${esc(it.catalog_match_detail ?? "")}${it.existing_path ? `\nExisting: ${esc(it.existing_path)}` : ""}">Upgrade</span>`
                                            : it.catalog_match === "duplicate"
                                              ? `<span class="move-pill-tag move-pill-dup" title="${esc(it.catalog_match_detail ?? "")}${it.existing_path ? `\nExisting: ${esc(it.existing_path)}` : ""}">In Library${it.existing_codec ? ` (${esc(it.existing_codec.toUpperCase())})` : ""}</span>`
                                              : "";
                                        const cueBadge =
                                          it.reason === "CUE-linked filename preserved"
                                            ? `<span class="move-pill-tag move-pill-cue" title="${esc(it.reason)}">CUE-linked</span>`
                                            : "";
                                        return `<div class="move-preview-row move-st-${esc(it.status)}${excluded ? " is-excluded" : ""}">
                                          ${isReady ? `<input type="checkbox" class="move-item-chk" data-src="${esc(it.source)}" ${excluded ? "" : "checked"} ${this.moveBusy || held ? "disabled" : ""} ${held ? `title="Stays with the unchecked tracks of this folder"` : ""} />` : `<span class="move-st-dot" title="${esc(it.reason ?? it.status)}"></span>`}
                                          <span class="move-path" title="${esc(it.source)} → ${esc(it.destination)}${it.reason ? ` (${esc(it.reason)})` : ""}">${esc(fname)}</span>
                                          ${cueBadge}${matchBadge}
                                        </div>`;
                                      })
                                      .join("")}
                                  </div>`
                               : ""
                           }
                         </div>`;
                       })
                       .join("")}
                   </div>
                   ${
                     this.moveConfirming
                       ? `<div class="move-confirm-bar">
                            <div class="move-confirm-text">Move <strong>${selectedReadyCount}</strong> approved file${selectedReadyCount === 1 ? "" : "s"} (${fmtBytes(selectedBytes)}) into <code>${esc(mp.destination_root)}</code> and remove empty source folders? Existing library files will never be overwritten.</div>
                            <label class="move-queue-opt"><input type="checkbox" id="set-move-queue-after" ${this.moveQueueAfter ? "checked" : ""} /> Add moved tracks to current playlist (or Queue)</label>
                            <div class="settings-row-inline">
                              <button type="button" id="set-move-confirm" class="settings-btn settings-btn-primary" ${this.moveBusy || selectedReadyCount === 0 ? "disabled" : ""}>${this.moveBusy ? "Moving files…" : "Confirm Move"}</button>
                              <button type="button" id="set-move-cancel" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>Cancel</button>
                            </div>
                          </div>`
                       : `<div class="settings-row">
                            <button type="button" id="set-move-review" class="settings-btn settings-btn-primary" ${this.moveBusy || selectedReadyCount === 0 ? "disabled" : ""}>
                              Review &amp; Move ${selectedReadyCount} File${selectedReadyCount === 1 ? "" : "s"}…
                            </button>
                          </div>`
                   }
                 </div>`
              : ""
          }
          ${
            showMoveProg && moveProgFmt
              ? `<div class="move-progress-box" id="move-progress-box" role="status" aria-live="polite">
                   <div class="move-progress-head">
                     <span id="move-progress-title">${esc(moveProgFmt.title)}</span>
                     <span id="move-progress-stats" class="move-progress-stats">${esc(moveProgFmt.stats)}</span>
                   </div>
                   <div class="settings-bar"><div class="settings-bar-fill${moveProgFmt.indeterminate ? " is-indeterminate" : ""}" id="move-progress-fill" style="width:${moveProgFmt.indeterminate ? "35" : moveProgFmt.pct}%"></div></div>
                   <div class="move-progress-actions">
                     <div class="move-progress-file" id="move-progress-msg" title="${esc(moveProgFmt.detail)}">${esc(moveProgFmt.detail)}</div>
                     ${
                       !isUndoing
                         ? `<button type="button" id="set-move-abort" class="settings-btn" ${this.moveCancelling ? "disabled" : ""}>${this.moveCancelling ? "Cancelling after current file…" : "Cancel Move"}</button>`
                         : ""
                     }
                   </div>
                 </div>`
              : ""
          }
          ${
            showPostMoveBar
              ? `<div class="move-undo-bar">
                   <span>Last move: <strong>${this.lastPublishedCount}</strong> file${this.lastPublishedCount === 1 ? "" : "s"} published${canUndoLastMove ? "" : " (additive-only — no Undo)"}.</span>
                   <div class="settings-row-inline">
                     ${this.lastMovedTracks.length ? `<button type="button" id="set-move-play-now" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>Play Now</button>` : ""}
                     ${canUndoLastMove ? `<button type="button" id="set-move-undo" class="settings-btn" ${this.moveBusy ? "disabled" : ""}>${this.moveBusy ? "Undoing…" : "Undo Last Move"}</button>` : ""}
                   </div>
                 </div>`
              : ""
          }
        </div>`
            : ""
        }
      </div>

      <div class="settings-section">
        <h3>OS Right-Click Menu</h3>
        <label class="settings-toggle-card">
          <div>
            <div class="settings-card-title">Right-click "Play in music-deck" &amp; "Add to current playlist"</div>
            <div class="settings-hint">${esc(sm?.detail ?? "Registers on audio files and folders without admin privileges.")}</div>
          </div>
          <input type="checkbox" id="set-shell-menu" ${sm?.enabled ? "checked" : ""} ${sm && !sm.supported ? "disabled" : ""} />
        </label>
      </div>
    `;

    body.querySelector("#set-add-folder")?.addEventListener("click", async () => {
      try {
        const picked = await api.pickMusicFolder();
        if (!picked) return;
        const nextFolders = folders.some((f) => samePath(f, picked))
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
      store.moveProgress = null;
      this.renderBody();
      try {
        const res = await api.undoMoveToLibrary(opId);
        this.moveBusy = false;
        store.moveProgress = null;
        store.emit("move-progress");
        this.lastMoveOpId = null;
        this.lastMoveUndoAvailable = false;
        this.lastMovedCount = 0;
        this.lastPublishedCount = 0;
        this.lastMovedTracks = [];
        if (res.moved_pairs?.length) forgetMovedPaths(res.moved_pairs);
        // Restored files are back in their download folders: rescan Incoming like a move does.
        store.emit("incoming");
        if (res.failed > 0 || res.skipped > 0 || res.errors.length > 0) {
          toast(`Undo restored ${res.moved}, skipped ${res.skipped}, failed ${res.failed}: ${res.errors[0] ?? ""}`, "error");
        } else {
          toast(`Restored ${res.moved} file${res.moved === 1 ? "" : "s"} back to original location`);
        }
        this.renderBody();
      } catch (err) {
        this.moveBusy = false;
        store.moveProgress = null;
        store.emit("move-progress");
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
      this.movePreviewLoading = true;
      this.renderBody();
      try {
        const preview = await api.previewMoveToLibrary(this.moveSources, dest, tpl);
        this.movePreviewLoading = false;
        this.movePreview = preview;
        this.moveExcludedSources.clear();
        this.moveFilter = "all";
        const groups = this.groupMovePreview(preview);
        this.moveExpandedGroups.clear();
        for (const g of groups) {
          if (groups.length <= 5 || g.issueCount > 0 || g.duplicateCount > 0 || g.upgradeCount > 0) {
            this.moveExpandedGroups.add(g.key);
          }
        }
        this.renderBody();
      } catch (e) {
        this.movePreviewLoading = false;
        this.movePreview = null;
        this.moveExcludedSources.clear();
        this.moveExpandedGroups.clear();
        toast(`Preview failed: ${e}`, "error");
        this.renderBody();
      }
    };

    if (this.autoPreviewOnOpen) {
      this.autoPreviewOnOpen = false;
      if (this.moveSources.length) {
        void refreshMovePreview();
      }
    }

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
      this.moveExcludedSources.clear();
      this.moveExpandedGroups.clear();
      this.moveFilter = "all";
      this.moveConfirming = false;
      this.renderBody();
    });

    body.querySelectorAll<HTMLButtonElement>(".move-filter-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        const f = btn.dataset.moveFilter;
        if (f === "all" || f === "ready" || f === "upgrade" || f === "duplicate" || f === "issues") {
          this.moveFilter = f;
          this.renderBody();
        }
      });
    });

    body.querySelector("#set-move-toggle-dups")?.addEventListener("click", () => {
      if (!dupItems.length) return;
      for (const it of dupItems) {
        if (allDupsExcluded) this.moveExcludedSources.delete(it.source);
        else this.moveExcludedSources.add(it.source);
      }
      this.moveConfirming = false;
      this.renderBody();
    });

    body.querySelectorAll<HTMLInputElement>(".move-group-chk").forEach((chk) => {
      if (chk.dataset.indeterminate === "1") chk.indeterminate = true;
      chk.addEventListener("change", () => {
        const gKey = chk.dataset.groupKey;
        if (!gKey || !this.movePreview) return;
        const grp = this.groupMovePreview(this.movePreview).find((g) => g.key === gKey);
        if (!grp) return;
        for (const it of grp.readyItems) {
          if (chk.checked) this.moveExcludedSources.delete(it.source);
          else this.moveExcludedSources.add(it.source);
        }
        this.moveConfirming = false;
        this.renderBody();
      });
    });

    body.querySelectorAll<HTMLButtonElement>(".move-group-toggle").forEach((btn) => {
      btn.addEventListener("click", () => {
        const gKey = btn.dataset.groupKey;
        if (!gKey) return;
        if (this.moveExpandedGroups.has(gKey)) this.moveExpandedGroups.delete(gKey);
        else this.moveExpandedGroups.add(gKey);
        this.renderBody();
      });
    });

    body.querySelectorAll<HTMLInputElement>(".move-item-chk").forEach((chk) => {
      chk.addEventListener("change", () => {
        const src = chk.dataset.src;
        if (!src) return;
        if (chk.checked) this.moveExcludedSources.delete(src);
        else this.moveExcludedSources.add(src);
        this.moveConfirming = false;
        this.renderBody();
      });
    });

    body.querySelector("#set-move-abort")?.addEventListener("click", async () => {
      if (this.moveCancelling) return;
      this.moveCancelling = true;
      this.renderBody();
      try {
        await api.cancelMoveToLibrary(this.moveActiveOpId);
      } catch (e) {
        this.moveCancelling = false;
        toast(`Could not cancel move: ${e}`, "error");
        this.renderBody();
      }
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
      if (this.moveBusy || !this.movePreview) return;
      const approvedPairs = this.selectedApprovedPairs(this.movePreview);
      if (!approvedPairs.length) return;
      const dest = (body.querySelector<HTMLInputElement>("#set-move-dest")?.value ?? defaultDest).trim();
      const tpl = (body.querySelector<HTMLInputElement>("#set-move-tpl")?.value ?? activeTemplate).trim();
      this.moveBusy = true;
      this.moveCancelling = false;
      this.moveActiveOpId = null;
      store.moveProgress = null;
      this.renderBody();
      try {
        const res = await api.executeMoveToLibrary(this.moveSources, dest, tpl, approvedPairs);
        this.moveBusy = false;
        this.moveCancelling = false;
        this.moveActiveOpId = null;
        store.moveProgress = null;
        store.emit("move-progress");
        this.moveConfirming = false;
        this.moveSources = [];
        this.movePreview = null;
        this.moveExcludedSources.clear();
        this.moveExpandedGroups.clear();
        const lockedCount = res.locked_sources?.length ?? 0;
        const allMovedPairs = [...(res.moved_pairs ?? []), ...(res.locked_sources ?? [])];
        if (allMovedPairs.length) {
          recordMovedPaths(allMovedPairs);
        }
        store.emit("incoming");
        this.lastMoveUndoAvailable = Boolean(res.undo_available && res.moved > 0);
        this.lastMoveOpId = this.lastMoveUndoAvailable ? res.operation_id : null;
        this.lastMovedCount = res.moved;
        this.lastPublishedCount = res.moved + lockedCount;
        this.lastMovedTracks = res.moved_tracks ?? [];
        const relinkCount = res.relinked_playlist_entries ?? 0;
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
        if (res.recovery_needed) {
          toast(
            `Move stopped due to a journal write error (${res.moved} moved, ${res.failed} failed). Check move journal before retrying.`,
            "error",
          );
        } else if (res.cancelled) {
          if (this.lastMoveOpId && res.moved > 0) {
            const opIdSnapshot = this.lastMoveOpId;
            toastAction({
              message: `Move cancelled: ${res.moved} file${res.moved === 1 ? "" : "s"} moved, ${res.skipped} skipped`,
              onUndo: () => void runUndoLastMove(opIdSnapshot),
            });
          } else {
            toast(`Move cancelled (${res.moved} moved, ${res.skipped} skipped)`);
          }
        } else if (lockedCount > 0) {
          toast(
            `${lockedCount} file${lockedCount === 1 ? "" : "s"} copied safely, but original source was locked (stop playback and retry cleanup).`,
            "error",
          );
        } else if (res.failed > 0) {
          toast(`Moved ${res.moved}, skipped ${res.skipped}, failed ${res.failed}: ${res.errors[0] ?? ""}`, "error");
        } else if (this.lastMoveOpId && res.moved > 0) {
          const opIdSnapshot = this.lastMoveOpId;
          const qNote = addedTarget ? ` & added to ${addedTarget}` : "";
          const rNote = relinkCount > 0 ? ` (${relinkCount} playlist ${relinkCount === 1 ? "entry" : "entries"} relinked)` : "";
          toastAction({
            message: `Moved ${res.moved} file${res.moved === 1 ? "" : "s"}${qNote}${rNote}`,
            onUndo: () => void runUndoLastMove(opIdSnapshot),
          });
        } else {
          toast(`Moved ${res.moved} file${res.moved === 1 ? "" : "s"}`);
        }
        this.renderBody();
      } catch (e) {
        this.moveBusy = false;
        this.moveCancelling = false;
        this.moveActiveOpId = null;
        store.moveProgress = null;
        store.emit("move-progress");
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

    const playbackActions = SHORTCUT_ACTIONS.filter((a) => a.group === "Playback");
    const navActions = SHORTCUT_ACTIONS.filter((a) => a.group === "Navigation & Workbench");

    body.innerHTML = `
      <div class="settings-section">
        <div class="settings-head-inline">
          <h3>System-Wide Hotkeys</h3>
          <button type="button" class="settings-btn" id="set-reset-shortcuts">Reset All to Defaults</button>
        </div>
        <p class="settings-hint settings-hint-top">Work even when music-deck is minimized or in the background. Click any shortcut to rebind.</p>
        <div class="settings-info-card">
          ${globalDefs.map(renderGlobalRow).join("")}
        </div>
      </div>

      <div class="settings-section">
        <h3>Playback</h3>
        <div class="settings-info-card">
          ${playbackActions.map((a) => renderWinRow(a.id, a.label)).join("")}
        </div>
      </div>

      <div class="settings-section">
        <h3>Navigation &amp; Workbench</h3>
        <div class="settings-info-card">
          ${navActions.map((a) => renderWinRow(a.id, a.label)).join("")}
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

  /** Inline step shown after clicking the inactive mode: says what changes, then switches on request. */
  private modeSwitchCard(): string {
    const target = this.pendingMode;
    if (!target || target === (store.appConfig?.config.mode ?? "standalone")) return "";
    const label = target === "standalone" ? "Standalone" : "AI Engine";
    const what =
      target === "standalone"
        ? "Plays folders you add here directly. Your music-core library, history and AI features won't show."
        : "Uses music-core's library, history and AI features. Folders added for Standalone won't show.";
    return `
        <div class="settings-mode-switch" role="group" aria-label="Switch mode">
          <span>${esc(what)}</span>
          <div class="settings-mode-switch-actions">
            <button type="button" class="settings-btn" id="set-mode-cancel">Cancel</button>
            <button type="button" class="settings-btn settings-btn-primary" id="set-mode-confirm">Use ${esc(label)}</button>
          </div>
        </div>`;
  }

  private renderCore(body: HTMLElement) {
    const cfg = store.appConfig?.config;
    const isExt = cfg?.mode === "external_core";
    const d = store.daemon;
    const hw = this.aiReadiness;
    const sync = store.coreSync;
    const enrich = store.coreEnrich;
    const syncText = !isExt
      ? "—"
      : !sync
        ? "Waiting for status…"
        : sync.state === "scanning"
          ? `Scanning (${sync.files_scanned.toLocaleString()} checked, ${sync.delta_files.toLocaleString()} new)`
          : sync.state === "projecting"
            ? `Indexing ${sync.delta_files.toLocaleString()} new/changed file${sync.delta_files === 1 ? "" : "s"}…`
            : sync.state === "error"
              ? `Error: ${sync.last_error ?? "Sync failed"}`
              : sync.state === "done"
                ? `Up to date${sync.finished_at ? ` (${sync.finished_at.slice(11, 19)})` : ""}`
                : "Idle";
    const enrichPct =
      enrich && enrich.running
        ? typeof enrich.pct === "number" && enrich.total && enrich.total > 0
          ? Math.min(100, Math.max(0, Math.round(enrich.pct)))
          : null
        : null;
    const enrichText = !isExt
      ? "—"
      : !enrich
        ? "Checking…"
        : enrich.running
          ? enrich.stage === "indexing"
            ? "Updating similarity index… (100%)"
            : enrich.total && enrich.total > 0
              ? `Analyzing tracks · ${(enrich.done ?? 0).toLocaleString()} / ${enrich.total.toLocaleString()} (${enrichPct ?? 0}%)`
              : `Analyzing tracks (${enrich.pending.toLocaleString()} pending)…`
          : enrich.deferred_gpu_busy
            ? `Paused: GPU busy (>2 GB VRAM in use) · ${enrich.pending.toLocaleString()} pending`
            : enrich.pending > 0
              ? `${enrich.pending.toLocaleString()} track${enrich.pending === 1 ? "" : "s"} awaiting analysis`
              : "All tracks analyzed for Search & 3D Galaxy";
    const canRunEnrich = Boolean(isExt && d.status === "online" && enrich && !enrich.running && enrich.pending > 0);
    const statusTone: "ok" | "warn" | "err" | "muted" = !isExt
      ? "muted"
      : d.status === "online"
        ? "ok"
        : d.status === "connecting"
          ? "warn"
          : "err";
    const statusText = !isExt
      ? "Off (Standalone Player)"
      : d.status === "online"
        ? `Online${d.wsConnected ? " (Live)" : " (HTTP)"}${d.lastSyncAt ? ` · synced ${d.lastSyncAt.slice(11, 19)}` : ""}`
        : d.status === "connecting"
          ? "Connecting…"
          : `Offline${d.lastError ? ` · ${d.lastError}` : ""}`;

    const hwLabel = hw
      ? hw.accelerator === "cuda"
        ? `NVIDIA CUDA (${hw.gpu_name ?? "GPU"})`
        : hw.accelerator === "mps"
          ? "Apple Silicon (MPS)"
          : "CPU Mode"
      : "Detecting…";

    body.innerHTML = `
      <div class="settings-section">
        <h3>Library &amp; AI Mode</h3>
        <div class="settings-seg">
          <button type="button" class="settings-seg-btn${!isExt ? " is-active" : ""}${this.pendingMode === "standalone" ? " is-pending" : ""}" data-mode="standalone">Standalone Player (No Python)</button>
          <button type="button" class="settings-seg-btn${isExt ? " is-active" : ""}${this.pendingMode === "external_core" ? " is-pending" : ""}" data-mode="external_core">AI Engine (music-core)</button>
        </div>
        ${this.modeSwitchCard()}
      </div>

      <div class="settings-section">
        <h3>Engine Status &amp; Audio Analysis</h3>
        <div class="settings-info-card">
          <div class="settings-kv-row"><span class="muted">AI Engine Status</span><span class="settings-kv-val">${statusDot(statusTone)}${esc(statusText)}</span></div>
          <div class="settings-kv-row"><span class="muted">Hardware Acceleration</span><span class="settings-kv-val">${esc(hwLabel)}</span></div>
          <div class="settings-kv-row"><span class="muted">Tracks Indexed</span><span class="settings-kv-val">${store.tracks.length.toLocaleString()}</span></div>
          ${
            isExt
              ? `<div class="settings-kv-row"><span class="muted">Library Sync</span><span class="settings-kv-val">${esc(syncText)}</span></div>
                 <div class="settings-kv-row"><span class="muted">Audio Analysis</span><span class="settings-kv-val">${esc(enrichText)}</span></div>
                 ${
                   enrich?.running
                     ? `<div class="settings-bar"><div class="settings-bar-fill${enrichPct == null ? " is-indeterminate" : ""}" style="width:${enrichPct == null ? "35" : enrichPct}%"></div></div>`
                     : ""
                 }
                 ${enrich?.last_error && !enrich.deferred_gpu_busy ? `<div class="settings-hint settings-err-text">${esc(enrich.last_error)}</div>` : ""}
                 <div class="settings-row">
                   <button type="button" id="set-run-enrich" class="settings-btn" ${canRunEnrich ? "" : "disabled"}>${enrich?.running ? "Analyzing…" : "Analyze New Tracks"}</button>
                   <button type="button" id="set-sync-now" class="settings-btn">Sync Library Now</button>
                   <button type="button" id="set-refresh-core-health" class="settings-btn" ${d.status === "online" ? "" : "disabled"}>Refresh Status</button>
                 </div>`
              : ""
          }
        </div>
      </div>

      <div class="settings-section">
        <details class="settings-disclosure">
          <summary>Advanced Paths &amp; Studio Tools (Ableton / M4L)</summary>
          <div class="settings-disclosure-body">
            <div class="settings-kv-row"><span class="muted">Python Manager (uv)</span><span class="settings-kv-val">${hw ? (hw.uv_available ? "Detected on PATH" : "Not installed") : "Checking…"}</span></div>
            <div class="settings-kv-row"><span class="muted">Ableton Live</span><span class="settings-kv-val">${hw ? (hw.ableton_detected ? esc(hw.ableton_path) : "Not detected") : "Checking…"}</span></div>
            <div class="settings-kv-row"><span class="muted">M4L Bridge Device</span><span class="settings-kv-val">${hw ? (hw.m4l_bridge_installed ? "Installed (Music Core Bridge.amxd)" : "Not installed") : "Checking…"}</span></div>
            <div class="settings-divider"></div>
            <label class="settings-field">
              <span class="settings-label">AI Engine Index Folder</span>
              <div class="settings-row-inline">
                <input type="text" id="set-ext-root" class="settings-input" value="${esc(cfg?.external_index_root ?? "")}" placeholder="${esc(store.appConfig?.index_root ? `Auto-detected: ${store.appConfig.index_root}` : "e.g. D:\\Music_Index or ~/Music_Index")}" />
                <button type="button" id="set-pick-ext" class="settings-btn">Browse…</button>
                ${cfg?.external_index_root ? `<button type="button" id="set-auto-ext" class="settings-btn">Use Auto</button>` : ""}
              </div>
              <span class="settings-hint">${
                cfg?.external_index_root
                  ? "Using custom folder. Clear or click Use Auto to return to auto-detection."
                  : store.appConfig?.index_root
                    ? `Auto-detected: ${esc(store.appConfig.index_root)}`
                    : "Leave blank to use the default index folder."
              }</span>
            </label>
            <label class="settings-field">
              <span class="settings-label">music-core Folder (optional, for auto-start)</span>
              <div class="settings-row-inline">
                <input type="text" id="set-core-dir" class="settings-input" value="${esc(cfg?.core_dir ?? "")}" placeholder="${esc(hw?.detected_core_dir ? `Auto-detected: ${hw.detected_core_dir}` : "e.g. C:\\path\\to\\music-core (or set MUSIC_CORE_DIR)")}" />
                <button type="button" id="set-pick-core-dir" class="settings-btn">Browse…</button>
                ${cfg?.core_dir ? `<button type="button" id="set-auto-core-dir" class="settings-btn">Use Auto</button>` : ""}
              </div>
              <span class="settings-hint">${
                cfg?.core_dir
                  ? "Using custom folder. Clear or click Use Auto to return to auto-detection."
                  : hw?.detected_core_dir
                    ? `Auto-detected: ${esc(hw.detected_core_dir)} · Leave blank to keep auto-detecting.`
                    : "Not auto-detected yet — browse to your music-core folder or set MUSIC_CORE_DIR."
              }</span>
            </label>
            <label class="settings-field">
              <span class="settings-label">Custom Server URL (optional)</span>
              <input type="text" id="set-core-url" class="settings-input" value="${esc(cfg?.core_url ?? "")}" placeholder="Leave blank for default local server" />
            </label>
            <div class="settings-row">
              <button type="button" id="set-save-core" class="settings-btn">Save &amp; Apply</button>
            </div>
            <div class="settings-hint">Your likes, play counts, and crates stay in sync in both modes.</div>
          </div>
        </details>
      </div>
    `;

    body.querySelector("#set-run-enrich")?.addEventListener("click", async () => {
      try {
        const res = await api.coreEnrichDelta();
        if (res.enrich) {
          store.coreEnrich = res.enrich;
          store.emit("core-health");
        }
        if (res.triggered) {
          toast("Started background audio analysis");
        } else if (res.enrich?.deferred_gpu_busy) {
          toast("Audio analysis paused: GPU busy (>2 GB VRAM in use)", "error");
        } else {
          toast("No tracks currently awaiting analysis");
        }
      } catch (e) {
        toast(`Could not start audio analysis: ${e}`, "error");
      }
    });

    body.querySelector("#set-refresh-core-health")?.addEventListener("click", () => {
      void refreshCoreHealth();
    });

    body.querySelectorAll<HTMLButtonElement>("[data-mode]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const mode = btn.dataset.mode === "external_core" ? "external_core" : "standalone";
        const current = store.appConfig?.config.mode ?? "standalone";
        // The toggle only previews; switching takes the explicit button in the card below.
        this.pendingMode = mode === current ? null : mode;
        this.renderBody();
      });
    });

    body.querySelector("#set-mode-cancel")?.addEventListener("click", () => {
      this.pendingMode = null;
      this.renderBody();
    });

    body.querySelector<HTMLButtonElement>("#set-mode-confirm")?.addEventListener("click", async (ev) => {
      const mode = this.pendingMode;
      if (!mode) return;
      (ev.currentTarget as HTMLButtonElement).disabled = true;
      // A deliberate switch to Standalone must not trigger the "switch back" notice (no local
      // catalog exists until the first scan).
      if (mode === "standalone") acknowledgeStandalone();
      const ok = await this.saveConfigPatch({ mode });
      this.pendingMode = null;
      this.renderBody();
      if (ok) {
        toast(mode === "external_core" ? "Switched to AI Engine (music-core) mode" : "Switched to Standalone mode");
        try {
          await loadLibrary();
        } catch {
          /* catalog may not be scanned yet */
        }
      }
    });

    body.querySelector("#set-pick-ext")?.addEventListener("click", async () => {
      const picked = await api.pickMusicFolder().catch(() => null);
      if (picked) {
        const inp = body.querySelector<HTMLInputElement>("#set-ext-root");
        if (inp) inp.value = picked;
      }
    });

    body.querySelector("#set-auto-ext")?.addEventListener("click", () => {
      const inp = body.querySelector<HTMLInputElement>("#set-ext-root");
      if (inp) inp.value = "";
      toast("Cleared custom index folder — click Save & Apply to use auto-detection");
    });

    body.querySelector("#set-pick-core-dir")?.addEventListener("click", async () => {
      const picked = await api.pickMusicFolder().catch(() => null);
      if (picked) {
        const inp = body.querySelector<HTMLInputElement>("#set-core-dir");
        if (inp) inp.value = picked;
      }
    });

    body.querySelector("#set-auto-core-dir")?.addEventListener("click", () => {
      const inp = body.querySelector<HTMLInputElement>("#set-core-dir");
      if (inp) inp.value = "";
      toast("Cleared custom music-core folder — click Save & Apply to use auto-detection");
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
  }

  private renderMobile(body: HTMLElement) {
    const cfg = store.appConfig?.config;
    const tsIpResolved = cfg?.core_tailscale_ip ?? this.tailscaleStatus?.ipv4 ?? null;
    const mobileUrl = this.tailscaleStatus?.mobile_url ?? (tsIpResolved ? `http://${tsIpResolved}:7700/mobile` : null);
    const prefs = uiPrefs.load();
    const step1Done = Boolean(tsIpResolved);
    const step2Done = Boolean(cfg?.core_tailscale_enabled && cfg?.core_bearer_token && tsIpResolved);
    const step3Done = Boolean(prefs.mobileStep3Done);
    const step4Done = Boolean(prefs.mobileStep4Done);
    const allStepsDone = step1Done && step2Done && step3Done && step4Done;
    const tsTone: "ok" | "warn" | "muted" = tsIpResolved
      ? "ok"
      : this.tailscaleStatus?.installed
        ? "warn"
        : "muted";

    body.innerHTML = `
      <div class="settings-section">
        <h3>Tailscale &amp; Mobile Streaming</h3>
        <label class="settings-toggle-card">
          <div>
            <div class="settings-card-title">Enable Mobile Streaming (Tailscale)</div>
            <div class="settings-hint">Stream your library to iPhone or Android over your private Tailscale network.</div>
          </div>
          <input type="checkbox" id="set-ts-enabled"${cfg?.core_tailscale_enabled ? " checked" : ""} />
        </label>

        <div class="settings-info-card">
          <div class="settings-kv-row">
            <span class="muted">Tailscale IPv4</span>
            <span class="settings-kv-val">${statusDot(tsTone)}${
              this.tailscaleStatus
                ? this.tailscaleStatus.ipv4
                  ? esc(this.tailscaleStatus.ipv4)
                  : this.tailscaleStatus.installed
                    ? "Installed (not connected)"
                    : "Not detected"
                : "Detecting…"
            }</span>
          </div>
          <div class="settings-divider"></div>
          <label class="settings-field">
            <span class="settings-label">Tailscale Bind IP</span>
            <input type="text" id="set-ts-ip" class="settings-input" value="${esc(cfg?.core_tailscale_ip ?? this.tailscaleStatus?.ipv4 ?? "")}" placeholder="e.g. 100.x.y.z" />
          </label>
          <label class="settings-field">
            <span class="settings-label">Access Token</span>
            <div class="settings-row-inline">
              <input type="${this.showCoreToken ? "text" : "password"}" id="set-core-token" class="settings-input" value="${esc(cfg?.core_bearer_token ?? "")}" placeholder="64-char secret token" autocomplete="off" />
              <button type="button" id="set-toggle-token" class="settings-btn">${this.showCoreToken ? "Hide" : "Reveal"}</button>
              <button type="button" id="set-gen-token" class="settings-btn">Generate</button>
              <button type="button" id="set-copy-token" class="settings-btn">Copy</button>
            </div>
            <span class="settings-hint">Required to sign in from your phone.</span>
          </label>
          <div class="settings-row">
            <button type="button" id="set-save-ts" class="settings-btn settings-btn-primary">Save &amp; Restart Engine</button>
            <button type="button" id="set-copy-mobile-url" class="settings-btn"${tsIpResolved ? "" : " disabled"}>Copy Mobile URL</button>
            <button type="button" id="set-copy-phone-setup" class="settings-btn"${tsIpResolved ? "" : " disabled"}>Copy Phone Setup</button>
          </div>
          <div class="settings-hint">Mobile URL: ${esc(mobileUrl ?? "Connect Tailscale to generate your mobile link")}</div>
        </div>
      </div>

      <div class="settings-section">
        <details class="settings-disclosure"${allStepsDone ? "" : " open"}>
          <summary>iPhone &amp; Android Quick-Start${allStepsDone ? ` <span class="muted">(completed)</span>` : ""}</summary>
          <div class="settings-disclosure-body">
            <ol class="settings-steps-list">
              <li class="${step1Done ? "is-done" : ""}">
                <span class="settings-step-badge">${step1Done ? "✓" : "1"}</span>
                <span><strong>Install Tailscale</strong> on this PC and your phone, and sign into the same Tailscale account${tsIpResolved ? ` (detected <code>${esc(tsIpResolved)}</code>)` : ""}.</span>
              </li>
              <li class="${step2Done ? "is-done" : ""}">
                <span class="settings-step-badge">${step2Done ? "✓" : "2"}</span>
                <span><strong>Enable &amp; Save here:</strong> turn on <em>Enable Mobile Streaming (Tailscale)</em> above (auto-generates an Access Token) and click <em>Save &amp; Restart Engine</em>.</span>
              </li>
              <li class="settings-step-checkable${step3Done ? " is-done" : ""}" data-mobile-step="3" role="button" tabindex="0" aria-pressed="${step3Done}">
                <span class="settings-step-badge">${step3Done ? "✓" : "3"}</span>
                <span><strong>Open on your phone:</strong> visit <code>${esc(mobileUrl ?? "http://<tailscale-ip>:7700/mobile")}</code> in Safari (iPhone) or Chrome (Android) and paste your Access Token once to sign in.</span>
              </li>
              <li class="settings-step-checkable${step4Done ? " is-done" : ""}" data-mobile-step="4" role="button" tabindex="0" aria-pressed="${step4Done}">
                <span class="settings-step-badge">${step4Done ? "✓" : "4"}</span>
                <span><strong>Add to Home Screen:</strong> in Safari tap <em>Share → Add to Home Screen</em> for full-screen playback, lock-screen controls, and adaptive AAC / Opus / FLAC streaming.</span>
              </li>
            </ol>
            <div class="settings-hint">Steps 1–2 detect automatically. Click steps 3–4 to check them off once done on your phone.</div>
          </div>
        </details>
      </div>
    `;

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
        toast("Generated access token (click Save & Restart Engine to apply)");
      } catch (e) {
        toast(`Could not generate token: ${e}`, "error");
      }
    });

    body.querySelector("#set-copy-token")?.addEventListener("click", async () => {
      const tok = body.querySelector<HTMLInputElement>("#set-core-token")?.value.trim() ?? "";
      if (!tok) {
        toast("No access token to copy", "error");
        return;
      }
      await navigator.clipboard.writeText(tok).catch(() => {});
      toast("Access token copied");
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
        toast(enabled ? "Mobile streaming saved — restarting music-core" : "Mobile settings saved — restarting music-core");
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
        tok ? `Token: ${tok}` : "Token: (generate & save in Settings -> Mobile Stream first)",
        "iPhone: Open URL in Safari -> paste Token -> Share -> Add to Home Screen",
      ].join("\n");
      await navigator.clipboard.writeText(text).catch(() => {});
      toast("Copied mobile URL & setup instructions");
    });

    body.querySelectorAll<HTMLElement>("[data-mobile-step]").forEach((el) => {
      const toggle = () => {
        const cur = uiPrefs.load();
        if (el.dataset.mobileStep === "3") {
          uiPrefs.save({ mobileStep3Done: !cur.mobileStep3Done });
        } else if (el.dataset.mobileStep === "4") {
          uiPrefs.save({ mobileStep4Done: !cur.mobileStep4Done });
        }
        this.renderBody();
      };
      el.addEventListener("click", toggle);
      el.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter" || ev.key === " ") {
          ev.preventDefault();
          toggle();
        }
      });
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
    const updTone: "ok" | "warn" | "muted" = upd?.update_available ? "warn" : upd?.latest_version ? "ok" : "muted";
    const gapCount = (d.taste_gaps ?? []).length;

    body.innerHTML = `
      <div class="settings-section">
        <h3>App Updates</h3>
        <div class="settings-info-card">
          <div class="settings-kv-row"><span class="muted">Installed version</span><span class="settings-kv-val">v${esc(store.appConfig?.app_version ?? "0.5.3")} (${esc(store.appConfig?.platform ?? "desktop")})</span></div>
          <div class="settings-kv-row"><span class="muted">Update status</span><span class="settings-kv-val">${statusDot(updTone)}${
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
              ? `<div class="settings-hint settings-release-notes">${esc(upd.release_notes.slice(0, 280))}</div>`
              : ""
          }
          <div class="settings-row">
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
            <label class="settings-inline-check">
              <input type="checkbox" id="set-auto-updates" ${cfg?.check_updates !== false ? "checked" : ""} />
              <span>Check on startup</span>
            </label>
          </div>
        </div>
      </div>

      <div class="settings-section">
        <h3>System Details</h3>
        <details class="settings-disclosure">
          <summary>Audio Engine</summary>
          <div class="settings-disclosure-body">${kv({
            Mode: e.mode || "—",
            Device: e.device || "—",
            Format: e.container || "—",
            Source: e.sample_rate ? `${codecLabel(e.codec)} ${e.bit_depth}-bit / ${fmtRate(e.sample_rate)}` : "—",
            "Exclusive Lock": e.dac_locked ? "Yes" : "No",
            Note: e.note || "—",
          })}</div>
        </details>
        <details class="settings-disclosure">
          <summary>AI Engine Connection</summary>
          <div class="settings-disclosure-body">${kv({
            Reachable: d.core.reachable ? "Yes" : "No",
            "Live Events": d.core.ws_connected ? "Connected" : "Disconnected",
            "Last Sync": d.core.last_sync_at ?? "—",
            "Last Error": d.core.last_error ?? "—",
          })}</div>
        </details>
        <details class="settings-disclosure">
          <summary>Library &amp; Telemetry</summary>
          <div class="settings-disclosure-body">
            ${kv(d.catalog)}
            <div class="settings-divider"></div>
            ${kv(d.telemetry)}
          </div>
        </details>
        <details class="settings-disclosure">
          <summary>Favorites Lossless Gaps <span class="muted">(${gapCount})</span></summary>
          <div class="settings-disclosure-body">${tasteGaps}</div>
        </details>
        <details class="settings-disclosure"${d.anomalies.length > 0 ? " open" : ""}>
          <summary>Quarantine Anomalies <span class="muted">(${d.anomalies.length})</span></summary>
          <div class="settings-disclosure-body">${anomalies}</div>
        </details>
        <details class="settings-disclosure"${d.log.length > 0 ? " open" : ""}>
          <summary>Runtime Log <span class="muted">(${d.log.length})</span></summary>
          <div class="settings-disclosure-body">${log}</div>
        </details>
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
