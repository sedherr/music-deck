// Library tab: playlist rail + cover canvas | 3-column cascade | 120 FPS virtualized table.

import { api, type Playlist, type RecentPlayItem, type Track } from "../api";
import { drawCover } from "../covers";
import { bindPointerScrub, escapeStack, persistJson, ScrollMemory, uiPrefs } from "../dom";
import { icons } from "../icons";
import { codecLabel, enqueueAfterCurrent, fmtTime, playFrom, startRadioFromTrack, store, toast, toastAction } from "../store";
import { LibraryDrawer, type DrawerTab, type FilterPillKind } from "./LibraryDrawer";

const CASCADE_ROW_H = 22;
const OVERSCAN = 6;
const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

const h = <K extends keyof HTMLElementTagNameMap>(tag: K, cls = "", attrs: Record<string, string> = {}) => {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
};

// ---------------------------------------------------------------------------- VirtualList

/**
 * Fixed-row-height virtual list. Row elements are pooled and mapped by `index % pool`,
 * so scrolling one row re-renders exactly one element; all moves are compositor-only
 * `translateY` transforms batched into a single rAF.
 */
export class VirtualList<T> {
  items: T[] = [];
  private spacer = h("div", "vlist-spacer");
  private layer = h("div", "vlist-layer");
  private pool: { el: HTMLElement; index: number }[] = [];
  private raf = 0;
  private viewH = 0;

  constructor(
    readonly viewport: HTMLElement,
    private rowH: number,
    private create: () => HTMLElement,
    private render: (el: HTMLElement, item: T, index: number) => void,
  ) {
    viewport.classList.add("vlist");
    viewport.append(this.spacer, this.layer);
    viewport.addEventListener("scroll", () => this.schedule(), { passive: true });
    new ResizeObserver(() => {
      this.viewH = viewport.clientHeight;
      this.schedule();
    }).observe(viewport);
  }

  setItems(items: T[], keepScroll = false) {
    this.items = items;
    this.spacer.style.height = `${items.length * this.rowH}px`;
    if (!keepScroll) this.viewport.scrollTop = 0;
    this.invalidate();
  }

  setRowHeight(px: number) {
    if (this.rowH === px) return;
    const prevTopIndex = this.rowH > 0 ? this.viewport.scrollTop / this.rowH : 0;
    this.rowH = px;
    this.spacer.style.height = `${this.items.length * this.rowH}px`;
    for (const p of this.pool) p.el.style.height = `${px}px`;
    this.viewport.scrollTop = Math.round(prevTopIndex * this.rowH);
    this.invalidate();
  }

  /** Re-render every visible row (data changed, same items). */
  invalidate() {
    for (const p of this.pool) p.index = -1;
    this.schedule();
  }

  /** Drop pooled rows (row template changed, e.g. optional columns toggled). */
  rebuild() {
    this.layer.textContent = "";
    this.pool = [];
    this.schedule();
  }

  scrollToIndex(i: number, center = false) {
    const top = i * this.rowH;
    const vh = this.viewport.clientHeight;
    if (center) this.viewport.scrollTop = Math.max(0, top - vh / 2 + this.rowH / 2);
    else if (top < this.viewport.scrollTop) this.viewport.scrollTop = top;
    else if (top + this.rowH > this.viewport.scrollTop + vh) this.viewport.scrollTop = top + this.rowH - vh;
    this.schedule();
  }

  pageSize() {
    return Math.max(1, Math.floor(this.viewport.clientHeight / this.rowH) - 1);
  }

  private schedule() {
    if (!this.raf) {
      this.raf = requestAnimationFrame(() => {
        this.raf = 0;
        this.paint();
      });
    }
  }

  private paint() {
    const h = this.viewH || this.viewport.clientHeight;
    const first = Math.max(0, Math.floor(this.viewport.scrollTop / this.rowH) - OVERSCAN);
    const want = Math.ceil(h / this.rowH) + OVERSCAN * 2;
    if (this.pool.length < want) {
      while (this.pool.length < want) {
        const el = this.create();
        el.style.height = `${this.rowH}px`;
        this.layer.append(el);
        this.pool.push({ el, index: -1 });
      }
      for (const p of this.pool) p.index = -1;
    }
    const n = this.pool.length;
    const seen = new Set<number>();
    for (let idx = first; idx < first + n; idx++) {
      const slotNo = idx % n;
      seen.add(slotNo);
      const slot = this.pool[slotNo];
      if (idx >= this.items.length) {
        if (slot.index !== -2) {
          slot.el.hidden = true;
          slot.index = -2;
        }
        continue;
      }
      if (slot.index !== idx) {
        slot.el.hidden = false;
        slot.el.style.transform = `translateY(${idx * this.rowH}px)`;
        slot.el.dataset.index = String(idx);
        slot.index = idx;
        this.render(slot.el, this.items[idx], idx);
      }
    }
    for (let s = 0; s < n; s++) if (!seen.has(s)) this.pool[s].el.hidden = true;
  }
}

// ---------------------------------------------------------------------------- columns

type ColKey = "artist" | "track_no" | "title" | "album" | "year" | "format" | "bpm" | "key" | "dr" | "rate" | "duration";

interface ColDef {
  key: ColKey;
  label: string;
  width: string;
  optional?: boolean;
  end?: boolean;
  sort?: (t: Track) => string | number | null;
  text: (t: Track) => string;
}

const formatOf = (t: Track) => {
  const bits = t.bit_depth ? `${t.bit_depth}/` : "";
  const rate = t.sample_rate ? `${+(t.sample_rate / 1000).toFixed(1)}` : "";
  return `${codecLabel(t.codec, t.path)} ${bits}${rate}`.trim();
};

const COLS: ColDef[] = [
  { key: "artist", label: "Artist", width: "minmax(130px, 1.3fr)", sort: (t) => t.artist, text: (t) => t.artist },
  { key: "track_no", label: "#", width: "42px", end: true, sort: (t) => t.track_no, text: (t) => (t.track_no ? String(t.track_no) : "") },
  { key: "title", label: "Title", width: "minmax(180px, 2.2fr)", sort: (t) => t.title, text: (t) => t.title },
  { key: "album", label: "Album", width: "minmax(140px, 1.6fr)", sort: (t) => t.album, text: (t) => t.album },
  { key: "year", label: "Date", width: "56px", end: true, sort: (t) => t.year, text: (t) => (t.year ? String(t.year) : "") },
  { key: "format", label: "Format", width: "96px", sort: (t) => formatOf(t), text: formatOf },
  { key: "bpm", label: "BPM", width: "56px", end: true, optional: true, sort: (t) => t.bpm, text: (t) => (t.bpm ? t.bpm.toFixed(1) : "") },
  { key: "key", label: "Key", width: "48px", optional: true, sort: (t) => t.musical_key, text: (t) => t.musical_key ?? "" },
  { key: "dr", label: "DR", width: "44px", end: true, optional: true, sort: (t) => t.dr, text: (t) => (t.dr != null ? `DR${Math.round(t.dr)}` : "") },
  { key: "rate", label: "", width: "58px", text: () => "" },
  { key: "duration", label: "Length", width: "98px", end: true, sort: (t) => t.duration_ms, text: (t) => fmtTime(t.duration_ms) },
];

type FacetMode = "genre" | "scene" | "label";
type ArtistMode = "moniker" | "creator";
type AlbumMode = "all" | "gems";

const RECENT_PLAYLIST_ID = "__recent__";
const SMART_CRATES_KEY = "music-deck.smart-crates.v1";

interface SmartCrate {
  id: string;
  name: string;
  playlistId: string | null;
  facetMode: FacetMode;
  facetSel: string | null;
  artistMode: ArtistMode;
  artistSel: string | null;
  albumMode: AlbumMode;
  albumSel: string | null;
  bpmMin: number | null;
  bpmMax: number | null;
  camelotKey: string | null;
  unplayedOnly: boolean;
}

