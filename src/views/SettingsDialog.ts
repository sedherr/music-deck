// Tabbed Settings dialog (Ctrl+,) with Diagnostics folded in, plus the `?` Hotkey Sheet.

import { api, IS_TAURI, type AudioDeviceInfo, type Diagnostics, type StemCacheStats } from "../api";
import { escapeStack, uiPrefs, type RowDensity } from "../dom";
import {
  codecLabel,
  fmtRate,
  reconnectDaemon,
  setFollowPlaying,
  setRowHeight,
  setSurpriseScope,
  store,
  toast,
} from "../store";

export type SettingsTab = "audio" | "playback" | "library" | "core" | "diag";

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
  private onIssueCount: (count: number) => void;

  constructor(onIssueCount: (count: number) => void) {
    this.onIssueCount = onIssueCount;

    this.dialog = document.createElement("dialog");
    this.dialog.id = "settings-dialog";
    this.dialog.className = "settings-dialog";
    this.dialog.setAttribute("aria-labelledby", "settings-title");
    this.dialog.innerHTML = `
      <div class="settings-head">
        <div class="settings-title-wrap">
          <h2 id="settings-title">Settings</h2>
          <kbd class="settings-kbd">Ctrl ,</kbd>
        </div>
        <button type="button" class="ibtn" id="settings-close" aria-label="Close settings">✕</button>
      </div>
      <div class="settings-shell">
        <nav class="settings-nav" role="tablist" aria-label="Settings sections">
          <button type="button" role="tab" class="stab" data-stab="audio" aria-selected="true">Audio &amp; Output</button>
          <button type="button" role="tab" class="stab" data-stab="playback" aria-selected="false">Playback &amp; Surprise Me</button>
          <button type="button" role="tab" class="stab" data-stab="library" aria-selected="false">Library &amp; Density</button>
          <button type="button" role="tab" class="stab" data-stab="core" aria-selected="false">Engine &amp; Stem Cache</button>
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
    this.hotkeyDialog.innerHTML = `
      <div class="settings-head">
        <h2 id="hotkey-title">Keyboard Shortcuts</h2>
        <button type="button" class="ibtn" id="hotkey-close" aria-label="Close shortcuts">✕</button>
      </div>
      <div class="hotkey-body">
        <div class="hotkey-group">
          <h3>Playback</h3>
          <div class="hotkey-row"><span>Play / Pause</span><kbd>Space</kbd> / <kbd>F10</kbd></div>
          <div class="hotkey-row"><span>Previous / Next track</span><kbd>F9</kbd> / <kbd>F11</kbd> or <kbd>Ctrl ← / →</kbd></div>
          <div class="hotkey-row"><span>Surprise Me</span><kbd>O</kbd></div>
        </div>
        <div class="hotkey-group">
          <h3>Navigation &amp; Workbench</h3>
          <div class="hotkey-row"><span>Unified search</span><kbd>Ctrl K</kbd> or <kbd>/</kbd></div>
          <div class="hotkey-row"><span>Switch tabs (Library / Galaxy / DJ / Jar)</span><kbd>Ctrl 1–4</kbd></div>
          <div class="hotkey-row"><span>Locate playing track</span><kbd>Ctrl L</kbd></div>
          <div class="hotkey-row"><span>Toggle Queue / Inspector drawer</span><kbd>Ctrl ]</kbd></div>
          <div class="hotkey-row"><span>Open Settings</span><kbd>Ctrl ,</kbd></div>
          <div class="hotkey-row"><span>Undo recent queue / dislike edit</span><kbd>Ctrl Z</kbd></div>
          <div class="hotkey-row"><span>Keyboard shortcuts</span><kbd>?</kbd></div>
          <div class="hotkey-row"><span>Close top overlay</span><kbd>Esc</kbd></div>
        </div>
      </div>
    `;
    document.body.append(this.hotkeyDialog);

    this.bindEvents();
  }

  private bindEvents() {
    this.dialog.querySelector("#settings-close")?.addEventListener("click", () => this.close());
    this.dialog.addEventListener("click", (e) => {
      if (e.target === this.dialog) this.close();
    });
    this.dialog.addEventListener("close", () => escapeStack.remove("settings-dialog"));
    this.dialog.querySelectorAll<HTMLButtonElement>(".stab").forEach((btn) => {
      btn.addEventListener("click", () => {
        const tab = btn.dataset.stab as SettingsTab;
        if (tab) this.selectTab(tab);
      });
    });

    this.hotkeyDialog.querySelector("#hotkey-close")?.addEventListener("click", () => this.closeHotkeys());
    this.hotkeyDialog.addEventListener("click", (e) => {
      if (e.target === this.hotkeyDialog) this.closeHotkeys();
    });
    this.hotkeyDialog.addEventListener("close", () => escapeStack.remove("hotkey-dialog"));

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
    if (this.dialog.open) this.dialog.close();
    escapeStack.remove("settings-dialog");
  }

  openHotkeys(trigger?: HTMLElement | null) {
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
    } else if (tab === "core") {
      try {
        this.stemStats = await api.getStemCacheStats();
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
    else if (this.activeTab === "core") this.renderCore(body);
    else this.renderDiag(body);
  }

  private renderAudio(body: HTMLElement) {
    const s = store.status;
    const pref = uiPrefs.load().preferredDevice ?? s?.preferred_device ?? "";
    const devOpts = [
      `<option value=""${!pref ? " selected" : ""}>System Default (Follow Windows)</option>`,
      ...this.devices.map((d) => {
        const tag = [d.is_default ? "Default" : "", d.is_virtual ? "Virtual" : ""].filter(Boolean).join(", ");
        const label = tag ? `${d.name} (${tag})` : d.name;
        return `<option value="${esc(d.name)}"${pref === d.name ? " selected" : ""}>${esc(label)}</option>`;
      }),
    ].join("");

    body.innerHTML = `
      <div class="settings-section">
        <h3>Windows WASAPI Output</h3>
        <label class="settings-field">
          <span class="settings-label">Output Device</span>
          <div class="settings-row-inline">
            <select id="set-device" class="settings-select">${devOpts}</select>
            <button type="button" id="set-device-refresh" class="settings-btn">Refresh</button>
          </div>
          <span class="settings-hint">Active endpoint: <strong>${esc(s?.device ?? "Default")}</strong> · ${esc(s?.mode ?? "Shared")}</span>
        </label>
        <label class="settings-toggle-card">
          <div>
            <div class="settings-card-title">Exclusive Mode (Bit-Perfect DAC Lock)</div>
            <div class="settings-hint">Bypasses the Windows mixer and matches the hardware DAC to each track's native sample rate.</div>
          </div>
          <input type="checkbox" id="set-dac-lock" ${s?.dac_locked ? "checked" : ""} />
        </label>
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
          <div class="settings-hint">Thumbs Up (Like) and Thumbs Down (Dislike) sync under the hood as 5.0★ / 0.5★ for RateYourMusic preference seeding.</div>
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
    const densities: { px: RowDensity; label: string }[] = [
      { px: 26, label: "Compact (26px)" },
      { px: 30, label: "Normal (30px)" },
      { px: 34, label: "Relaxed (34px)" },
    ];
    body.innerHTML = `
      <div class="settings-section">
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
  }

  private renderCore(body: HTMLElement) {
    const d = store.daemon;
    const statusText =
      d.status === "online"
        ? `Online${d.wsConnected ? " (Live WebSocket)" : " (HTTP)"}${d.lastSyncAt ? ` · synced ${d.lastSyncAt.slice(11, 19)}` : ""}`
        : d.status === "connecting"
          ? "Connecting…"
          : `Offline${d.lastError ? ` · ${d.lastError}` : ""}`;
    const st = this.stemStats;
    const pct = st && st.cap_bytes > 0 ? Math.min(100, Math.round((st.bytes / st.cap_bytes) * 100)) : 0;

    body.innerHTML = `
      <div class="settings-section">
        <h3>Library Engine (music-core)</h3>
        <div class="settings-info-card">
          <div class="settings-kv-row"><span class="muted">Status</span><span>${esc(statusText)}</span></div>
          <div class="settings-kv-row"><span class="muted">Tracks indexed</span><span>${store.tracks.length.toLocaleString()}</span></div>
          <div class="settings-row-inline" style="margin-top:8px">
            <button type="button" id="set-sync-now" class="settings-btn">Sync Library Now</button>
          </div>
        </div>
        <h3>Stem Cache</h3>
        <div class="settings-info-card">
          <div class="settings-kv-row">
            <span class="muted">Cache usage</span>
            <span>${st ? `${fmtBytes(st.bytes)} / ${fmtBytes(st.cap_bytes)} (${st.file_count} files)` : "Reading…"}</span>
          </div>
          <div class="settings-bar"><div class="settings-bar-fill" style="width:${pct}%"></div></div>
          <div class="settings-hint">${esc(st?.path ?? "D:\\Music_Stems")} · automatically pruned when approaching 40 GB</div>
        </div>
      </div>
    `;

    body.querySelector("#set-sync-now")?.addEventListener("click", async () => {
      toast("Syncing library…");
      const ok = await reconnectDaemon();
      if (ok) toast("Library sync complete");
    });
  }

  private renderDiag(body: HTMLElement) {
    const d = this.lastDiag;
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
    body.innerHTML = `
      <div class="diag-body">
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
  }
}
