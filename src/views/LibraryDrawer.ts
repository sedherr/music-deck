// Library-only Right Utility Drawer: Flat Virtualized Queue + Track Inspector (with Surprise Me provenance).

import {
  api,
  type HybridTrackHit,
  type SmartCrateFilter,
  type TasteHeadStatus,
  type Track,
} from "../api";
import { drawCover } from "../covers";
import { createLatestRunner, escapeStack, h, uiPrefs } from "../dom";
import {
  clearUpcomingQueue,
  dislikeAndSkip,
  enqueueAfterCurrent,
  jumpToQueueIndex,
  moveQueueItem,
  playFrom,
  removeQueueItem,
  setSurpriseScope,
  store,
  surpriseMe,
} from "../store";
import { toast } from "../toast";
import { codecLabel, fmtRate, fmtTime } from "../format";
import { esc } from "../html";

export type DrawerTab = "queue" | "inspector";
export type FilterPillKind = "creator" | "label" | "scene";

const QUEUE_ROW_H = 34;
const OVERSCAN = 6;

function matchPct(score: number | null | undefined): string {
  if (score == null || !isFinite(score)) return "—";
  // Map either [-1, 1] or [0, 1] cleanly into a 1–99% match figure.
  const norm = score < 0 ? (score + 1) / 2 : score;
  return `${Math.round(Math.max(0.05, Math.min(0.99, norm)) * 100)}%`;
}

export class LibraryDrawer {
  readonly el: HTMLElement;
  private tab: DrawerTab = uiPrefs.load().drawerTab === "queue" ? "queue" : "inspector";
  private open = uiPrefs.load().drawerOpen;
  private inspectedId: string | null = null;
  private onFilterPill: (kind: FilterPillKind, value: string) => void;
  private onOpenChange: (open: boolean) => void;

  // Queue virtualizer
  private qViewport!: HTMLElement;
  private qSpacer!: HTMLElement;
  private qLayer!: HTMLElement;
  private qPool: { el: HTMLElement; index: number }[] = [];
  private qRaf = 0;
  private qViewH = 0;
  private qCountEl!: HTMLElement;
  private qClearBtn!: HTMLButtonElement;
  private qResizeObserver!: ResizeObserver;
  private qDropLine!: HTMLElement;
  private unsubs: (() => void)[] = [];
  private abortCtrl = new AbortController();

  // Inspector
  private inspBody!: HTMLElement;
  private neighborRunner = createLatestRunner();
  private neighborCache = new Map<string, HybridTrackHit[]>();
  private neighborsUnheardOnly = false;
  private dismissedNeighborIds = new Set<string>();
  private tasteHeadStatus: TasteHeadStatus | null = null;
  private lastInspectedRenderKey = "";
  private simMenu: HTMLElement;