const smartCratesStore = persistJson<{ items: SmartCrate[] }>(SMART_CRATES_KEY, { items: [] });

interface CascadeItem {
  key: string | null;
  label: string;
  sub?: string;
  count: number;
}

const albumKey = (t: Track) => `${t.album}␟${t.album_artist ?? t.artist}`;

// ---------------------------------------------------------------------------- view

export class LibraryView {
  readonly el = h("section", "library", { "aria-label": "Library" });

  private playlists: Playlist[] = [];
  private recentPlays: RecentPlayItem[] = [];
  private smartCrates: SmartCrate[] = smartCratesStore.load().items;
  private activeCrateId: string | null = null;
  private playlistSel: string | null = null;
  private facetMode: FacetMode = uiPrefs.load().facetMode;
  private artistMode: ArtistMode = uiPrefs.load().artistMode;
  private albumMode: AlbumMode = uiPrefs.load().albumMode;
  private facetSel: string | null = null;
  private artistSel: string | null = null;
  private albumSel: string | null = null;
  private bpmMin: number | null = null;
  private bpmMax: number | null = null;
  private camelotKey: string | null = null;
  private unplayedOnly = false;
  private sortKey: ColKey | null = (uiPrefs.load().sortKey as ColKey | null) ?? null;
  private sortDir: 1 | -1 = uiPrefs.load().sortDir === -1 ? -1 : 1;
  private selectedId: string | null = null;
  private rows: Track[] = [];
  private gemScore = new Map<string, number>();
  private scrollMemory = new ScrollMemory();
  private lastFilterSig = "";

  private railList = h("ul", "rail-list", { role: "listbox", "aria-label": "Library, Smart Crates, and Playlists" });
  private coverCanvas = h("canvas", "rail-cover-canvas", { width: "232", height: "232", "aria-hidden": "true" });
  private coverMeta = h("div", "rail-cover-meta");
  private head = h("table", "lib-head");
  private headRow = h("tr");
  private viewport = h("div", "lib-viewport", { tabindex: "0", role: "grid", "aria-label": "Tracks" });
  private status = h("div", "lib-status");
  private statusCount = h("span", "lib-status-count");
  private statusChips = h("div", "lib-status-chips");
  private saveCrateBtn = h("button", "status-save-crate", { type: "button", title: "Save active filter as a pinned Smart Crate" });
  private cratePopover = h("div", "crate-popover", { role: "dialog", "aria-label": "Save Smart Crate", hidden: "" });
  private cratePopoverTrigger: HTMLElement | null = null;
  private menu = h("div", "ctxmenu", { role: "menu", hidden: "" });
  private table: VirtualList<Track>;
  private facetList!: VirtualList<CascadeItem>;
  private artistList!: VirtualList<CascadeItem>;
  private albumList!: VirtualList<CascadeItem>;
  private cascadeHeads: Record<string, HTMLElement> = {};
  private drawer: LibraryDrawer;
  private drawerSplitter: HTMLElement;
  private onDrawerOpenChange?: (open: boolean) => void;

  private lastFollowedId: string | null = null;
  private lastPosSec = -1;

  constructor(opts?: { onDrawerOpenChange?: (open: boolean) => void }) {
    this.onDrawerOpenChange = opts?.onDrawerOpenChange;
    const prefs = uiPrefs.load();
    const initDrawerW = Math.max(248, Math.min(460, Math.round(prefs.drawerWidth || 312)));
    this.el.style.setProperty("--drawer-w", `${initDrawerW}px`);

    // Rail (fixed default width)
    const rail = h("aside", "rail", { "aria-label": "Library, Smart Crates, and cover" });
    const railHead = h("div", "rail-head");
    railHead.textContent = "Browse";
    const cover = h("div", "rail-cover");
    cover.append(this.coverCanvas, this.coverMeta);
    rail.append(railHead, this.railList, cover);

    // Cascade
    const cascade = h("div", "cascade");
    this.facetList = this.makeCascadeCol(cascade, "facet", (k) => {
      this.activeCrateId = null;
      this.facetSel = k;
      this.artistSel = null;
      this.albumSel = null;
      this.renderRail();
      this.recompute();
    });
    this.artistList = this.makeCascadeCol(cascade, "artist", (k) => {
      this.activeCrateId = null;
      this.artistSel = k;
      this.albumSel = null;
      this.renderRail();
      this.recompute();
    });
    this.albumList = this.makeCascadeCol(cascade, "album", (k) => {
      this.activeCrateId = null;
      this.albumSel = k;
      this.renderRail();
      this.recompute();
    });

    // Table
    const tableWrap = h("div", "lib-table");
    const thead = h("thead");
    thead.append(this.headRow);
    this.head.append(thead);
    const statusLeft = h("div", "lib-status-left");
    statusLeft.append(this.statusCount, this.statusChips);
    this.saveCrateBtn.textContent = "+ Save Crate";
    this.saveCrateBtn.addEventListener("click", () => this.openCratePopover(this.saveCrateBtn));
    this.status.append(statusLeft, this.saveCrateBtn);
    tableWrap.append(this.head, this.viewport, this.status);
    this.table = new VirtualList<Track>(this.viewport, store.rowHeight, () => this.createRow(), (el, t, i) => this.renderRow(el, t, i));
    this.viewport.addEventListener(
      "scroll",
      () => {
        if (this.lastFilterSig) {
          this.scrollMemory.save(this.lastFilterSig, this.viewport.scrollTop, this.selectedId);
        }
      },
      { passive: true },
    );

    const main = h("div", "lib-main");
    main.append(cascade, tableWrap);

    this.drawerSplitter = h("div", "lib-splitter", {
      role: "separator",
      "aria-orientation": "vertical",
      "aria-label": "Resize Queue and Inspector drawer",
      title: "Drag to resize drawer",
    });
    this.drawer = new LibraryDrawer({
      onFilterPill: (kind, value) => this.applyFilterPill(kind, value),
      onOpenChange: (open) => {
        this.drawerSplitter.hidden = !open;
        this.onDrawerOpenChange?.(open);
      },
    });
    this.drawerSplitter.hidden = !this.drawer.isOpen();

    let drawerStartX = 0;
    let drawerStartW = initDrawerW;
    let drawerCurW = initDrawerW;
    bindPointerScrub(this.drawerSplitter, {
      onStart: (cx) => {
        drawerStartX = cx;
        drawerStartW = Math.round(this.drawer.el.getBoundingClientRect().width);
        drawerCurW = drawerStartW;
      },
      onMove: (cx) => {
        drawerCurW = Math.max(248, Math.min(460, Math.round(drawerStartW - (cx - drawerStartX))));
        this.el.style.setProperty("--drawer-w", `${drawerCurW}px`);
      },
      onCommit: () => {
        uiPrefs.save({ drawerWidth: drawerCurW });
      },
      onCancel: () => {
        this.el.style.setProperty("--drawer-w", `${drawerStartW}px`);
      },
    });

    this.el.append(rail, main, this.drawerSplitter, this.drawer.el);
    document.body.append(this.menu, this.cratePopover);

    this.renderHeader();
    this.renderCascadeHeads();
    this.bindTableEvents();
    this.bindMenu();

    store.sub("tracks", () => {
      this.renderRail();
      this.recompute();
    });
    store.sub("tracks-meta", () => {
      void this.loadRecentPlays();
      if (this.albumMode === "gems" || this.unplayedOnly) this.recompute(true);
      else this.table.invalidate();
    });
    store.sub("nowplaying", () => {
      const pid = store.nowPlayingId ?? null;
      if (pid) void this.loadRecentPlays();
      if (store.followPlaying && pid && pid !== this.lastFollowedId) {
        this.lastFollowedId = pid;
        this.snapToTrackInView(pid, false);
      }
      this.lastPosSec = -1;
      this.table.invalidate();
      this.paintCover();
    });
    store.sub("omakase-jump", () => {
      const pid = store.nowPlayingId;
      if (!pid) return;
      this.lastFollowedId = pid;
      if (store.followPlaying) this.snapToTrackInView(pid);
    });
    store.sub("density", () => {
      this.table.setRowHeight(store.rowHeight);
    });
    store.sub("position", () => {
      const sec = Math.floor(store.positionMs / 1000);
      if (sec === this.lastPosSec) return;
      this.lastPosSec = sec;
      const np = store.nowPlaying;
      if (!np) return;
      const cell = this.viewport.querySelector<HTMLElement>(".row.is-playing .c-duration");
      if (cell) {
        const txt = `${fmtTime(store.positionMs)} / ${fmtTime(np.duration_ms)}`;
        if (cell.textContent !== txt) cell.textContent = txt;
      }
    });
    store.sub("optional-cols", () => {
      this.renderHeader();
      this.table.rebuild();
    });
    this.loadPlaylists();
    void this.loadRecentPlays();
  }