  constructor(opts: {
    onFilterPill: (kind: FilterPillKind, value: string) => void;
    onOpenChange: (open: boolean) => void;
  }) {
    this.onFilterPill = opts.onFilterPill;
    this.onOpenChange = opts.onOpenChange;

    this.el = document.createElement("aside");
    this.simMenu = h("div", "ctxmenu", { role: "menu" });
    this.simMenu.hidden = true;
    document.body.append(this.simMenu);
    window.addEventListener(
      "pointerdown",
      (e) => {
        if (!this.simMenu.hidden && !this.simMenu.contains(e.target as Node)) {
          this.closeSimMenu();
        }
      },
      { capture: true, signal: this.abortCtrl.signal },
    );
    window.addEventListener("blur", () => this.closeSimMenu(), { signal: this.abortCtrl.signal });
    window.addEventListener("resize", () => this.closeSimMenu(), { signal: this.abortCtrl.signal });
    this.simMenu.addEventListener(
      "keydown",
      (e) => {
        if (this.simMenu.hidden) return;
        const items = [...this.simMenu.querySelectorAll<HTMLButtonElement>("button:not([disabled])")];
        if (!items.length) return;
        const cur = items.indexOf(document.activeElement as HTMLButtonElement);
        if (e.key === "ArrowDown") {
          e.preventDefault();
          items[(cur + 1 + items.length) % items.length].focus({ preventScroll: true });
        } else if (e.key === "ArrowUp") {
          e.preventDefault();
          items[(cur - 1 + items.length) % items.length].focus({ preventScroll: true });
        } else if (e.key === "Home") {
          e.preventDefault();
          items[0].focus({ preventScroll: true });
        } else if (e.key === "End") {
          e.preventDefault();
          items[items.length - 1].focus({ preventScroll: true });
        }
      },
      { signal: this.abortCtrl.signal },
    );
    this.el.className = "lib-drawer";
    this.el.setAttribute("aria-label", "Queue and Track Inspector");
    this.el.innerHTML = `
      <div class="drawer-head">
        <div class="drawer-tabs" role="tablist" aria-label="Drawer panels">
          <button type="button" role="tab" class="dtab" data-dtab="inspector" aria-selected="true">Inspector</button>
          <button type="button" role="tab" class="dtab" data-dtab="queue" aria-selected="false">Queue <span class="dtab-count" id="dq-count"></span></button>
        </div>
        <button type="button" class="ibtn drawer-close" id="drawer-close" aria-label="Close drawer" title="Close drawer (Ctrl+])">✕</button>
      </div>
      <div class="drawer-panel" id="drawer-panel-queue">
        <div class="dq-bar">
          <span class="dq-summary" id="dq-summary">No active queue</span>
          <div class="dq-bar-actions">
            <button type="button" class="dq-link" id="dq-locate" title="Scroll to playing track in queue">Locate</button>
            <button type="button" class="dq-link" id="dq-clear" title="Clear all tracks after the current track">Clear upcoming</button>
          </div>
        </div>
        <div class="dq-viewport vlist" id="dq-viewport" tabindex="0" role="listbox" aria-label="Play queue"></div>
      </div>
      <div class="drawer-panel" id="drawer-panel-inspector" hidden>
        <div class="insp-body" id="insp-body"></div>
      </div>
    `;

    this.qCountEl = this.el.querySelector("#dq-count")!;
    this.qClearBtn = this.el.querySelector("#dq-clear")!;
    this.qViewport = this.el.querySelector("#dq-viewport")!;
    this.inspBody = this.el.querySelector("#insp-body")!;
    this.inspBody.addEventListener("scroll", () => this.closeSimMenu(), {
      passive: true,
      signal: this.abortCtrl.signal,
    });

    this.qSpacer = document.createElement("div");
    this.qSpacer.className = "vlist-spacer";
    this.qLayer = document.createElement("div");
    this.qLayer.className = "vlist-layer";
    this.qDropLine = document.createElement("div");
    this.qDropLine.className = "drag-insert-line";
    this.qDropLine.hidden = true;
    this.qViewport.append(this.qSpacer, this.qLayer, this.qDropLine);

    this.bindEvents();
    this.unsubs.push(
      store.sub("daemon", () => {
        if (store.daemon.status === "online") {
          this.neighborCache.clear();
          if (this.open && this.tab === "inspector") this.refreshInspector(true);
        }
      }),
      store.sub("tracks-meta", () => {
        this.neighborCache.clear();
        if (this.open && this.tab === "inspector") this.refreshInspector(true);
      }),
    );
    this.syncVisibility();
    this.syncTabs();
    this.refreshQueue();
  }

  destroy() {
    this.closeSimMenu();
    this.simMenu.remove();
    this.abortCtrl.abort();
    this.qResizeObserver?.disconnect();
    if (this.qRaf) {
      cancelAnimationFrame(this.qRaf);
      this.qRaf = 0;
    }
    this.neighborRunner.cancelAll();
    for (const u of this.unsubs) u();
    this.unsubs = [];
  }

  /** Returns the live queue drop rect when the Queue tab is visible. */
  getQueueDropRect(): DOMRect | null {
    if (!this.open || this.tab !== "queue") return null;
    const r = this.qViewport.getBoundingClientRect();
    return r.width > 0 && r.height > 0 ? r : null;
  }

  /** Computes the insertion index in `store.queue` for a viewport `clientY` during drag-and-drop. */
  queueInsertIndexAt(clientY: number, cachedRect: DOMRect): number {
    const relY = clientY - cachedRect.top + this.qViewport.scrollTop;
    return Math.max(0, Math.min(store.queue.length, Math.round(relY / QUEUE_ROW_H)));
  }

  setQueueDropIndicator(insertIndex: number | null) {
    this.qViewport.classList.toggle("is-drop-target", insertIndex !== null);
    if (insertIndex === null) {
      this.qDropLine.hidden = true;
      return;
    }
    this.qDropLine.hidden = false;
    this.qDropLine.style.transform = `translateY(${insertIndex * QUEUE_ROW_H}px)`;
  }

  private bindEvents() {
    this.el.querySelectorAll<HTMLButtonElement>(".dtab").forEach((btn) => {
      btn.addEventListener("click", () => {
        const t = btn.dataset.dtab as DrawerTab;
        if (t) this.setTab(t);
      });
    });
    this.el.querySelector("#drawer-close")?.addEventListener("click", () => this.setOpen(false));
    this.el.querySelector("#dq-locate")?.addEventListener("click", () => this.scrollQueueToPlaying());
    this.qClearBtn.addEventListener("click", () => clearUpcomingQueue());

    const sig = this.abortCtrl.signal;
    this.qViewport.addEventListener("scroll", () => this.scheduleQueuePaint(), { passive: true, signal: sig });
    this.qResizeObserver = new ResizeObserver(() => {
      this.qViewH = this.qViewport.clientHeight;
      this.scheduleQueuePaint();
    });
    this.qResizeObserver.observe(this.qViewport);

    this.qViewport.addEventListener("click", (e) => {
      const target = e.target as HTMLElement;
      const row = target.closest<HTMLElement>(".dq-row");
      if (!row) return;
      const idx = Number(row.dataset.index);
      if (!Number.isInteger(idx)) return;
      const actionBtn = target.closest<HTMLButtonElement>("[data-qact]");
      if (actionBtn) {
        e.stopPropagation();
        const act = actionBtn.dataset.qact;
        if (act === "up") moveQueueItem(idx, idx - 1);
        else if (act === "down") moveQueueItem(idx, idx + 1);
        else if (act === "remove") removeQueueItem(idx);
        return;
      }
    });

    this.qViewport.addEventListener("dblclick", (e) => {
      const row = (e.target as HTMLElement).closest<HTMLElement>(".dq-row");
      if (!row) return;
      const idx = Number(row.dataset.index);
      if (Number.isInteger(idx)) void jumpToQueueIndex(idx);
    });

    this.unsubs.push(
      store.sub("queue", () => this.refreshQueue()),
      store.sub("tracks", () => {
        this.refreshQueue();
        this.refreshInspector(true);
      }),
      store.sub("tracks-meta", () => this.refreshInspector(true)),
      store.sub("prefs", () => this.refreshInspector(true)),
      store.sub("nowplaying", () => {
        this.refreshQueue();
        this.refreshInspector(true);
      }),
      store.sub("omakase-jump", () => {
        if (this.open) this.setTab("inspector");
        this.refreshInspector(true);
      }),
    );
  }

  isOpen(): boolean {
    return this.open;
  }

  setOpen(open: boolean) {
    if (this.open === open) return;
    if (!open) this.closeSimMenu();
    this.open = open;
    uiPrefs.save({ drawerOpen: open });
    this.syncVisibility();
    this.onOpenChange(open);
    if (open) {
      this.refreshQueue();
      this.refreshInspector(true);
    }
  }

  toggle() {
    this.setOpen(!this.open);
  }

  setTab(tab: DrawerTab) {
    this.closeSimMenu();
    this.tab = tab;
    uiPrefs.save({ drawerTab: tab });
    this.syncTabs();
    if (tab === "queue") this.refreshQueue();
    else this.refreshInspector(true);
  }

  setInspectedTrack(trackId: string | null) {
    if (this.inspectedId === trackId) return;
    this.inspectedId = trackId;
    if (this.open && this.tab === "inspector") {
      this.refreshInspector(false);
    }
  }

  private syncVisibility() {
    this.el.hidden = !this.open;
  }

  private syncTabs() {
    this.el.querySelectorAll<HTMLButtonElement>(".dtab").forEach((btn) => {
      const on = btn.dataset.dtab === this.tab;
      btn.setAttribute("aria-selected", String(on));
    });
    const qPanel = this.el.querySelector<HTMLElement>("#drawer-panel-queue");
    const iPanel = this.el.querySelector<HTMLElement>("#drawer-panel-inspector");
    if (qPanel) qPanel.hidden = this.tab !== "queue";
    if (iPanel) iPanel.hidden = this.tab !== "inspector";
  }

  // ------------------------------------------------------------------ Queue

  private refreshQueue() {
    const len = store.queue.length;
    this.qCountEl.textContent = len ? `(${len.toLocaleString()})` : "";
    const summary = this.el.querySelector<HTMLElement>("#dq-summary");
    if (summary) {
      if (!len) summary.textContent = "Queue is empty";
      else if (store.queueIndex >= 0) {
        const rem = Math.max(0, len - store.queueIndex - 1);
        summary.textContent = `#${(store.queueIndex + 1).toLocaleString()} of ${len.toLocaleString()} · ${rem.toLocaleString()} up next`;
      } else {
        summary.textContent = `${len.toLocaleString()} tracks queued`;
      }
    }
    this.qClearBtn.disabled = store.queueIndex < 0 || store.queueIndex + 1 >= len;
    this.qSpacer.style.height = `${len * QUEUE_ROW_H}px`;
    for (const p of this.qPool) p.index = -1;
    this.scheduleQueuePaint();
  }