  mount(host: HTMLElement) {
    host.append(this.el);
    this.recompute();
  }

  // -------------------------------------------------------------- columns / header

  private visibleCols(): ColDef[] {
    return COLS.filter((c) => !c.optional || store.optionalCols);
  }

  private renderHeader() {
    const cols = this.visibleCols();
    this.el.style.setProperty("--lib-cols", cols.map((c) => c.width).join(" "));
    this.headRow.textContent = "";
    for (const c of cols) {
      const th = h("th", c.end ? "end" : "", { scope: "col" });
      th.setAttribute("aria-sort", this.sortKey === c.key ? (this.sortDir === 1 ? "ascending" : "descending") : "none");
      if (c.sort) {
        const b = h("button", "th-btn", { type: "button" });
        b.innerHTML = `<span>${c.label}</span><span class="sort-ind" aria-hidden="true">${
          this.sortKey === c.key ? (this.sortDir === 1 ? "▲" : "▼") : ""
        }</span>`;
        b.addEventListener("click", () => this.toggleSort(c.key));
        th.append(b);
      } else {
        th.innerHTML = `<span class="visually-hidden">Now playing</span>`;
      }
      this.headRow.append(th);
    }
  }

  private toggleSort(key: ColKey) {
    if (this.sortKey === key) {
      if (this.sortDir === 1) this.sortDir = -1;
      else {
        this.sortKey = null;
        this.sortDir = 1;
      }
    } else {
      this.sortKey = key;
      this.sortDir = 1;
    }
    uiPrefs.save({ sortKey: this.sortKey, sortDir: this.sortDir });
    this.renderHeader();
    this.recompute(true);
  }

  private createRow(): HTMLElement {
    const row = h("div", "row", { role: "row" });
    for (const c of this.visibleCols()) {
      const cell = h("span", `cell c-${c.key}${c.end ? " end" : ""}`, { role: "gridcell" });
      row.append(cell);
    }
    return row;
  }

  private renderRow(el: HTMLElement, t: Track, i: number) {
    const cols = this.visibleCols();
    const cells = el.children;
    const playing = t.id === store.nowPlayingId;
    el.classList.toggle("odd", i % 2 === 1);
    el.classList.toggle("selected", t.id === this.selectedId);
    el.classList.toggle("is-playing", playing);
    el.setAttribute("aria-selected", t.id === this.selectedId ? "true" : "false");
    for (let c = 0; c < cols.length; c++) {
      const cell = cells[c] as HTMLElement;
      if (cols[c].key === "rate") {
        const up = t.rating != null && t.rating >= 4.5;
        const down = t.rating != null && t.rating <= 0.5;
        const wrap = cell.firstElementChild as HTMLElement | null;
        if (!wrap) {
          cell.innerHTML = `<div class="row-rate-cell"><button type="button" class="row-thumb" data-rate="5" aria-label="Like"></button><button type="button" class="row-thumb" data-rate="0.5" aria-label="Dislike"></button></div>`;
          cell.querySelectorAll<HTMLButtonElement>(".row-thumb").forEach((btn) => {
            btn.addEventListener("click", (e) => {
              e.stopPropagation();
              const rowEl = btn.closest<HTMLElement>(".row");
              const tr = rowEl ? this.rows[Number(rowEl.dataset.index)] : null;
              if (!tr) return;
              const target = Number(btn.dataset.rate);
              const next = tr.rating === target ? null : target;
              void api.rateTrack(tr.id, next).then(() => {
                tr.rating = next;
                this.table.invalidate();
                store.emit("nowplaying");
              });
            });
          });
        }
        const box = cell.firstElementChild as HTMLElement;
        box.classList.toggle("has-rating", up || down);
        const [bUp, bDn] = box.children as unknown as [HTMLButtonElement, HTMLButtonElement];
        bUp.classList.toggle("active", up);
        bDn.classList.toggle("active", down);
        bUp.innerHTML = up ? icons.thumbUp : icons.thumbUpOutline;
        bDn.innerHTML = down ? icons.thumbDown : icons.thumbDownOutline;
      } else if (cols[c].key === "track_no") {
        if (playing) {
          if (cell.dataset.playing !== "1") {
            cell.dataset.playing = "1";
            cell.innerHTML = `<span class="playing-glyph" aria-hidden="true">${icons.playing}</span>`;
          }
        } else {
          const txt = cols[c].text(t);
          if (cell.dataset.playing === "1") {
            cell.dataset.playing = "0";
            cell.textContent = txt;
          } else if (cell.textContent !== txt) {
            cell.textContent = txt;
          }
        }
      } else if (cols[c].key === "duration") {
        const txt = playing ? `${fmtTime(store.positionMs)} / ${fmtTime(t.duration_ms)}` : cols[c].text(t);
        if (cell.textContent !== txt) cell.textContent = txt;
      } else {
        const txt = cols[c].text(t);
        if (cell.textContent !== txt) cell.textContent = txt;
      }
    }
  }

  // -------------------------------------------------------------- cascade

  private makeCascadeCol(host: HTMLElement, id: "facet" | "artist" | "album", onPick: (k: string | null) => void) {
    const col = h("div", `cascade-col cascade-${id}`);
    const head = h("div", "cascade-head");
    const vp = h("div", "cascade-viewport", { tabindex: "0", role: "listbox" });
    col.append(head, vp);
    host.append(col);
    this.cascadeHeads[id] = head;
    const list = new VirtualList<CascadeItem>(
      vp,
      CASCADE_ROW_H,
      () => {
        const r = h("div", "c-row", { role: "option" });
        r.innerHTML = `<span class="c-label"></span><span class="c-count"></span>`;
        return r;
      },
      (el, item) => {
        const sel = this.selOf(id) === item.key;
        el.classList.toggle("selected", sel);
        el.setAttribute("aria-selected", String(sel));
        (el.children[0] as HTMLElement).textContent = item.sub ? `${item.label} · ${item.sub}` : item.label;
        (el.children[1] as HTMLElement).textContent = item.count.toLocaleString();
        el.title = item.label;
      },
    );
    vp.addEventListener("click", (e) => {
      const r = (e.target as HTMLElement).closest<HTMLElement>(".c-row");
      if (!r) return;
      const item = list.items[Number(r.dataset.index)];
      if (item) onPick(item.key);
    });
    vp.addEventListener("dblclick", (e) => {
      if ((e.target as HTMLElement).closest(".c-row")) {
        e.preventDefault();
        window.getSelection()?.removeAllRanges();
        void playFrom(this.rows.map((t) => t.id), 0);
      }
    });
    vp.addEventListener("keydown", (e) => {
      const cur = list.items.findIndex((it) => it.key === this.selOf(id));
      let nextIdx = cur;
      if (e.key === "ArrowDown") nextIdx = Math.min(list.items.length - 1, cur + 1);
      else if (e.key === "ArrowUp") nextIdx = Math.max(0, cur - 1);
      else if (e.key === "Enter") return void playFrom(this.rows.map((t) => t.id), 0);
      else return;
      e.preventDefault();
      const it = list.items[nextIdx];
      if (it) {
        onPick(it.key);
        list.scrollToIndex(nextIdx);
      }
    });
    return list;
  }

  private selOf(id: "facet" | "artist" | "album") {
    return id === "facet" ? this.facetSel : id === "artist" ? this.artistSel : this.albumSel;
  }

  private pills<T extends string>(group: string, options: [T, string][], current: T, onPick: (v: T) => void) {
    const wrap = h("div", "pills", { role: "radiogroup", "aria-label": group });
    for (const [v, label] of options) {
      const b = h("button", "pill", { type: "button", role: "radio", "aria-checked": String(v === current) });
      b.textContent = label;
      b.addEventListener("click", () => onPick(v));
      wrap.append(b);
    }
    return wrap;
  }

  private renderCascadeHeads() {
    const f = this.cascadeHeads.facet;
    f.textContent = "";
    f.append(
      this.pills<FacetMode>("Facet", [["genre", "Genre"], ["scene", "Scene"], ["label", "Label"]], this.facetMode, (v) => {
        this.facetMode = v;
        this.facetSel = null;
        uiPrefs.save({ facetMode: v });
        this.renderCascadeHeads();
        this.recompute();
      }),
    );
    const a = this.cascadeHeads.artist;
    a.textContent = "";
    const at = h("span", "cascade-title");
    at.textContent = "Artist";
    a.append(
      at,
      this.pills<ArtistMode>("Artist grouping", [["moniker", "Moniker"], ["creator", "Creator"]], this.artistMode, (v) => {
        this.artistMode = v;
        this.artistSel = null;
        uiPrefs.save({ artistMode: v });
        this.renderCascadeHeads();
        this.recompute();
      }),
    );
    const al = this.cascadeHeads.album;
    al.textContent = "";
    const alt = h("span", "cascade-title");
    alt.textContent = "Album";
    al.append(
      alt,
      this.pills<AlbumMode>("Album filter", [["all", "All"], ["gems", "Unheard Gems (0 plays)"]], this.albumMode, (v) => {
        this.albumMode = v;
        this.albumSel = null;
        uiPrefs.save({ albumMode: v });
        this.renderCascadeHeads();
        this.recompute();
      }),
    );
  }

  private facetsOf(t: Track): string[] {
    const v = this.facetMode === "genre" ? t.genre : this.facetMode === "scene" ? t.scene : t.label;
    const raw = v?.trim();
    if (!raw) return ["—"];
    if (this.facetMode === "label") return [raw];
    const toks = Array.from(new Set(raw.split(";").map((s) => s.trim()).filter(Boolean)));
    return toks.length ? toks : ["—"];
  }

  private artistsOf(t: Track): string[] {
    if (this.artistMode === "creator") {
      const raw = (t.creator ?? t.moniker ?? t.artist)?.trim();
      if (!raw) return ["—"];
      const toks = Array.from(new Set(raw.split(" · ").map((s) => s.trim()).filter(Boolean)));
      return toks.length ? toks : ["—"];
    }
    return [(t.moniker ?? t.artist)?.trim() || "—"];
  }

  private group(src: Track[], keysOf: (t: Track) => string[], allLabel: string): CascadeItem[] {
    const m = new Map<string, number>();
    for (const t of src) {
      for (const k of keysOf(t)) {
        m.set(k, (m.get(k) ?? 0) + 1);
      }
    }
    const items = [...m.entries()].map(([k, n]) => ({ key: k, label: k, count: n }));
    items.sort((a, b) => collator.compare(a.label, b.label));
    return [{ key: null, label: allLabel, count: src.length }, ...items];
  }

  // -------------------------------------------------------------- pipeline

  private filterSig(): string {
    return [
      this.playlistSel ?? "",
      this.facetMode,
      this.artistMode,
      this.albumMode,
      this.facetSel ?? "",
      this.artistSel ?? "",
      this.albumSel ?? "",
      this.bpmMin ?? "",
      this.bpmMax ?? "",
      this.camelotKey ?? "",
      this.unplayedOnly ? "1" : "0",
      this.sortKey ?? "",
      this.sortDir,
    ].join("|");
  }

  private matchesExtraRules(
    t: Track,
    rules: { bpmMin: number | null; bpmMax: number | null; camelotKey: string | null; unplayedOnly: boolean },
  ): boolean {
    if (rules.bpmMin != null && (t.bpm == null || t.bpm < rules.bpmMin)) return false;
    if (rules.bpmMax != null && (t.bpm == null || t.bpm > rules.bpmMax)) return false;
    if (rules.camelotKey) {
      const want = rules.camelotKey.trim().toUpperCase();
      if ((t.musical_key ?? "").trim().toUpperCase() !== want) return false;
    }
    if (rules.unplayedOnly && t.play_count > 0) return false;
    return true;
  }

  private facetsForMode(t: Track, mode: FacetMode): string[] {
    const v = mode === "genre" ? t.genre : mode === "scene" ? t.scene : t.label;
    const raw = v?.trim();
    if (!raw) return ["—"];
    if (mode === "label") return [raw];
    const toks = Array.from(new Set(raw.split(";").map((s) => s.trim()).filter(Boolean)));
    return toks.length ? toks : ["—"];
  }

  private artistsForMode(t: Track, mode: ArtistMode): string[] {
    if (mode === "creator") {
      const raw = (t.creator ?? t.moniker ?? t.artist)?.trim();
      if (!raw) return ["—"];
      const toks = Array.from(new Set(raw.split(" · ").map((s) => s.trim()).filter(Boolean)));
      return toks.length ? toks : ["—"];
    }
    return [(t.moniker ?? t.artist)?.trim() || "—"];
  }

  private countCrateMatches(crate: SmartCrate): number {
    let base = store.tracks;
    if (crate.playlistId === RECENT_PLAYLIST_ID) {
      base = this.recentPlays.map((r) => store.byId.get(r.track_id)).filter((t): t is Track => !!t);
    } else if (crate.playlistId) {
      const pl = this.playlists.find((p) => p.id === crate.playlistId);
      base = pl ? pl.track_ids.map((id) => store.byId.get(id)).filter((t): t is Track => !!t) : store.tracks;
    }
    let count = 0;
    const unplayedAlbumKeys =
      crate.albumMode === "gems"
        ? (() => {
            const byAlb = new Map<string, boolean>();
            for (const t of base) {
              const k = albumKey(t);
              if (t.play_count > 0) byAlb.set(k, false);
              else if (!byAlb.has(k)) byAlb.set(k, true);
            }
            return byAlb;
          })()
        : null;
    for (const t of base) {
      if (crate.facetSel != null && !this.facetsForMode(t, crate.facetMode).includes(crate.facetSel)) continue;
      if (crate.artistSel != null && !this.artistsForMode(t, crate.artistMode).includes(crate.artistSel)) continue;
      if (crate.albumSel != null && albumKey(t) !== crate.albumSel) continue;
      if (unplayedAlbumKeys && !unplayedAlbumKeys.get(albumKey(t))) continue;
      if (!this.matchesExtraRules(t, crate)) continue;
      count++;
    }
    return count;
  }