  private scrollQueueToPlaying() {
    if (store.queueIndex < 0) return;
    const top = store.queueIndex * QUEUE_ROW_H;
    const vh = this.qViewport.clientHeight;
    this.qViewport.scrollTop = Math.max(0, top - vh / 2 + QUEUE_ROW_H / 2);
    this.scheduleQueuePaint();
  }

  private scheduleQueuePaint() {
    if (!this.open || this.tab !== "queue") return;
    if (!this.qRaf) {
      this.qRaf = requestAnimationFrame(() => {
        this.qRaf = 0;
        this.paintQueue();
      });
    }
  }

  private createQueueRow(): HTMLElement {
    const row = document.createElement("div");
    row.className = "dq-row";
    row.setAttribute("role", "option");
    row.innerHTML = `
      <span class="dq-idx"></span>
      <span class="dq-meta">
        <span class="dq-title"></span>
        <span class="dq-sub"></span>
      </span>
      <span class="dq-actions">
        <button type="button" class="dq-act" data-qact="up" aria-label="Move up" title="Move up">↑</button>
        <button type="button" class="dq-act" data-qact="down" aria-label="Move down" title="Move down">↓</button>
        <button type="button" class="dq-act dq-rm" data-qact="remove" aria-label="Remove from queue" title="Remove">✕</button>
      </span>
    `;
    return row;
  }

  private paintQueue() {
    const total = store.queue.length;
    const h = this.qViewH || this.qViewport.clientHeight || 300;
    const first = Math.max(0, Math.floor(this.qViewport.scrollTop / QUEUE_ROW_H) - OVERSCAN);
    const need = Math.ceil(h / QUEUE_ROW_H) + OVERSCAN * 2;
    const last = Math.min(total, first + need);

    while (this.qPool.length < need) {
      const el = this.createQueueRow();
      el.style.display = "none";
      this.qLayer.append(el);
      this.qPool.push({ el, index: -1 });
    }

    const used = new Set<number>();
    for (let i = first; i < last; i++) {
      const slot = i % this.qPool.length;
      used.add(slot);
      const entry = this.qPool[slot];
      if (entry.index !== i) {
        entry.index = i;
        this.renderQueueRow(entry.el, store.queue[i], i, total);
        entry.el.style.transform = `translateY(${i * QUEUE_ROW_H}px)`;
        entry.el.style.display = "";
      }
    }
    for (let s = 0; s < this.qPool.length; s++) {
      if (!used.has(s) && this.qPool[s].index !== -1) {
        this.qPool[s].index = -1;
        this.qPool[s].el.style.display = "none";
      }
    }
  }

  private renderQueueRow(el: HTMLElement, id: string, index: number, total: number) {
    const t = store.byId.get(id);
    const isPlaying = index === store.queueIndex;
    el.dataset.index = String(index);
    el.className = `dq-row${isPlaying ? " is-playing" : ""}${index < store.queueIndex ? " is-past" : ""}`;
    el.setAttribute("aria-selected", String(isPlaying));

    const idxEl = el.querySelector<HTMLElement>(".dq-idx")!;
    const titleEl = el.querySelector<HTMLElement>(".dq-title")!;
    const subEl = el.querySelector<HTMLElement>(".dq-sub")!;
    idxEl.textContent = isPlaying ? "▶" : String(index + 1);
    titleEl.textContent = t?.title ?? id;
    subEl.textContent = t ? `${t.artist || "—"} · ${fmtTime(t.duration_ms)}` : "—";

    const upBtn = el.querySelector<HTMLButtonElement>('[data-qact="up"]')!;
    const downBtn = el.querySelector<HTMLButtonElement>('[data-qact="down"]')!;
    const rmBtn = el.querySelector<HTMLButtonElement>('[data-qact="remove"]')!;
    upBtn.disabled = index <= 0;
    downBtn.disabled = index >= total - 1;
    rmBtn.disabled = isPlaying;
  }

  // ------------------------------------------------------------------ Inspector

  private activeTrack(): Track | null {
    if (this.inspectedId) {
      const t = store.byId.get(this.inspectedId);
      if (t) return t;
    }
    return store.nowPlaying;
  }