  private recompute(keepScroll = false) {
    if (this.lastFilterSig) {
      this.scrollMemory.save(this.lastFilterSig, this.viewport.scrollTop, this.selectedId);
    }
    const all = store.tracks;
    let base = all;
    if (this.playlistSel === RECENT_PLAYLIST_ID) {
      base = this.recentPlays.map((r) => store.byId.get(r.track_id)).filter((t): t is Track => !!t);
    } else if (this.playlistSel) {
      const pl = this.playlists.find((p) => p.id === this.playlistSel);
      base = pl ? pl.track_ids.map((id) => store.byId.get(id)).filter((t): t is Track => !!t) : all;
    }

    // Column 1: Genre | Scene | Label
    const facetItems = this.group(base, (t) => this.facetsOf(t), `All ${this.facetMode}s`);
    if (this.facetSel != null && !facetItems.some((i) => i.key === this.facetSel)) this.facetSel = null;
    const f1 = this.facetSel == null ? base : base.filter((t) => this.facetsOf(t).includes(this.facetSel!));

    // Column 2: Artist (Moniker | Creator)
    const artistItems = this.group(f1, (t) => this.artistsOf(t), "All artists");
    if (this.artistSel != null && !artistItems.some((i) => i.key === this.artistSel)) this.artistSel = null;
    const f2 = this.artistSel == null ? f1 : f1.filter((t) => this.artistsOf(t).includes(this.artistSel!));

    // Column 3: Album (All | Unheard Gems)
    const albums = new Map<string, { label: string; sub: string; tracks: Track[] }>();
    for (const t of f2) {
      const k = albumKey(t);
      let a = albums.get(k);
      if (!a) albums.set(k, (a = { label: t.album || "—", sub: t.album_artist ?? t.artist, tracks: [] }));
      a.tracks.push(t);
    }
    let albumEntries = [...albums.entries()];
    this.gemScore.clear();
    if (this.albumMode === "gems") {
      // High-conviction unheard gems: albums with zero plays, ranked by mean taste prior.
      albumEntries = albumEntries.filter(([, a]) => a.tracks.every((t) => t.play_count === 0));
      for (const [k, a] of albumEntries) {
        const priors = a.tracks.map((t) => t.taste_prior ?? 0);
        this.gemScore.set(k, priors.reduce((s, p) => s + p, 0) / Math.max(1, priors.length));
      }
      albumEntries.sort((x, y) => (this.gemScore.get(y[0]) ?? 0) - (this.gemScore.get(x[0]) ?? 0));
    } else {
      albumEntries.sort((x, y) => collator.compare(x[1].label, y[1].label));
    }
    const albumItems: CascadeItem[] = [
      { key: null, label: this.albumMode === "gems" ? "All unheard gems" : "All albums", count: albumEntries.reduce((s, [, a]) => s + a.tracks.length, 0) },
      ...albumEntries.map(([k, a]) => ({
        key: k,
        label: a.label,
        sub: this.albumMode === "gems" ? `${a.sub} · ${(5 * (this.gemScore.get(k) ?? 0)).toFixed(1)}★ prior` : a.sub,
        count: a.tracks.length,
      })),
    ];
    if (this.albumSel != null && !albums.has(this.albumSel)) this.albumSel = null;
    let f3: Track[];
    if (this.albumSel != null) f3 = albums.get(this.albumSel)!.tracks;
    else if (this.albumMode === "gems") f3 = albumEntries.flatMap(([, a]) => a.tracks);
    else f3 = f2;

    if (this.bpmMin != null || this.bpmMax != null || this.camelotKey || this.unplayedOnly) {
      const rules = {
        bpmMin: this.bpmMin,
        bpmMax: this.bpmMax,
        camelotKey: this.camelotKey,
        unplayedOnly: this.unplayedOnly,
      };
      f3 = f3.filter((t) => this.matchesExtraRules(t, rules));
    }

    this.rows = this.sort(f3);
    store.visibleIds = this.rows.map((t) => t.id);

    const filterParts: string[] = [];
    if (this.playlistSel === RECENT_PLAYLIST_ID) {
      filterParts.push("Recently Played");
    } else if (this.playlistSel) {
      const pl = this.playlists.find((p) => p.id === this.playlistSel);
      if (pl) filterParts.push(pl.name);
    }
    if (this.facetSel) filterParts.push(this.facetSel);
    if (this.artistSel) filterParts.push(this.artistSel);
    if (this.albumSel) filterParts.push(albums.get(this.albumSel)?.label ?? this.albumSel);
    else if (this.albumMode === "gems") filterParts.push("Unheard Gems");
    if (this.bpmMin != null || this.bpmMax != null) {
      filterParts.push(`${this.bpmMin ?? "…"}–${this.bpmMax ?? "…"} BPM`);
    }
    if (this.camelotKey) filterParts.push(this.camelotKey.toUpperCase());
    if (this.unplayedOnly) filterParts.push("Unplayed");
    const nextFilterLabel = filterParts.length ? filterParts.join(" · ") : null;
    if (store.filterLabel !== nextFilterLabel) {
      store.filterLabel = nextFilterLabel;
      store.emit("prefs");
    }

    this.facetList.setItems(facetItems, keepScroll);
    this.artistList.setItems(artistItems, keepScroll);
    this.albumList.setItems(albumItems, keepScroll);

    const nextSig = this.filterSig();
    const saved = !keepScroll && nextSig !== this.lastFilterSig ? this.scrollMemory.restore(nextSig) : undefined;
    this.lastFilterSig = nextSig;
    if (saved) {
      if (saved.selectedId && this.rows.some((t) => t.id === saved.selectedId)) {
        this.selectedId = saved.selectedId;
      }
      this.table.setItems(this.rows, true);
      this.viewport.scrollTop = saved.scrollTop;
    } else {
      this.table.setItems(this.rows, keepScroll);
    }
    this.statusCount.textContent = `${this.rows.length.toLocaleString()} of ${all.length.toLocaleString()} tracks`;
    this.renderStatusChips();
    this.paintCover();
  }

  private renderStatusChips() {
    this.statusChips.textContent = "";
    const addChip = (label: string, onClear: () => void) => {
      const b = h("button", "status-rule-chip", { type: "button", title: `Remove ${label}` });
      b.textContent = `${label} ×`;
      b.addEventListener("click", () => {
        this.activeCrateId = null;
        onClear();
        this.renderRail();
        this.recompute();
      });
      this.statusChips.append(b);
    };
    if (this.bpmMin != null || this.bpmMax != null) {
      const bpmLabel =
        this.bpmMin != null && this.bpmMax != null
          ? `${this.bpmMin}–${this.bpmMax} BPM`
          : this.bpmMin != null
            ? `≥${this.bpmMin} BPM`
            : `≤${this.bpmMax} BPM`;
      addChip(bpmLabel, () => {
        this.bpmMin = null;
        this.bpmMax = null;
      });
    }
    if (this.camelotKey) {
      addChip(`Key ${this.camelotKey.toUpperCase()}`, () => {
        this.camelotKey = null;
      });
    }
    if (this.unplayedOnly) {
      addChip("Unplayed", () => {
        this.unplayedOnly = false;
      });
    }
  }

  private sort(src: Track[]): Track[] {
    const natural = (a: Track, b: Track) =>
      collator.compare(a.album_artist ?? a.artist, b.album_artist ?? b.artist) ||
      collator.compare(a.album, b.album) ||
      (a.track_no ?? 0) - (b.track_no ?? 0) ||
      collator.compare(a.title, b.title);
    const col = COLS.find((c) => c.key === this.sortKey);
    if (!col?.sort) {
      if (this.playlistSel === RECENT_PLAYLIST_ID) return src.slice(); // keep reverse-chronological play order
      if (this.albumMode === "gems" && this.albumSel == null) return src.slice(); // keep gem ranking
      return src.slice().sort(natural);
    }
    const getter = col.sort;
    const dir = this.sortDir;
    const keyed = src.map((t) => ({ t, k: getter(t) }));
    keyed.sort((a, b) => {
      const ka = a.k;
      const kb = b.k;
      if (ka == null || ka === "") return kb == null || kb === "" ? natural(a.t, b.t) : 1;
      if (kb == null || kb === "") return -1;
      const c = typeof ka === "number" && typeof kb === "number" ? ka - kb : collator.compare(String(ka), String(kb));
      return c * dir || natural(a.t, b.t);
    });
    return keyed.map((x) => x.t);
  }

  /** Scrolls `id` into view if present in the current filter (never wipes active filters). */
  private snapToTrackInView(id: string, repaint = true): boolean {
    const idx = this.rows.findIndex((t) => t.id === id);
    if (idx < 0) return false;
    this.selectedId = id;
    this.drawer.setInspectedTrack(id);
    this.table.scrollToIndex(idx, true);
    if (repaint) {
      this.table.invalidate();
      this.paintCover();
    }
    return true;
  }

  toggleDrawer() {
    this.drawer.toggle();
  }

  openDrawer(tab?: DrawerTab) {
    if (tab) this.drawer.setTab(tab);
    this.drawer.setOpen(true);
  }

  isDrawerOpen(): boolean {
    return this.drawer.isOpen();
  }

  applyFilterPill(kind: FilterPillKind, value: string) {
    this.activeCrateId = null;
    this.playlistSel = null;
    this.albumSel = null;
    this.albumMode = "all";
    this.bpmMin = null;
    this.bpmMax = null;
    this.camelotKey = null;
    this.unplayedOnly = false;
    if (kind === "creator") {
      this.facetSel = null;
      this.artistMode = "creator";
      this.artistSel = value;
      uiPrefs.save({ artistMode: "creator" });
    } else {
      this.artistSel = null;
      this.facetMode = kind;
      this.facetSel = value;
      uiPrefs.save({ facetMode: kind });
    }
    this.renderCascadeHeads();
    this.renderRail();
    this.recompute();
  }

  /** Clears filters and scrolls `id` into view (used by Ctrl+K "reveal" & Locate playing). */
  revealTrack(id: string) {
    this.activeCrateId = null;
    this.playlistSel = null;
    this.facetSel = this.artistSel = this.albumSel = null;
    this.albumMode = "all";
    this.bpmMin = null;
    this.bpmMax = null;
    this.camelotKey = null;
    this.unplayedOnly = false;
    this.renderCascadeHeads();
    this.renderRail();
    this.recompute();
    const i = this.rows.findIndex((t) => t.id === id);
    if (i >= 0) {
      this.select(i);
      this.table.scrollToIndex(i, true);
      this.viewport.focus({ preventScroll: true });
    }
  }

  // -------------------------------------------------------------- rail

  private async loadPlaylists() {
    try {
      this.playlists = await api.listPlaylists();
      for (const pl of this.playlists) {
        for (const ext of pl.extra_tracks ?? []) {
          if (!store.byId.has(ext.id)) store.byId.set(ext.id, ext);
        }
      }
    } catch (e) {
      this.playlists = [];
      toast(`foobar2000 playlists unavailable: ${e}`, "error");
    }
    this.renderRail();
    if (this.playlistSel && this.playlistSel !== RECENT_PLAYLIST_ID) {
      this.recompute(true);
    }
  }

  /** Appends track IDs to the currently selected Playlist (foobar2000 enqueue behavior) and persists them. */
  async appendToCurrentPlaylist(ids: string[]): Promise<string | null> {
    if (!this.playlistSel || this.playlistSel === RECENT_PLAYLIST_ID) return null;
    const pl = this.playlists.find((p) => p.id === this.playlistSel);
    if (!pl || !ids.length) return null;

    const existing = new Set(pl.track_ids);
    const toAdd: string[] = [];
    const pairs: [string, string][] = [];
    for (const id of ids) {
      if (!existing.has(id)) {
        existing.add(id);
        pl.track_ids.push(id);
        toAdd.push(id);
        const t = store.byId.get(id);
        if (t?.path) pairs.push([id, t.path]);
      }
    }
    if (pairs.length) {
      await api.appendPlaylistTracks(pl.id, pairs).catch(() => {});
    }
    // Clear sub-filters so the newly added tracks are guaranteed visible in the playlist table.
    this.facetSel = this.artistSel = this.albumSel = null;
    this.bpmMin = this.bpmMax = null;
    this.camelotKey = null;
    this.unplayedOnly = false;
    this.renderRail();
    this.recompute(true);
    const firstNew = toAdd[0] ?? ids[0];
    if (firstNew) this.snapToTrackInView(firstNew);
    return pl.name;
  }

  private async loadRecentPlays() {
    try {
      this.recentPlays = await api.listRecentlyPlayed(250);
    } catch {
      this.recentPlays = [];
    }
    this.renderRail();
    if (this.playlistSel === RECENT_PLAYLIST_ID) {
      this.recompute(true);
    }
  }

  private saveSmartCrates() {
    smartCratesStore.save({ items: this.smartCrates });
  }

  private applySmartCrate(crate: SmartCrate) {
    this.activeCrateId = crate.id;
    this.playlistSel = crate.playlistId;
    this.facetMode = crate.facetMode;
    this.facetSel = crate.facetSel;
    this.artistMode = crate.artistMode;
    this.artistSel = crate.artistSel;
    this.albumMode = crate.albumMode;
    this.albumSel = crate.albumSel;
    this.bpmMin = crate.bpmMin;
    this.bpmMax = crate.bpmMax;
    this.camelotKey = crate.camelotKey;
    this.unplayedOnly = crate.unplayedOnly;
    uiPrefs.save({ facetMode: crate.facetMode, artistMode: crate.artistMode, albumMode: crate.albumMode });
    this.renderCascadeHeads();
    this.renderRail();
    this.recompute();
  }

  private deleteSmartCrate(crateId: string) {
    const idx = this.smartCrates.findIndex((c) => c.id === crateId);
    if (idx < 0) return;
    const [removed] = this.smartCrates.splice(idx, 1);
    const wasActive = this.activeCrateId === crateId;
    if (wasActive) this.activeCrateId = null;
    this.saveSmartCrates();
    this.renderRail();
    toastAction({
      message: `Removed Smart Crate "${removed.name}"`,
      durationMs: 5000,
      onUndo: () => {
        const at = Math.min(idx, this.smartCrates.length);
        this.smartCrates.splice(at, 0, removed);
        if (wasActive) this.activeCrateId = removed.id;
        this.saveSmartCrates();
        this.renderRail();
      },
    });
  }

  private closeCratePopover() {
    if (this.cratePopover.hidden) return;
    this.cratePopover.hidden = true;
    escapeStack.remove("smart-crate-popover");
    this.cratePopoverTrigger?.focus({ preventScroll: true });
    this.cratePopoverTrigger = null;
  }