  private refreshInspector(force: boolean) {
    if (!this.open || this.tab !== "inspector") return;
    const t = this.activeTrack();
    const om = store.omakase;
    const key = `${t?.id ?? "none"}|${store.nowPlayingId ?? "none"}|${om?.sessionId ?? ""}|${store.surpriseScope}|${t?.rating ?? ""}`;
    if (!force && key === this.lastInspectedRenderKey) return;
    this.lastInspectedRenderKey = key;

    if (!t) {
      this.closeSimMenu();
    this.inspBody.innerHTML = `<p class="insp-empty muted">Select or play a track to inspect credits, similar tracks, and disc slices.</p>`;
      return;
    }

    const isNowPlaying = t.id === store.nowPlayingId;
    const showSurprise = Boolean(om && (om.trackId === t.id || om.trackId === store.nowPlayingId));
    const omTrack = om ? store.byId.get(om.trackId) ?? t : t;
    const hasFilter = Boolean(store.filterLabel);
    const scopeLabel =
      store.surpriseScope === "filter" && store.filterLabel
        ? `Filter: ${store.filterLabel}`
        : "Whole Library";
    const scopeTip = hasFilter
      ? `Click to switch Surprise Me between Whole Library and your active Library filter (${store.filterLabel})`
      : "No Library filter active — pick a Playlist, Genre/Scene/Label, Artist, or Album in Library to narrow Surprise Me";

    const surpriseHtml = showSurprise && om
      ? `<section class="insp-surprise">
          <div class="insp-surprise-head">
            <span class="insp-surprise-title">✨ Surprise Me</span>
            <span class="insp-match-pill" title="Taste match score from your likes and listening history">${matchPct(om.priorScore)} Match</span>
          </div>
          <div class="insp-chips">
            <span class="insp-chip">${omTrack.play_count === 0 ? "Unplayed" : `Played ${omTrack.play_count}×`}</span>
            ${omTrack.scene ? `<span class="insp-chip">${esc(omTrack.scene)}</span>` : ""}
            ${omTrack.label ? `<span class="insp-chip">${esc(omTrack.label)}</span>` : ""}
            ${om.scope === "filter" && store.filterLabel ? `<span class="insp-chip">${esc(store.filterLabel)}</span>` : ""}
          </div>
          <div class="insp-surprise-actions">
            <button type="button" class="insp-btn" id="insp-reroll">Reroll</button>
            <button type="button" class="insp-btn" id="insp-scope" title="${esc(scopeTip)}">${esc(scopeLabel)}</button>
            <button type="button" class="insp-btn insp-btn-danger" id="insp-dislike" title="Dislike track (0.5★) and skip immediately">Dislike &amp; Skip</button>
          </div>
        </section>`
      : "";

    const fmtBits = [
      codecLabel(t.codec, t.path),
      t.bit_depth && t.sample_rate ? `${t.bit_depth}/${fmtRate(t.sample_rate).replace(" kHz", "")}` : "",
      t.bpm ? `${Math.round(t.bpm)} BPM` : "",
      t.musical_key ?? "",
    ].filter(Boolean);

    const pills: { kind: FilterPillKind; label: string; value: string }[] = [];
    if (t.creator) pills.push({ kind: "creator", label: `Creator: ${t.creator}`, value: t.creator });
    else if (t.moniker) pills.push({ kind: "creator", label: `Artist: ${t.moniker}`, value: t.moniker });
    if (t.label) pills.push({ kind: "label", label: `Label: ${t.label}`, value: t.label });
    if (t.scene) pills.push({ kind: "scene", label: `Scene: ${t.scene}`, value: t.scene });

    const cueSiblings =
      t.cue_start_sample != null
        ? store.tracks
            .filter((x) => x.path === t.path && x.cue_start_sample != null)
            .sort((a, b) => (a.cue_start_sample ?? 0) - (b.cue_start_sample ?? 0))
        : [];

    const cacheKey = `${t.id}|${this.neighborsUnheardOnly ? "unheard" : "all"}`;
    const cachedNeighbors = this.neighborCache.get(cacheKey);
    const th = this.tasteHeadStatus;
    const tasteBadgeLabel = th
      ? th.paused
        ? "Learning Paused"
        : th.active
          ? `Taste ${Math.round(th.alpha * 100)}%`
          : `Learning ${th.event_count}/${th.min_events_gate}`
      : "Taste";

    this.closeSimMenu();
    this.inspBody.innerHTML = `
      ${surpriseHtml}
      ${
        !isNowPlaying && store.nowPlaying
          ? `<div class="insp-context-bar"><span>Inspecting selection</span><button type="button" class="dq-link" id="insp-jump-np">Show playing</button></div>`
          : ""
      }
      <section class="insp-hero">
        <canvas class="insp-cover" id="insp-cover" width="56" height="56" aria-hidden="true"></canvas>
        <div class="insp-hero-meta">
          <div class="insp-title" title="${esc(t.title)}">${esc(t.title)}</div>
          <div class="insp-sub" title="${esc(`${t.artist} · ${t.album}`)}">${esc(t.artist)}${t.album ? ` · ${esc(t.album)}` : ""}${t.year ? ` (${t.year})` : ""}</div>
          <div class="insp-tech">${esc(fmtBits.join(" · "))}</div>
        </div>
      </section>
      ${
        pills.length
          ? `<section class="insp-section">
              <div class="insp-sec-head">Credits &amp; Links</div>
              <div class="insp-pills">${pills
                .map(
                  (p) =>
                    `<button type="button" class="insp-pill" data-fkind="${p.kind}" data-fval="${esc(p.value)}">${esc(p.label)}</button>`,
                )
                .join("")}</div>
            </section>`
          : ""
      }
      <section class="insp-section">
        <div class="insp-sec-head insp-sec-head-row" title="Similar tracks based on audio and your listening taste">
          <span>Sounds Similar</span>
          <span class="insp-sec-tools">
            <button type="button" class="insp-mini-pill${this.neighborsUnheardOnly ? " is-on" : ""}" id="insp-unheard-toggle" title="Only show unheard (0-play) tracks">Unheard</button>
            <button type="button" class="insp-mini-pill${th?.paused ? " is-paused" : ""}" id="insp-taste-pause" title="${th?.paused ? "Resume taste learning" : "Pause taste learning"}">${esc(tasteBadgeLabel)}</button>
          </span>
        </div>
        <div class="insp-neighbors" id="insp-neighbors">${
          t.id.startsWith("ext:")
            ? `<div class="muted">External file — import into library to compute audio similarity.</div>`
            : cachedNeighbors
              ? this.renderNeighborItems(cachedNeighbors, t.id)
              : `<div class="muted">Finding similar tracks…</div>`
        }</div>
      </section>
      ${
        cueSiblings.length > 1
          ? `<section class="insp-section">
              <div class="insp-sec-head">Tracks on Disc <span class="muted">(${cueSiblings.length})</span></div>
              <div class="insp-cues">${cueSiblings
                .map(
                  (c, idx) =>
                    `<button type="button" class="insp-cue-row${c.id === t.id ? " is-active" : ""}" data-play-id="${esc(c.id)}">
                      <span class="insp-cue-no">${String(c.track_no ?? idx + 1).padStart(2, "0")}</span>
                      <span class="insp-cue-title">${esc(c.title)}</span>
                      <span class="insp-cue-dur">${fmtTime(c.duration_ms)}</span>
                    </button>`,
                )
                .join("")}</div>
            </section>`
          : ""
      }
    `;

    const coverCanvas = this.inspBody.querySelector<HTMLCanvasElement>("#insp-cover");
    if (coverCanvas) drawCover(coverCanvas, t);

    this.inspBody.querySelector("#insp-jump-np")?.addEventListener("click", () => {
      this.inspectedId = null;
      this.refreshInspector(true);
    });
    this.inspBody.querySelector("#insp-reroll")?.addEventListener("click", () => void surpriseMe());
    this.inspBody.querySelector("#insp-scope")?.addEventListener("click", () => {
      if (!store.filterLabel && store.surpriseScope !== "filter") {
        toast("Pick a playlist, genre, artist, or album in Library first to scope Surprise Me");
        return;
      }
      const nextScope = store.surpriseScope === "filter" ? "library" : "filter";
      setSurpriseScope(nextScope);
      toast(
        nextScope === "filter" && store.filterLabel
          ? `Surprise Me scoped to ${store.filterLabel}`
          : "Surprise Me scoped to Whole Library",
      );
    });
    this.inspBody.querySelector("#insp-dislike")?.addEventListener("click", () => void dislikeAndSkip());

    this.inspBody.querySelectorAll<HTMLButtonElement>("[data-fkind]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const kind = btn.dataset.fkind as FilterPillKind;
        const val = btn.dataset.fval ?? "";
        if (kind && val) this.onFilterPill(kind, val);
      });
    });

    this.inspBody.querySelector("#insp-unheard-toggle")?.addEventListener("click", () => {
      this.neighborsUnheardOnly = !this.neighborsUnheardOnly;
      this.refreshInspector(true);
    });
    this.inspBody.querySelector("#insp-taste-pause")?.addEventListener("click", async () => {
      const nextPaused = !(this.tasteHeadStatus?.paused ?? false);
      try {
        this.tasteHeadStatus = await api.setTasteHeadPaused(nextPaused);
        this.neighborCache.clear();
        toast(nextPaused ? "Taste learning paused" : "Taste learning resumed");
        this.refreshInspector(true);
      } catch (e) {
        toast(`Could not update taste learning: ${e}`, "error");
      }
    });

    this.bindInspectorTrackClicks();

    if (!this.tasteHeadStatus) {
      void api
        .getTasteHeadStatus()
        .then((st) => {
          this.tasteHeadStatus = st;
          const btn = this.inspBody.querySelector<HTMLButtonElement>("#insp-taste-pause");
          if (btn) {
            btn.classList.toggle("is-paused", st.paused);
            btn.textContent = st.paused
              ? "Learning Paused"
              : st.active
                ? `Taste ${Math.round(st.alpha * 100)}%`
                : `Learning ${st.event_count}/${st.min_events_gate}`;
          }
        })
        .catch(() => {});
    }

    if (!cachedNeighbors && !t.id.startsWith("ext:")) {
      void this.loadNeighbors(t.id);
    }
  }

  private renderNeighborItems(hits: HybridTrackHit[], seedId: string): string {
    const visible = hits.filter((h) => !this.dismissedNeighborIds.has(h.track_id));
    if (!visible.length) {
      return `<div class="muted">${this.neighborsUnheardOnly ? "No unheard similar tracks found." : "No audio similarity data for this track."}</div>`;
    }
    return visible
      .map((h) => {
        const tr = store.byId.get(h.track_id);
        if (!tr) return "";
        const chipsHtml = h.provenance.length
          ? `<div class="insp-sim-chips">${h.provenance
              .map((c) => `<span class="insp-chip insp-chip-${esc(c.kind)}">${esc(c.label)}</span>`)
              .join("")}</div>`
          : "";
        return `<div class="insp-sim-row" data-play-id="${esc(tr.id)}" data-seed-id="${esc(seedId)}">
          <button type="button" class="insp-sim-main" data-play-id="${esc(tr.id)}" title="Click to play · Right-click for options">
            <span class="insp-sim-title">${esc(tr.title)}</span>
            <span class="insp-sim-artist">${esc(tr.artist)}</span>
            ${chipsHtml}
          </button>
          <span class="insp-sim-score">${matchPct(h.score)}</span>
        </div>`;
      })
      .join("");
  }

  private bindInspectorTrackClicks() {
    this.inspBody.querySelectorAll<HTMLElement>("[data-play-id]").forEach((el) => {
      if (el.tagName !== "BUTTON") return;
      el.addEventListener("click", () => {
        const id = el.dataset.playId;
        if (!id) return;
        const idx = store.visibleIds.indexOf(id);
        if (idx >= 0) void playFrom(store.visibleIds, idx);
        else void playFrom([id], 0);
      });
    });
    this.inspBody.querySelectorAll<HTMLElement>(".insp-sim-row").forEach((row) => {
      row.addEventListener("contextmenu", (e) => {
        e.preventDefault();
        const id = row.dataset.playId;
        const seedId = row.dataset.seedId ?? null;
        if (!id) return;
        const rect = row.getBoundingClientRect();
        const isKeyboard = e.clientX === 0 && e.clientY === 0;
        const px = isKeyboard ? rect.left + Math.min(24, rect.width / 2) : e.clientX;
        const py = isKeyboard ? rect.bottom : e.clientY;
        this.openSimilarContextMenu(id, seedId, px, py, row);
      });
    });
  }

  private syncTasteBadge() {
    const st = this.tasteHeadStatus;
    const btn = this.inspBody.querySelector<HTMLButtonElement>("#insp-taste-pause");
    if (!st || !btn) return;
    btn.classList.toggle("is-paused", st.paused);
    btn.title = st.paused ? "Resume taste learning" : "Pause taste learning";
    btn.textContent = st.paused
      ? "Learning Paused"
      : st.active
        ? `Taste ${Math.round(st.alpha * 100)}%`
        : `Learning ${st.event_count}/${st.min_events_gate}`;
  }

  private openSimilarContextMenu(
    trackId: string,
    seedId: string | null,
    x: number,
    y: number,
    rowEl: HTMLElement,
  ) {
    this.closeSimMenu();
    const tr = store.byId.get(trackId);
    const title = tr?.title ?? "track";
    const mainBtn = rowEl.querySelector<HTMLButtonElement>(".insp-sim-main");
    const restoreFocus = () => {
      if (mainBtn && mainBtn.isConnected) {
        mainBtn.focus({ preventScroll: true });
        return;
      }
      const liveBtn = this.inspBody.querySelector<HTMLButtonElement>(
        `.insp-sim-main[data-play-id="${CSS.escape(trackId)}"]`,
      );
      if (liveBtn) {
        liveBtn.focus({ preventScroll: true });
      } else {
        this.inspBody.querySelector<HTMLButtonElement>(".insp-sim-main")?.focus({ preventScroll: true });
      }
    };
    this.simMenu.textContent = "";

    const addItem = (label: string, run: () => void, danger = false) => {
      const btn = h("button", `ctx-item${danger ? " ctx-item-danger" : ""}`, {
        type: "button",
        role: "menuitem",
      });
      const lbl = h("span", "ctx-label");
      lbl.textContent = label;
      btn.append(lbl);
      btn.addEventListener("click", () => {
        this.closeSimMenu();
        run();
      });
      this.simMenu.append(btn);
    };

    addItem("Play Now", () => {
      const idx = store.visibleIds.indexOf(trackId);
      if (idx >= 0) void playFrom(store.visibleIds, idx);
      else void playFrom([trackId], 0);
    });
    addItem("Queue Next", () => {
      enqueueAfterCurrent([trackId]);
      void api
        .recordTasteFeedback(trackId, "positive_anchor", seedId)
        .then((st) => {
          this.tasteHeadStatus = st;
          this.syncTasteBadge();
        })
        .catch(() => {});
      toast(`Queued "${title}" next`);
    });
    this.simMenu.append(h("div", "ctx-sep", { role: "separator" }));
    addItem("More like this", () => {
      void api
        .recordTasteFeedback(trackId, "positive_anchor", seedId)
        .then((st) => {
          this.tasteHeadStatus = st;
          this.syncTasteBadge();
        })
        .catch(() => {});
      toast(`Reinforced taste with "${title}"`);
    });
    addItem(
      "Not my vibe",
      () => {
        this.dismissedNeighborIds.add(trackId);
        const container = rowEl.parentElement;
        rowEl.remove();
        if (container && !container.querySelector(".insp-sim-row")) {
          container.innerHTML = `<div class="muted">${this.neighborsUnheardOnly ? "No unheard similar tracks found." : "No audio similarity data for this track."}</div>`;
        }
        void api
          .recordTasteFeedback(trackId, "negative_pole", seedId)
          .then((st) => {
            this.tasteHeadStatus = st;
            this.syncTasteBadge();
          })
          .catch(() => {});
        toast(`Marked "${title}" as not your vibe`);
      },
      true,
    );

    this.simMenu.hidden = false;
    const r = this.simMenu.getBoundingClientRect();
    const px = Math.min(x, window.innerWidth - r.width - 8);
    const py = Math.min(y, window.innerHeight - r.height - 8);
    this.simMenu.style.left = `${Math.max(8, px)}px`;
    this.simMenu.style.top = `${Math.max(8, py)}px`;
    this.simMenu.querySelector<HTMLButtonElement>("button")?.focus({ preventScroll: true });
    escapeStack.push("sim-ctxmenu", () => this.closeSimMenu(), restoreFocus);
  }

  private closeSimMenu() {
    escapeStack.remove("sim-ctxmenu");
    if (!this.simMenu.hidden) this.simMenu.hidden = true;
  }

  private async loadNeighbors(trackId: string) {
    const run = this.neighborRunner.next();
    const filter: SmartCrateFilter = {
      unplayed_only: this.neighborsUnheardOnly,
      min_rating: null,
      min_bpm: null,
      max_bpm: null,
      genre: null,
      scene: null,
      artist: null,
      album: null,
      camelot_key: null,
      max_delta_camelot: null,
    };
    const cacheKey = `${trackId}|${this.neighborsUnheardOnly ? "unheard" : "all"}`;
    try {
      const hits = await api.hybridSearchCrate(trackId, filter, 8);
      if (!run.isCurrent()) return;
      this.neighborCache.set(cacheKey, hits);
      const box = this.inspBody.querySelector<HTMLElement>("#insp-neighbors");
      if (box && this.activeTrack()?.id === trackId) {
        box.innerHTML = this.renderNeighborItems(hits, trackId);
        this.bindInspectorTrackClicks();
      }
    } catch {
      if (!run.isCurrent()) return;
      const box = this.inspBody.querySelector<HTMLElement>("#insp-neighbors");
      if (box) box.innerHTML = `<div class="muted">Similar tracks unavailable.</div>`;
    }
  }
}