  private openCratePopover(trigger: HTMLElement) {
    if (!this.cratePopover.hidden) {
      this.closeCratePopover();
      return;
    }
    this.cratePopoverTrigger = trigger;
    const suggestedName = store.filterLabel || "Smart Crate";
    const escAttr = (s: string) => s.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");
    this.cratePopover.innerHTML = `
      <form class="crate-form" id="crate-form">
        <div class="crate-form-title">Pin Smart Crate</div>
        <label class="crate-field">
          <span>Name</span>
          <input type="text" id="crate-name" class="crate-input" value="${escAttr(suggestedName)}" maxlength="64" required />
        </label>
        <div class="crate-rule-grid">
          <label class="crate-field">
            <span>BPM min</span>
            <input type="number" id="crate-bpm-min" class="crate-input" min="40" max="240" placeholder="Any" value="${this.bpmMin ?? ""}" />
          </label>
          <label class="crate-field">
            <span>BPM max</span>
            <input type="number" id="crate-bpm-max" class="crate-input" min="40" max="240" placeholder="Any" value="${this.bpmMax ?? ""}" />
          </label>
          <label class="crate-field">
            <span>Key</span>
            <input type="text" id="crate-key" class="crate-input" maxlength="6" placeholder="e.g. 8A" value="${escAttr(this.camelotKey ?? "")}" />
          </label>
        </div>
        <label class="crate-check">
          <input type="checkbox" id="crate-unplayed"${this.unplayedOnly ? " checked" : ""} />
          <span>Unplayed only (0 plays)</span>
        </label>
        <div class="crate-form-foot">
          <button type="button" class="crate-btn" id="crate-cancel">Cancel</button>
          <button type="submit" class="crate-btn crate-btn-primary">Pin Crate</button>
        </div>
      </form>
    `;

    this.cratePopover.hidden = false;
    const rect = trigger.getBoundingClientRect();
    const popW = 284;
    const popH = 236;
    const left = Math.max(10, Math.min(window.innerWidth - popW - 10, rect.left - popW + rect.width));
    const top = rect.top > popH + 16 ? rect.top - popH - 8 : Math.min(window.innerHeight - popH - 10, rect.bottom + 8);
    this.cratePopover.style.left = `${Math.round(left)}px`;
    this.cratePopover.style.top = `${Math.round(top)}px`;

    const nameInput = this.cratePopover.querySelector<HTMLInputElement>("#crate-name")!;
    nameInput.focus();
    nameInput.select();

    this.cratePopover.querySelector("#crate-cancel")?.addEventListener("click", () => this.closeCratePopover());
    this.cratePopover.querySelector<HTMLFormElement>("#crate-form")?.addEventListener("submit", (e) => {
      e.preventDefault();
      const name = nameInput.value.trim() || "Smart Crate";
      const minRaw = this.cratePopover.querySelector<HTMLInputElement>("#crate-bpm-min")!.value.trim();
      const maxRaw = this.cratePopover.querySelector<HTMLInputElement>("#crate-bpm-max")!.value.trim();
      const keyRaw = this.cratePopover.querySelector<HTMLInputElement>("#crate-key")!.value.trim().toUpperCase();
      const unplayed = this.cratePopover.querySelector<HTMLInputElement>("#crate-unplayed")!.checked;
      const bpmMin = minRaw && Number.isFinite(Number(minRaw)) ? Number(minRaw) : null;
      const bpmMax = maxRaw && Number.isFinite(Number(maxRaw)) ? Number(maxRaw) : null;
      const crate: SmartCrate = {
        id: `crate_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`,
        name,
        playlistId: this.playlistSel,
        facetMode: this.facetMode,
        facetSel: this.facetSel,
        artistMode: this.artistMode,
        artistSel: this.artistSel,
        albumMode: this.albumMode,
        albumSel: this.albumSel,
        bpmMin,
        bpmMax,
        camelotKey: keyRaw || null,
        unplayedOnly: unplayed,
      };
      this.smartCrates.unshift(crate);
      this.saveSmartCrates();
      this.closeCratePopover();
      this.applySmartCrate(crate);
      toast(`Pinned Smart Crate "${crate.name}"`);
    });

    escapeStack.push("smart-crate-popover", () => this.closeCratePopover(), trigger);
  }

  private renderRail() {
    this.railList.textContent = "";
    const addSection = (label: string, action?: { text: string; title: string; onClick: (btn: HTMLButtonElement) => void }) => {
      const li = h("li", "rail-section", { role: "presentation" });
      const sp = h("span");
      sp.textContent = label;
      li.append(sp);
      if (action) {
        const b = h("button", "rail-sec-btn", { type: "button", title: action.title });
        b.textContent = action.text;
        b.addEventListener("click", (e) => {
          e.stopPropagation();
          action.onClick(b);
        });
        li.append(b);
      }
      this.railList.append(li);
    };
    const add = (id: string | null, name: string, count: number) => {
      const selected = this.activeCrateId == null && this.playlistSel === id;
      const li = h("li", "rail-item", { role: "option", "aria-selected": String(selected), tabindex: "-1" });
      li.innerHTML = `<span class="rail-name"></span><span class="rail-count num-tabular"></span>`;
      (li.children[0] as HTMLElement).textContent = name;
      (li.children[1] as HTMLElement).textContent = count.toLocaleString();
      li.addEventListener("click", () => {
        this.activeCrateId = null;
        this.playlistSel = id;
        this.facetSel = this.artistSel = this.albumSel = null;
        this.bpmMin = this.bpmMax = null;
        this.camelotKey = null;
        this.unplayedOnly = false;
        this.renderRail();
        this.recompute();
      });
      li.addEventListener("dblclick", () => void playFrom(this.rows.map((t) => t.id), 0));
      this.railList.append(li);
    };

    add(null, "Library", store.tracks.length);
    const recentCount = this.recentPlays.reduce((n, r) => n + (store.byId.has(r.track_id) ? 1 : 0), 0);
    add(RECENT_PLAYLIST_ID, "Recently Played", recentCount);

    addSection("Smart Crates", {
      text: "+ Save",
      title: "Save current filter as a Smart Crate",
      onClick: (btn) => this.openCratePopover(btn),
    });
    if (!this.smartCrates.length) {
      const empty = h("li", "rail-empty", { role: "presentation" });
      empty.textContent = "Pin any filter or BPM/key rule";
      this.railList.append(empty);
    } else {
      for (const crate of this.smartCrates) {
        const selected = this.activeCrateId === crate.id;
        const li = h("li", "rail-item rail-crate", { role: "option", "aria-selected": String(selected), tabindex: "-1" });
        const nameEl = h("span", "rail-name");
        nameEl.textContent = crate.name;
        const right = h("span", "rail-right");
        const cntEl = h("span", "rail-count num-tabular");
        cntEl.textContent = this.countCrateMatches(crate).toLocaleString();
        const delBtn = h("button", "rail-del", { type: "button", title: `Remove "${crate.name}"`, "aria-label": `Remove Smart Crate ${crate.name}` });
        delBtn.textContent = "×";
        delBtn.addEventListener("click", (e) => {
          e.stopPropagation();
          this.deleteSmartCrate(crate.id);
        });
        right.append(cntEl, delBtn);
        li.append(nameEl, right);
        li.addEventListener("click", () => this.applySmartCrate(crate));
        li.addEventListener("dblclick", () => void playFrom(this.rows.map((t) => t.id), 0));
        this.railList.append(li);
      }
    }

    if (this.playlists.length) {
      addSection("Playlists");
      for (const p of this.playlists) add(p.id, p.name, p.track_ids.length);
    }
  }

  private paintCover() {
    const sel = this.selectedId != null ? store.byId.get(this.selectedId) ?? null : null;
    const t = sel ?? store.nowPlaying;
    const hidden = !!t && t.id === store.nowPlayingId && store.blind;
    void drawCover(this.coverCanvas, t, hidden);
    if (!t) {
      this.coverMeta.innerHTML = `<div class="rail-cover-title">Nothing selected</div>`;
      return;
    }
    if (hidden) {
      this.coverMeta.innerHTML = `<div class="rail-cover-title">Surprise Me</div><div class="rail-cover-sub">Hidden until reveal</div>`;
      return;
    }
    this.coverMeta.innerHTML = `<div class="rail-cover-title"></div><div class="rail-cover-sub"></div><div class="rail-cover-sub"></div>`;
    (this.coverMeta.children[0] as HTMLElement).textContent = t.album || t.title;
    (this.coverMeta.children[1] as HTMLElement).textContent = [t.album_artist ?? t.artist, t.year].filter(Boolean).join(" · ");
    (this.coverMeta.children[2] as HTMLElement).textContent = [t.label, t.scene].filter(Boolean).join(" · ");
  }

  // -------------------------------------------------------------- interaction

  private select(i: number) {
    const t = this.rows[i];
    if (!t) return;
    this.selectedId = t.id;
    this.drawer.setInspectedTrack(t.id);
    this.table.invalidate();
    this.paintCover();
  }

  private selectedIndex() {
    return this.selectedId == null ? -1 : this.rows.findIndex((t) => t.id === this.selectedId);
  }

  private rowIndexFromEvent(e: Event): number {
    const r = (e.target as HTMLElement).closest<HTMLElement>(".row");
    return r ? Number(r.dataset.index) : -1;
  }

  private bindTableEvents() {
    this.viewport.addEventListener("click", (e) => {
      const i = this.rowIndexFromEvent(e);
      if (i >= 0) this.select(i);
    });
    this.viewport.addEventListener("dblclick", (e) => {
      const i = this.rowIndexFromEvent(e);
      if (i >= 0) {
        e.preventDefault();
        window.getSelection()?.removeAllRanges();
        void playFrom(this.rows.map((t) => t.id), i);
      }
    });
    this.viewport.addEventListener("contextmenu", (e) => {
      const i = this.rowIndexFromEvent(e);
      if (i < 0) return;
      e.preventDefault();
      this.select(i);
      this.openMenu(this.rows[i], e.clientX, e.clientY);
    });
    this.viewport.addEventListener("keydown", (e) => {
      const cur = this.selectedIndex();
      let n = cur;
      switch (e.key) {
        case "ArrowDown":
          n = Math.min(this.rows.length - 1, cur + 1);
          break;
        case "ArrowUp":
          n = Math.max(0, cur - 1);
          break;
        case "PageDown":
          n = Math.min(this.rows.length - 1, cur + this.table.pageSize());
          break;
        case "PageUp":
          n = Math.max(0, cur - this.table.pageSize());
          break;
        case "Home":
          n = 0;
          break;
        case "End":
          n = this.rows.length - 1;
          break;
        case "Enter":
          if (cur >= 0) void playFrom(this.rows.map((t) => t.id), cur);
          e.preventDefault();
          return;
        case "ContextMenu": {
          if (cur < 0) return;
          const r = this.viewport.getBoundingClientRect();
          this.openMenu(this.rows[cur], r.left + 80, r.top + (cur * store.rowHeight - this.viewport.scrollTop) + store.rowHeight);
          e.preventDefault();
          return;
        }
        default:
          return;
      }
      e.preventDefault();
      if (n >= 0) {
        this.select(n);
        this.table.scrollToIndex(n);
      }
    });
  }

  // -------------------------------------------------------------- context menu

  private bindMenu() {
    const close = () => this.closeMenu();
    document.addEventListener("pointerdown", (e) => {
      if (!this.menu.hidden && !this.menu.contains(e.target as Node)) close();
    });
    this.viewport.addEventListener("scroll", close, { passive: true });
    window.addEventListener("blur", close);
    this.menu.addEventListener("keydown", (e) => {
      const items = [...this.menu.querySelectorAll<HTMLButtonElement>("button:not([disabled])")];
      const i = items.indexOf(document.activeElement as HTMLButtonElement);
      if (e.key === "ArrowDown") items[(i + 1) % items.length]?.focus();
      else if (e.key === "ArrowUp") items[(i - 1 + items.length) % items.length]?.focus();
      else return;
      e.preventDefault();
    });
  }

  openMenu(t: Track, x: number, y: number, trigger?: HTMLElement | null) {
    const restoreEl = trigger ?? (document.activeElement instanceof HTMLElement ? document.activeElement : this.viewport);
    const cur = store.nowPlaying;
    const canBridge = !!cur && cur.id !== t.id;
    this.menu.innerHTML = "";
    const item = (label: string, run: () => void, opts: { disabled?: boolean; hint?: string; checked?: boolean } = {}) => {
      const b = h("button", "ctx-item", { type: "button", role: opts.checked == null ? "menuitem" : "menuitemcheckbox" });
      if (opts.checked != null) b.setAttribute("aria-checked", String(opts.checked));
      b.disabled = !!opts.disabled;
      b.innerHTML = `<span class="ctx-label"></span><span class="ctx-hint"></span>`;
      (b.children[0] as HTMLElement).textContent = label;
      (b.children[1] as HTMLElement).textContent = opts.hint ?? "";
      b.addEventListener("click", () => {
        this.closeMenu();
        run();
      });
      this.menu.append(b);
    };
    const sep = () => this.menu.append(h("div", "ctx-sep", { role: "separator" }));

    item("Play", () => void playFrom(this.rows.map((r) => r.id), this.rows.indexOf(t)), { hint: "Enter" });
    item("Play next", () => {
      enqueueAfterCurrent([t.id]);
      toast(`Queued next: ${t.title}`);
    });
    sep();
    item("Bridge here from current song (8 tracks)", () => void this.bridgeTo(t), {
      disabled: !canBridge,
      hint: canBridge ? "geodesic" : cur ? "current track" : "nothing playing",
    });
    item("Save to Sample Jar (Ableton)", () => void this.stageToJar(t), { hint: "roulette" });
    item("Start Auto DJ from track", () => void startRadioFromTrack(t.id), { hint: "dj" });
    sep();
    item(
      "Toggle optional columns: BPM · Key · DR",
      () => {
        store.optionalCols = !store.optionalCols;
        uiPrefs.save({ optionalCols: store.optionalCols });
        store.emit("optional-cols");
      },
      { checked: store.optionalCols },
    );

    this.menu.hidden = false;
    const r = this.menu.getBoundingClientRect();
    const px = Math.min(x, window.innerWidth - r.width - 8);
    const py = Math.min(y, window.innerHeight - r.height - 8);
    this.menu.style.left = `${Math.max(8, px)}px`;
    this.menu.style.top = `${Math.max(8, py)}px`;
    this.menu.querySelector<HTMLButtonElement>("button:not([disabled])")?.focus({ preventScroll: true });
    escapeStack.push("ctxmenu", () => this.closeMenu(), restoreEl);
  }

  private closeMenu() {
    escapeStack.remove("ctxmenu");
    if (this.menu.hidden) return;
    const focusInside = this.menu.contains(document.activeElement);
    this.menu.hidden = true;
    if ((focusInside || this.el.contains(document.activeElement)) && !this.el.closest("[hidden]")) {
      this.viewport.focus({ preventScroll: true });
    }
  }

  private async bridgeTo(target: Track) {
    const cur = store.nowPlayingId;
    if (cur == null) return;
    try {
      const path = await api.geodesic(cur, target.id, 8);
      const ids = path.filter((id) => id !== cur && store.byId.has(id));
      if (!ids.includes(target.id)) ids.push(target.id);
      enqueueAfterCurrent(ids);
      toast(`Bridge queued: ${ids.length} tracks → ${target.title}`);
    } catch (e) {
      toast(`Geodesic bridge failed: ${e}`, "error");
    }
  }

  private async stageToJar(t: Track) {
    try {
      await api.stageRoulette(t.id, "track");
      toast(`Saved to Sample Jar: ${t.title}`);
    } catch (e) {
      toast(`Sample Jar failed: ${e}`, "error");
    }
  }

  /** Opens the context menu for the now-playing track (bottom-bar ⋮). */
  openMenuForNowPlaying(anchor: HTMLElement) {
    const t = store.nowPlaying;
    if (!t) return;
    const r = anchor.getBoundingClientRect();
    this.openMenu(t, r.left, r.top - 8 - 190, anchor);
  }
}
