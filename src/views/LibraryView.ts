// Library tab: playlist rail + cover canvas | 3-column cascade | 120 FPS virtualized table.
// Supports transactional playlist overlays, default stored playlist order, projected-key
// multi-select, pointer-capture drag-and-drop, capability-driven context menus, and Properties modal.

import {
  api,
  type InspectTrackInput,
  type PlaylistDetail,
  type PlaylistEntry,
  type PlaylistItemInput,
  type PlaylistMutationOp,
  type PlaylistMutationResult,
  type PlaylistSummary,
  type RecentPlayItem,
  type Track,
} from "../api";
import { albumKeyOf, TypeAhead, typeaheadTarget } from "../browse";
import { drawCover } from "../covers";
import {
  bindPointerScrub,
  createLatestRunner,
  escapeStack,
  isEditableTarget,
  persistJson,
  ScrollMemory,
  uiPrefs,
  type FocusTarget,
} from "../dom";
import { icons } from "../icons";
import {
  playingRowIndex,
  buildSelectedAlbumSortOrder,
  computeAppendSnapPlan,
  computeRangeBottomScrollTop,
  explorerOrder,
} from "../playlistOps";
import {
  appendToQueue,
  codecLabel,
  enqueueAfterCurrent,
  fmtTime,
  insertIntoQueueAt,
  playFrom,
  primeRestoredSession,
  removeTracksByPath,
  startRadioFromTrack,
  store,
  toast,
  toastAction,
} from "../store";
import { planSessionRestore, type SessionSnapshot, type SessionSource } from "../session";
import { LibraryDrawer, type DrawerTab, type FilterPillKind } from "./LibraryDrawer";
import { PropertiesModal } from "./PropertiesModal";
import { TaggerDialog } from "./TaggerDialog";

const CASCADE_ROW_H = 22;
const OVERSCAN = 6;
const DRAG_THRESHOLD_PX = 6;
const EDGE_SCROLL_PX = 36;
const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

const h = <K extends keyof HTMLElementTagNameMap>(tag: K, cls = "", attrs: Record<string, string> = {}) => {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
};

function newRequestId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `req_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
}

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
  private ro: ResizeObserver;
  private onScroll: () => void;
  private destroyed = false;

  constructor(
    readonly viewport: HTMLElement,
    private rowH: number,
    private create: () => HTMLElement,
    private render: (el: HTMLElement, item: T, index: number) => void,
  ) {
    viewport.classList.add("vlist");
    viewport.append(this.spacer, this.layer);
    this.onScroll = () => this.schedule();
    viewport.addEventListener("scroll", this.onScroll, { passive: true });
    this.ro = new ResizeObserver(() => {
      this.viewH = viewport.clientHeight;
      this.schedule();
    });
    this.ro.observe(viewport);
  }

  destroy() {
    if (this.destroyed) return;
    this.destroyed = true;
    this.ro.disconnect();
    this.viewport.removeEventListener("scroll", this.onScroll);
    if (this.raf) {
      cancelAnimationFrame(this.raf);
      this.raf = 0;
    }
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

  /** Scrolls so the appended range `[firstIdx, lastIdx]` is cleanly visible at the bottom. */
  scrollToRangeBottom(firstIdx: number, lastIdx: number) {
    const vh = this.viewport.clientHeight || this.viewH;
    this.viewport.scrollTop = computeRangeBottomScrollTop(firstIdx, lastIdx, this.rowH, vh);
    this.schedule();
  }

  pageSize() {
    return Math.max(1, Math.floor(this.viewport.clientHeight / this.rowH) - 1);
  }

  private schedule() {
    if (this.destroyed) return;
    if (!this.raf) {
      this.raf = requestAnimationFrame(() => {
        this.raf = 0;
        if (!this.destroyed) this.paint();
      });
    }
  }

  private paint() {
    const vh = this.viewH || this.viewport.clientHeight;
    const first = Math.max(0, Math.floor(this.viewport.scrollTop / this.rowH) - OVERSCAN);
    const want = Math.ceil(vh / this.rowH) + OVERSCAN * 2;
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

// ---------------------------------------------------------------------------- columns & projected rows

type ColKey = "artist" | "track_no" | "title" | "album" | "year" | "format" | "bpm" | "key" | "dr" | "rate" | "duration";

interface ProjectedRow {
  /** Projected identity: playlist `entry_id` inside playlists, `track.id` in Library, unique key in Recently Played. */
  key: string;
  trackId: string | null;
  track: Track | null;
  entry?: PlaylistEntry;
  ordinal?: number;
}

interface ColDef {
  key: ColKey;
  label: string;
  width: string;
  optional?: boolean;
  end?: boolean;
  sort?: (r: ProjectedRow) => string | number | null;
  text: (r: ProjectedRow) => string;
}

const formatOf = (t: Track) => {
  const bits = t.bit_depth ? `${t.bit_depth}/` : "";
  const rate = t.sample_rate ? `${+(t.sample_rate / 1000).toFixed(1)}` : "";
  return `${codecLabel(t.codec, t.path)} ${bits}${rate}`.trim();
};

const COLS: ColDef[] = [
  { key: "artist", label: "Artist", width: "minmax(130px, 1.3fr)", sort: (r) => r.track?.artist ?? "", text: (r) => r.track?.artist ?? "—" },
  {
    key: "track_no",
    label: "#",
    width: "42px",
    end: true,
    sort: (r) => r.track?.track_no ?? null,
    text: (r) => (r.track?.track_no ? String(r.track.track_no) : r.ordinal != null ? String(r.ordinal + 1) : ""),
  },
  {
    key: "title",
    label: "Title",
    width: "minmax(180px, 2.2fr)",
    sort: (r) => r.track?.title ?? r.entry?.display_name ?? "",
    text: (r) => r.track?.title ?? r.entry?.display_name ?? "(Missing file)",
  },
  {
    key: "album",
    label: "Album",
    width: "minmax(140px, 1.6fr)",
    sort: (r) => r.track?.album ?? "",
    text: (r) => (r.track ? r.track.album : r.entry?.resolution === "missing" ? "[Missing]" : ""),
  },
  { key: "year", label: "Date", width: "56px", end: true, sort: (r) => r.track?.year ?? null, text: (r) => (r.track?.year ? String(r.track.year) : "") },
  {
    key: "format",
    label: "Format",
    width: "96px",
    sort: (r) => (r.track ? formatOf(r.track) : ""),
    text: (r) => (r.track ? formatOf(r.track) : "MISSING"),
  },
  {
    key: "bpm",
    label: "BPM",
    width: "56px",
    end: true,
    optional: true,
    sort: (r) => r.track?.bpm ?? null,
    text: (r) => (r.track?.bpm ? r.track.bpm.toFixed(1) : ""),
  },
  {
    key: "key",
    label: "Key",
    width: "48px",
    optional: true,
    sort: (r) => r.track?.musical_key ?? null,
    text: (r) => r.track?.musical_key ?? "",
  },
  {
    key: "dr",
    label: "DR",
    width: "44px",
    end: true,
    optional: true,
    sort: (r) => r.track?.dr ?? null,
    text: (r) => (r.track?.dr != null ? `DR${Math.round(r.track.dr)}` : ""),
  },
  { key: "rate", label: "", width: "58px", text: () => "" },
  {
    key: "duration",
    label: "Length",
    width: "98px",
    end: true,
    sort: (r) => r.track?.duration_ms ?? null,
    text: (r) => (r.track ? fmtTime(r.track.duration_ms) : "—"),
  },
];

type FacetMode = "genre" | "scene" | "label";
type ArtistMode = "moniker" | "creator";
type AlbumMode = "all" | "gems";

const RECENT_PLAYLIST_ID = "__recent__";
const INCOMING_PLAYLIST_ID = "__incoming__";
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

interface ActiveDragState {
  pointerId: number;
  startX: number;
  startY: number;
  lastX: number;
  lastY: number;
  active: boolean;
  draggedRows: ProjectedRow[];
  canReorderSelf: boolean;
  sourcePlaylistId: string | null;
  sourcePlaylistRev: number;
  viewportRect: DOMRect;
  railTargets: { id: string; name: string; rect: DOMRect; el: HTMLElement }[];
  queueRect: DOMRect | null;
  hoverRailId: string | null;
  hoverQueueIndex: number | null;
  hoverSelfInsertIndex: number | null;
  scrollRaf: number;
  /** Element that holds pointer capture: the track list, or a browser column. */
  captureEl: HTMLElement;
  /** Dragged out of the browser: dropping on the track list adds to the open playlist. */
  fromBrowser: boolean;
  /** Browser drag only: picks the dragged row before the drag starts. */
  pickOnStart?: () => void;
}

export interface AppendPlaylistOutcome {
  name: string;
  inserted: number;
  skipped: number;
  failed?: boolean;
}

const albumKey = albumKeyOf;

/** Tracks copied with Ctrl+C / Ctrl+X, pasted with Ctrl+V into the open playlist. */
let trackClipboard: PlaylistItemInput[] = [];

function toPlaylistItemInput(r: ProjectedRow): PlaylistItemInput | null {
  if (r.entry?.locator) {
    return {
      locator: r.entry.locator,
      cue_locator: r.entry.cue_locator,
      track_id_hint: r.trackId,
    };
  }
  if (r.track?.path) {
    return {
      locator: r.track.path,
      cue_locator: r.track.cue_start_sample != null ? String(r.track.cue_start_sample) : null,
      track_id_hint: r.track.id,
    };
  }
  return null;
}

// ---------------------------------------------------------------------------- view

export class LibraryView {
  readonly el = h("section", "library", { "aria-label": "Library" });

  private playlists: PlaylistSummary[] = [];
  private playlistDetails = new Map<string, PlaylistDetail>();
  private playlistLoadRunner = createLatestRunner();
  private playlistMutationChains = new Map<string, Promise<unknown>>();
  private recentPlays: RecentPlayItem[] = [];
  private incomingFolders: string[] = [];
  private incomingTracks: Track[] = [];
  private incomingAlbumCount = 0;
  private incomingLoading = false;
  private incomingRunner = createLatestRunner();
  private smartCrates: SmartCrate[] = smartCratesStore.load().items;
  private activeCrateId: string | null = null;
  private playlistSel: string | null = null;
  private playlistsReady: Promise<void> = Promise.resolve();
  private facetMode: FacetMode = uiPrefs.load().facetMode;
  private artistMode: ArtistMode = uiPrefs.load().artistMode;
  private albumMode: AlbumMode = uiPrefs.load().albumMode;
  private facetSel: string | null = null;
  private artistSel: string | null = null;
  private albumSel: string | null = null;
  /** Rows the browser's picks select, always from the whole library (unordered; see browserTracks). */
  private browserPick: ProjectedRow[] = [];
  private browserOrdered: { rev: number; rows: ProjectedRow[] } | null = null;
  /** What each browser column was last listed for; a column keeps its scroll while this holds. */
  private cascadeScope: Record<"facet" | "artist" | "album", string> = { facet: "", artist: "", album: "" };
  private typeAhead = { facet: new TypeAhead(), artist: new TypeAhead(), album: new TypeAhead() };
  private bpmMin: number | null = null;
  private bpmMax: number | null = null;
  private camelotKey: string | null = null;
  private unplayedOnly = false;

  // Library sort (persisted) vs Playlist temporary sort (defaults to null = exact stored order).
  private librarySortKey: ColKey | null = (uiPrefs.load().sortKey as ColKey | null) ?? null;
  private librarySortDir: 1 | -1 = uiPrefs.load().sortDir === -1 ? -1 : 1;
  private playlistSortKey: ColKey | null = null;
  private playlistSortDir: 1 | -1 = 1;

  // Projected-key multi-select state
  private playingIndex = -1;
  private refreshPlayingIndex() {
    this.playingIndex = playingRowIndex(this.rows, store.nowPlayingId, store.queueEntryKeys[store.queueIndex]);
  }
  private rows: ProjectedRow[] = [];
  private keyToIndex = new Map<string, number>();
  private selectedKeys = new Set<string>();
  private anchorKey: string | null = null;
  private focusKey: string | null = null;
  private projectionRev = 0;

  private gemScore = new Map<string, number>();
  private scrollMemory = new ScrollMemory();
  private lastFilterSig = "";

  // Drag-and-drop state
  private drag: ActiveDragState | null = null;
  private suppressNextClick = false;
  private dragInsertLine = h("div", "drag-insert-line", { hidden: "" });
  private dragGhost = h("div", "drag-ghost", { hidden: "" });

  // Lifecycle & overlays
  private abortCtrl = new AbortController();
  private unsubs: (() => void)[] = [];
  private unbindSplitter?: () => void;
  private propertiesModal = new PropertiesModal();
  private taggerDialog = new TaggerDialog();

  private railList = h("ul", "rail-list", { role: "listbox", "aria-label": "Library, Smart Crates, and Playlists" });
  private incomingBar = h("div", "incoming-bar", { hidden: "" });
  private incomingEmpty = h("div", "incoming-empty", { hidden: "" });
  private coverCanvas = h("canvas", "rail-cover-canvas", { width: "232", height: "232", "aria-hidden": "true" });
  private coverMeta = h("div", "rail-cover-meta");
  private head = h("table", "lib-head");
  private headRow = h("tr");
  private viewport = h("div", "lib-viewport", {
    tabindex: "0",
    role: "grid",
    "aria-label": "Tracks",
    "aria-multiselectable": "true",
  });
  private status = h("div", "lib-status");
  private statusCount = h("span", "lib-status-count num-tabular");
  private statusChips = h("div", "lib-status-chips");
  private statusActions = h("div", "lib-status-actions");
  private saveCrateBtn = h("button", "status-save-crate", { type: "button", title: "Save active filter as a pinned Smart Crate" });
  private cratePopover = h("div", "crate-popover", { role: "dialog", "aria-label": "Save Smart Crate", hidden: "" });
  private cratePopoverTrigger: HTMLElement | null = null;
  private menu = h("div", "ctxmenu", { role: "menu", hidden: "" });
  private submenu = h("div", "ctxmenu ctx-submenu", { role: "menu", hidden: "" });
  private menuRestoreFocus: FocusTarget = null;
  private table: VirtualList<ProjectedRow>;
  private facetList!: VirtualList<CascadeItem>;
  private artistList!: VirtualList<CascadeItem>;
  private albumList!: VirtualList<CascadeItem>;
  private cascadeHeads: Record<string, HTMLElement> = {};
  private drawer: LibraryDrawer;
  private drawerSplitter: HTMLElement;
  private onDrawerOpenChange?: (open: boolean) => void;
  private onShowInGalaxy?: (trackId: string) => void;
  private onMoveToLibrary?: (sources: string[]) => void;

  private lastFollowedId: string | null = null;
  private lastPosSec = -1;

  constructor(opts?: {
    onDrawerOpenChange?: (open: boolean) => void;
    onShowInGalaxy?: (trackId: string) => void;
    onMoveToLibrary?: (sources: string[]) => void;
  }) {
    this.onDrawerOpenChange = opts?.onDrawerOpenChange;
    this.onShowInGalaxy = opts?.onShowInGalaxy;
    this.onMoveToLibrary = opts?.onMoveToLibrary;
    const prefs = uiPrefs.load();
    const initDrawerW = Math.max(248, Math.min(460, Math.round(prefs.drawerWidth || 312)));
    this.el.style.setProperty("--drawer-w", `${initDrawerW}px`);

    // Rail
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
    this.saveCrateBtn.addEventListener("click", () => this.openCratePopover(this.saveCrateBtn), { signal: this.abortCtrl.signal });
    this.statusActions.append(this.saveCrateBtn);
    this.status.append(statusLeft, this.statusActions);
    tableWrap.append(this.incomingBar, this.incomingEmpty, this.head, this.viewport, this.status);

    this.table = new VirtualList<ProjectedRow>(
      this.viewport,
      store.rowHeight,
      () => this.createRow(),
      (el, r, i) => this.renderRow(el, r, i),
    );
    this.viewport.append(this.dragInsertLine);
    this.viewport.addEventListener(
      "scroll",
      () => {
        if (this.lastFilterSig) {
          this.scrollMemory.save(this.lastFilterSig, this.viewport.scrollTop, this.focusKey);
        }
      },
      { passive: true, signal: this.abortCtrl.signal },
    );

    const main = h("div", "lib-main");
    const divider = h("div", "filter-splitter", {
      role: "separator", tabindex: "0", "aria-orientation": "horizontal",
      "aria-label": "Resize filters and track list", title: "Drag to resize filters and tracks",
    });
    const resizeFilters = (height: number) => {
      main.style.setProperty("--filter-height", `${Math.min(main.clientHeight * 0.65, Math.max(48, height))}px`);
    };
    divider.addEventListener("pointerdown", (e) => {
      if (e.button === 0) divider.setPointerCapture(e.pointerId);
    });
    divider.addEventListener("pointermove", (e) => {
      if (divider.hasPointerCapture(e.pointerId)) resizeFilters(e.clientY - main.getBoundingClientRect().top);
    });
    divider.addEventListener("keydown", (e) => {
      if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
      e.preventDefault();
      resizeFilters(cascade.offsetHeight + (e.key === "ArrowUp" ? -16 : 16));
    });
    main.append(cascade, divider, tableWrap);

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
    this.unbindSplitter = bindPointerScrub(this.drawerSplitter, {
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
    document.body.append(this.menu, this.submenu, this.cratePopover, this.dragGhost);

    this.renderHeader();
    this.renderCascadeHeads();
    this.bindTableEvents();
    this.bindDragEvents();
    this.bindMenu();

    this.unsubs.push(
      store.sub("tracks", () => {
        this.renderRail();
        this.recompute();
        if (this.isInPlaylist() && this.playlistSel) {
          void this.loadPlaylistDetail(this.playlistSel, true);
        }
      }),
      store.sub("incoming", () => {
        void this.loadIncoming(true);
      }),
      store.sub("config", () => {
        void this.loadIncoming(false);
      }),
      store.sub("tracks-meta", () => {
        void this.loadRecentPlays();
        if (this.albumMode === "gems" || this.unplayedOnly) this.recompute(true);
        else this.table.invalidate();
      }),
      store.sub("queue", () => { this.refreshPlayingIndex(); this.table.invalidate(); }),
      store.sub("nowplaying", () => {
        this.refreshPlayingIndex();
        const pid = store.nowPlayingId ?? null;
        if (pid) void this.loadRecentPlays();
        if (store.followPlaying && pid && pid !== this.lastFollowedId) {
          this.lastFollowedId = pid;
          this.snapToTrackInView(pid, false);
        }
        this.lastPosSec = -1;
        this.table.invalidate();
        this.paintCover();
      }),
      store.sub("omakase-jump", () => {
        const pid = store.nowPlayingId;
        if (!pid) return;
        this.lastFollowedId = pid;
        if (!store.followPlaying) return;
        if (this.snapToTrackInView(pid)) return;
        // Surprise Me (library scope) picked a track outside the current playlist/filter:
        // return to Library so the user sees the track that just started playing.
        if (store.omakase?.scope === "library") {
          this.activeCrateId = null;
          this.playlistSel = null;
          this.playlistSortKey = null;
          this.playlistSortDir = 1;
          this.facetSel = this.artistSel = this.albumSel = null;
          this.bpmMin = this.bpmMax = null;
          this.camelotKey = null;
          this.unplayedOnly = false;
          this.renderHeader();
          this.renderRail();
          this.recompute(false);
          this.snapToTrackInView(pid, true);
        }
      }),
      store.sub("density", () => {
        this.table.setRowHeight(store.rowHeight);
      }),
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
      }),
      store.sub("optional-cols", () => {
        this.renderHeader();
        this.table.rebuild();
      }),
    );

    this.playlistsReady = this.loadPlaylists();
    void this.loadRecentPlays();
    void this.loadIncoming(false);
  }

  mount(host: HTMLElement) {
    host.append(this.el);
    this.recompute();
  }

  /** Explicit lifecycle teardown (P2-1): aborts global listeners, observers, rAFs, overlays, and drawer. */
  destroy() {
    this.cancelDrag();
    this.closeMenu(false);
    this.closeCratePopover(false);
    this.propertiesModal.destroy();
    this.taggerDialog.close(false);
    this.playlistLoadRunner.cancelAll();
    this.abortCtrl.abort();
    this.unbindSplitter?.();
    for (const u of this.unsubs) u();
    this.unsubs = [];
    this.table.destroy();
    this.facetList.destroy();
    this.artistList.destroy();
    this.albumList.destroy();
    this.drawer.destroy();
    this.menu.remove();
    this.submenu.remove();
    this.cratePopover.remove();
    this.dragGhost.remove();
    this.el.remove();
  }

  // -------------------------------------------------------------- helpers

  private isInPlaylist(): boolean {
    return (
      this.playlistSel !== null &&
      this.playlistSel !== RECENT_PLAYLIST_ID &&
      this.playlistSel !== INCOMING_PLAYLIST_ID
    );
  }

  /** Reloads playlist list + active playlist detail (e.g. after Move Files relinks locators). */
  refreshPlaylists(): void {
    void this.loadPlaylists();
    if (this.isInPlaylist() && this.playlistSel) {
      void this.loadPlaylistDetail(this.playlistSel, true);
    }
  }

  private activePlaylistSummary(): PlaylistSummary | null {
    if (!this.isInPlaylist()) return null;
    return this.playlists.find((p) => p.id === this.playlistSel) ?? null;
  }

  private activeSortKey(): ColKey | null {
    return this.isInPlaylist() ? this.playlistSortKey : this.librarySortKey;
  }

  private activeSortDir(): 1 | -1 {
    return this.isInPlaylist() ? this.playlistSortDir : this.librarySortDir;
  }

  /**
   * The browser (Genre → Artist → Album) filters the track list only when it shows the Library or
   * a Smart Crate. With a playlist, Recently Played or Incoming open, browsing never touches the
   * list: the picks become tracks to add (Enter, right-click, Ctrl+C, drag).
   */
  private cascadeFiltersMain(): boolean {
    return this.playlistSel === null || this.activeCrateId !== null;
  }

  private hasBrowserPick(): boolean {
    return this.facetSel !== null || this.artistSel !== null || this.albumSel !== null || this.albumMode === "gems";
  }

  /**
   * Navigating away from a Smart Crate (inspector pill, Ctrl+K artist/album): drop the crate and
   * the BPM / key / unplayed rules it brought, so they don't linger on the list underneath.
   */
  private leaveCrate() {
    if (this.activeCrateId === null) return;
    this.activeCrateId = null;
    this.bpmMin = this.bpmMax = null;
    this.camelotKey = null;
    this.unplayedOnly = false;
  }

  /** The browser's picked tracks in album order (artist, album, track #); empty with no pick. */
  private browserTracks(): ProjectedRow[] {
    if (!this.hasBrowserPick()) return [];
    if (this.browserOrdered?.rev !== this.projectionRev) {
      const byKey = new Map(this.browserPick.map((r) => [r.key, r]));
      const keep = this.albumMode === "gems" && this.albumSel == null; // gems keep their ranking
      const keys = keep ? this.browserPick.map((r) => r.key) : explorerOrder([...byKey.keys()], (id) => store.byId.get(id));
      this.browserOrdered = { rev: this.projectionRev, rows: keys.map((k) => byKey.get(k)!).filter(Boolean) };
    }
    return this.browserOrdered.rows;
  }

  private isPlaylistFilteredOrSorted(): boolean {
    const picks = this.cascadeFiltersMain() && this.hasBrowserPick();
    return (
      this.playlistSortKey !== null ||
      picks ||
      this.bpmMin !== null ||
      this.bpmMax !== null ||
      this.camelotKey !== null ||
      this.unplayedOnly
    );
  }

  private canReorderInTable(): boolean {
    const pl = this.activePlaylistSummary();
    return !!pl && pl.capabilities.can_reorder && !this.isPlaylistFilteredOrSorted();
  }

  private focusedRow(): ProjectedRow | null {
    if (!this.focusKey) return null;
    const idx = this.keyToIndex.get(this.focusKey);
    return idx != null ? this.rows[idx] ?? null : null;
  }

  private selectedRowsInProjectedOrder(): ProjectedRow[] {
    if (!this.selectedKeys.size) return [];
    return this.rows.filter((r) => this.selectedKeys.has(r.key));
  }

  private restoreTableFocus(key: string | null) {
    if (this.el.closest("[hidden]")) return;
    if (key && this.keyToIndex.has(key)) {
      this.focusKey = key;
      const idx = this.keyToIndex.get(key)!;
      this.table.scrollToIndex(idx);
      this.table.invalidate();
    }
    this.viewport.focus({ preventScroll: true });
  }

  // -------------------------------------------------------------- columns / header

  private visibleCols(): ColDef[] {
    return COLS.filter((c) => !c.optional || store.optionalCols);
  }

  private renderHeader() {
    const cols = this.visibleCols();
    const sKey = this.activeSortKey();
    const sDir = this.activeSortDir();
    this.el.style.setProperty("--lib-cols", cols.map((c) => c.width).join(" "));
    this.headRow.textContent = "";
    for (const c of cols) {
      const th = h("th", c.end ? "end" : "", { scope: "col" });
      th.setAttribute("aria-sort", sKey === c.key ? (sDir === 1 ? "ascending" : "descending") : "none");
      if (c.sort) {
        const b = h("button", "th-btn", { type: "button" });
        b.innerHTML = `<span>${c.label}</span><span class="sort-ind" aria-hidden="true">${
          sKey === c.key ? (sDir === 1 ? "▲" : "▼") : ""
        }</span>`;
        b.addEventListener("click", () => this.toggleSort(c.key));
        th.append(b);
      } else {
        th.innerHTML = `<span class="visually-hidden">Rating</span>`;
      }
      this.headRow.append(th);
    }
  }

  private toggleSort(key: ColKey) {
    if (this.isInPlaylist()) {
      if (this.playlistSortKey === key) {
        if (this.playlistSortDir === 1) this.playlistSortDir = -1;
        else {
          this.playlistSortKey = null;
          this.playlistSortDir = 1;
        }
      } else {
        this.playlistSortKey = key;
        this.playlistSortDir = 1;
      }
    } else {
      if (this.librarySortKey === key) {
        if (this.librarySortDir === 1) this.librarySortDir = -1;
        else {
          this.librarySortKey = null;
          this.librarySortDir = 1;
        }
      } else {
        this.librarySortKey = key;
        this.librarySortDir = 1;
      }
      uiPrefs.save({ sortKey: this.librarySortKey, sortDir: this.librarySortDir });
    }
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

  private renderRow(el: HTMLElement, r: ProjectedRow, i: number) {
    const cols = this.visibleCols();
    const cells = el.children;
    const t = r.track;
    const playing = !!t && i === this.playingIndex;
    const selected = this.selectedKeys.has(r.key);
    const focused = r.key === this.focusKey;
    const missing = !t || r.entry?.resolution === "missing";

    el.classList.toggle("odd", i % 2 === 1);
    el.classList.toggle("selected", selected);
    el.classList.toggle("is-focused", focused);
    el.classList.toggle("is-playing", playing);
    el.classList.toggle("is-missing", missing);
    el.setAttribute("aria-selected", selected ? "true" : "false");

    for (let c = 0; c < cols.length; c++) {
      const cell = cells[c] as HTMLElement;
      if (cols[c].key === "rate") {
        const canRate = !!t && !t.id.startsWith("ext:");
        const up = canRate && t.rating != null && t.rating >= 4.5;
        const down = canRate && t.rating != null && t.rating <= 0.5;
        const wrap = cell.firstElementChild as HTMLElement | null;
        if (!wrap) {
          cell.innerHTML = `<div class="row-rate-cell"><button type="button" class="row-thumb" data-rate="5" aria-label="Like"></button><button type="button" class="row-thumb" data-rate="0.5" aria-label="Dislike"></button></div>`;
          cell.querySelectorAll<HTMLButtonElement>(".row-thumb").forEach((btn) => {
            btn.addEventListener("click", (e) => {
              e.stopPropagation();
              const rowEl = btn.closest<HTMLElement>(".row");
              const row = rowEl ? this.rows[Number(rowEl.dataset.index)] : null;
              const tr = row?.track;
              if (!tr || tr.id.startsWith("ext:")) return;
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
        box.hidden = !canRate;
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
          const txt = cols[c].text(r);
          if (cell.dataset.playing === "1") {
            cell.dataset.playing = "0";
            cell.textContent = txt;
          } else if (cell.textContent !== txt) {
            cell.textContent = txt;
          }
        }
      } else if (cols[c].key === "duration") {
        const txt = playing && t ? `${fmtTime(store.positionMs)} / ${fmtTime(t.duration_ms)}` : cols[c].text(r);
        if (cell.textContent !== txt) cell.textContent = txt;
      } else {
        const txt = cols[c].text(r);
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
    const sig = this.abortCtrl.signal;
    const itemAt = (e: Event) => {
      const r = (e.target as HTMLElement).closest<HTMLElement>(".c-row");
      return r ? list.items[Number(r.dataset.index)] : undefined;
    };
    vp.addEventListener(
      "click",
      (e) => {
        if (this.suppressNextClick) {
          this.suppressNextClick = false;
          return;
        }
        const item = itemAt(e);
        if (item) onPick(item.key);
      },
      { signal: sig },
    );
    vp.addEventListener(
      "pointerdown",
      (e) => {
        const item = itemAt(e);
        if (!item || (item.key === null && !this.hasBrowserPick())) return;
        this.beginBrowserDrag(e, vp, () => {
          if (this.selOf(id) !== item.key) onPick(item.key);
        });
      },
      { signal: sig },
    );
    this.bindDragTarget(vp);
    vp.addEventListener(
      "dblclick",
      (e) => {
        if (!itemAt(e)) return;
        e.preventDefault();
        window.getSelection()?.removeAllRanges();
        this.activateBrowser();
      },
      { signal: sig },
    );
    vp.addEventListener(
      "contextmenu",
      (e) => {
        const item = itemAt(e);
        if (!item) return;
        e.preventDefault();
        if (this.selOf(id) !== item.key) onPick(item.key);
        this.openBrowserMenu(e.clientX, e.clientY, vp);
      },
      { signal: sig },
    );
    vp.addEventListener(
      "keydown",
      (e) => {
        if (this.drag?.active) {
          if (e.key !== "Escape") e.preventDefault(); // no re-picking mid-drag; Escape cancels it
          return;
        }
        const ctrl = e.ctrlKey || e.metaKey;
        if (ctrl && !e.altKey && e.key.toLowerCase() === "c") {
          e.preventDefault();
          this.copyRows(this.browserTracks(), "browser");
          return;
        }
        if (ctrl && !e.altKey && e.key.toLowerCase() === "v") {
          e.preventDefault();
          void this.pasteClipboard([]);
          return;
        }
        const cur = list.items.findIndex((it) => it.key === this.selOf(id));
        const last = list.items.length - 1;
        let nextIdx = cur;
        switch (e.key) {
          case "ArrowDown": nextIdx = Math.min(last, cur + 1); break;
          case "ArrowUp": nextIdx = Math.max(0, cur - 1); break;
          case "PageDown": nextIdx = Math.min(last, Math.max(0, cur) + list.pageSize()); break;
          case "PageUp": nextIdx = Math.max(0, cur - list.pageSize()); break;
          case "Home": nextIdx = 0; break;
          case "End": nextIdx = last; break;
          case "Enter":
            e.preventDefault();
            this.activateBrowser();
            return;
          case "ContextMenu": {
            e.preventDefault();
            const r = vp.getBoundingClientRect();
            this.openBrowserMenu(r.left + 40, r.top + (Math.max(0, cur) * CASCADE_ROW_H - vp.scrollTop) + CASCADE_ROW_H, vp);
            return;
          }
          default: {
            // Type-to-jump: letters/digits typed quickly narrow to the first matching row.
            if (ctrl || e.altKey || e.key.length !== 1 || e.key === " ") return;
            const q = this.typeAhead[id].push(e.key, performance.now());
            const hit = typeaheadTarget(list.items.map((it) => it.label), q, cur);
            e.preventDefault();
            if (hit < 0) return;
            nextIdx = hit;
          }
        }
        e.preventDefault();
        const it = list.items[nextIdx];
        if (it && nextIdx !== cur) {
          onPick(it.key);
          list.scrollToIndex(nextIdx, e.key.length === 1);
        }
      },
      { signal: sig },
    );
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

  private groupRows(src: ProjectedRow[], keysOf: (t: Track) => string[], allLabel: string): CascadeItem[] {
    const m = new Map<string, number>();
    for (const r of src) {
      if (!r.track) continue;
      for (const k of keysOf(r.track)) {
        m.set(k, (m.get(k) ?? 0) + 1);
      }
    }
    const items = [...m.entries()].map(([k, n]) => ({ key: k, label: k, count: n }));
    items.sort((a, b) => collator.compare(a.label, b.label));
    return [{ key: null, label: allLabel, count: src.length }, ...items];
  }

  // -------------------------------------------------------------- pipeline

  /** Identifies what the track list shows (browser picks count only while they filter it). */
  private filterSig(): string {
    const picks = this.cascadeFiltersMain();
    return [
      this.playlistSel ?? "",
      this.activeCrateId ?? "",
      picks ? this.facetMode : "",
      picks ? this.artistMode : "",
      picks ? this.albumMode : "",
      picks ? this.facetSel ?? "" : "",
      picks ? this.artistSel ?? "" : "",
      picks ? this.albumSel ?? "" : "",
      this.bpmMin ?? "",
      this.bpmMax ?? "",
      this.camelotKey ?? "",
      this.unplayedOnly ? "1" : "0",
      this.activeSortKey() ?? "",
      this.activeSortDir(),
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
    let base: Track[] = store.tracks;
    if (crate.playlistId === RECENT_PLAYLIST_ID) {
      base = this.recentPlays.map((r) => store.byId.get(r.track_id)).filter((t): t is Track => !!t);
    } else if (crate.playlistId) {
      const detail = this.playlistDetails.get(crate.playlistId);
      if (detail) {
        base = detail.entries.map((e) => (e.track_id ? store.byId.get(e.track_id) : undefined)).filter((t): t is Track => !!t);
      } else {
        const sum = this.playlists.find((p) => p.id === crate.playlistId);
        return sum?.item_count ?? 0;
      }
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
    if (this.drag) this.cancelDrag();
    if (this.lastFilterSig) {
      this.scrollMemory.save(this.lastFilterSig, this.viewport.scrollTop, this.focusKey);
    }

    const all = store.tracks;
    // The browser always lists the whole library; `source` is what the rail opened (null = Library).
    const base: ProjectedRow[] = all.map((t) => ({ key: t.id, trackId: t.id, track: t }));
    let source: ProjectedRow[] | null = null;
    if (this.playlistSel === RECENT_PLAYLIST_ID) {
      const recent: ProjectedRow[] = [];
      source = recent;
      for (let i = 0; i < this.recentPlays.length; i++) {
        const rp = this.recentPlays[i];
        const t = store.byId.get(rp.track_id);
        if (t) recent.push({ key: `recent:${i}:${t.id}`, trackId: t.id, track: t, ordinal: i });
      }
    } else if (this.playlistSel === INCOMING_PLAYLIST_ID) {
      source = this.incomingTracks.map((t, i) => ({
        key: `incoming:${t.id}`,
        trackId: t.id,
        track: t,
        ordinal: i,
      }));
    } else if (this.playlistSel) {
      const detail = this.playlistDetails.get(this.playlistSel);
      if (detail) {
        source = detail.entries.map((entry) => ({
          key: entry.entry_id,
          trackId: entry.track_id,
          track: entry.track_id ? store.byId.get(entry.track_id) ?? null : null,
          entry,
          ordinal: entry.ordinal,
        }));
      } else {
        source = [];
      }
    }

    // Column 1: Genre | Scene | Label
    const facetItems = this.groupRows(base, (t) => this.facetsOf(t), `All ${this.facetMode}s`);
    if (this.facetSel != null && !facetItems.some((i) => i.key === this.facetSel)) this.facetSel = null;
    const f1 = this.facetSel == null ? base : base.filter((r) => r.track && this.facetsOf(r.track).includes(this.facetSel!));

    // Column 2: Artist (Moniker | Creator)
    const artistItems = this.groupRows(f1, (t) => this.artistsOf(t), "All artists");
    if (this.artistSel != null && !artistItems.some((i) => i.key === this.artistSel)) this.artistSel = null;
    const f2 = this.artistSel == null ? f1 : f1.filter((r) => r.track && this.artistsOf(r.track).includes(this.artistSel!));

    // Column 3: Album (All | Unheard Gems)
    const albums = new Map<string, { label: string; sub: string; rows: ProjectedRow[] }>();
    for (const r of f2) {
      if (!r.track) continue;
      const k = albumKey(r.track);
      let a = albums.get(k);
      if (!a) albums.set(k, (a = { label: r.track.album || "—", sub: r.track.album_artist ?? r.track.artist, rows: [] }));
      a.rows.push(r);
    }
    let albumEntries = [...albums.entries()];
    this.gemScore.clear();
    if (this.albumMode === "gems") {
      albumEntries = albumEntries.filter(([, a]) => a.rows.every((r) => (r.track?.play_count ?? 0) === 0));
      for (const [k, a] of albumEntries) {
        const priors = a.rows.map((r) => r.track?.taste_prior ?? 0);
        this.gemScore.set(k, priors.reduce((s, p) => s + p, 0) / Math.max(1, priors.length));
      }
      albumEntries.sort((x, y) => (this.gemScore.get(y[0]) ?? 0) - (this.gemScore.get(x[0]) ?? 0));
    } else {
      albumEntries.sort((x, y) => collator.compare(x[1].label, y[1].label));
    }
    const albumItems: CascadeItem[] = [
      { key: null, label: this.albumMode === "gems" ? "All unheard gems" : "All albums", count: albumEntries.reduce((s, [, a]) => s + a.rows.length, 0) },
      ...albumEntries.map(([k, a]) => ({
        key: k,
        label: a.label,
        sub: this.albumMode === "gems" ? `${a.sub} · ${(5 * (this.gemScore.get(k) ?? 0)).toFixed(1)}★ prior` : a.sub,
        count: a.rows.length,
      })),
    ];
    if (this.albumSel != null && !albums.has(this.albumSel)) this.albumSel = null;
    let f3: ProjectedRow[];
    if (this.albumSel != null) f3 = albums.get(this.albumSel)!.rows;
    else if (this.albumMode === "gems") f3 = albumEntries.flatMap(([, a]) => a.rows);
    else f3 = f2;
    this.browserPick = f3;

    if (source !== null) {
      if (this.activeCrateId !== null && this.hasBrowserPick()) {
        // A Smart Crate pinned inside a playlist keeps filtering that playlist by its picks,
        // tested on each row's own tags so external (ext:) items count too.
        const gemKeys = this.albumMode === "gems" && this.albumSel == null ? new Set(albumEntries.map(([k]) => k)) : null;
        f3 = source.filter((r) => {
          const t = r.track;
          if (!t) return false;
          if (this.facetSel != null && !this.facetsOf(t).includes(this.facetSel)) return false;
          if (this.artistSel != null && !this.artistsOf(t).includes(this.artistSel)) return false;
          if (this.albumSel != null && albumKey(t) !== this.albumSel) return false;
          if (gemKeys && !(gemKeys.has(albumKey(t)) || (t.id.startsWith("ext:") && t.play_count === 0))) return false;
          return true;
        });
      } else {
        f3 = source;
      }
    }

    if (this.bpmMin != null || this.bpmMax != null || this.camelotKey || this.unplayedOnly) {
      const rules = {
        bpmMin: this.bpmMin,
        bpmMax: this.bpmMax,
        camelotKey: this.camelotKey,
        unplayedOnly: this.unplayedOnly,
      };
      f3 = f3.filter((r) => r.track && this.matchesExtraRules(r.track, rules));
    }

    this.rows = this.sortRows(f3);
    this.refreshPlayingIndex();
    this.projectionRev += 1;
    this.keyToIndex.clear();
    for (let i = 0; i < this.rows.length; i++) {
      this.keyToIndex.set(this.rows[i].key, i);
    }

    // Intersect selection with current projection so destructive actions never hit hidden rows.
    for (const k of [...this.selectedKeys]) {
      if (!this.keyToIndex.has(k)) this.selectedKeys.delete(k);
    }
    if (this.anchorKey && !this.keyToIndex.has(this.anchorKey)) this.anchorKey = null;
    if (this.focusKey && !this.keyToIndex.has(this.focusKey)) {
      this.focusKey = this.selectedKeys.size ? [...this.selectedKeys][0] : null;
    }

    store.visibleIds = this.rows.map((r) => r.trackId).filter((id): id is string => !!id);

    const filterParts: string[] = [];
    if (this.playlistSel === RECENT_PLAYLIST_ID) {
      filterParts.push("Recently Played");
    } else if (this.playlistSel === INCOMING_PLAYLIST_ID) {
      filterParts.push("Incoming");
    } else if (this.playlistSel) {
      const pl = this.activePlaylistSummary();
      if (pl) filterParts.push(pl.name);
    }
    if (this.cascadeFiltersMain()) {
      if (this.facetSel) filterParts.push(this.facetSel);
      if (this.artistSel) filterParts.push(this.artistSel);
      if (this.albumSel) filterParts.push(albums.get(this.albumSel)?.label ?? this.albumSel);
      else if (this.albumMode === "gems") filterParts.push("Unheard Gems");
    }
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

    // Each browser column keeps its scroll unless what it lists changed (a pick upstream of it);
    // then it shows its picked row, or the top.
    const scope = {
      facet: this.facetMode,
      artist: `${this.facetMode}|${this.facetSel ?? ""}|${this.artistMode}`,
      album: `${this.facetMode}|${this.facetSel ?? ""}|${this.artistMode}|${this.artistSel ?? ""}|${this.albumMode}`,
    };
    const fillCol = (id: "facet" | "artist" | "album", list: VirtualList<CascadeItem>, items: CascadeItem[]) => {
      const same = keepScroll || scope[id] === this.cascadeScope[id];
      list.setItems(items, same);
      this.cascadeScope[id] = scope[id];
      if (!same) {
        const sel = this.selOf(id);
        const idx = sel == null ? -1 : items.findIndex((it) => it.key === sel);
        if (idx > 0) list.scrollToIndex(idx, true);
      }
    };
    fillCol("facet", this.facetList, facetItems);
    fillCol("artist", this.artistList, artistItems);
    fillCol("album", this.albumList, albumItems);

    const nextSig = this.filterSig();
    // Browsing beside a playlist leaves the list as it is: same rows, same scroll.
    if (nextSig === this.lastFilterSig && !this.cascadeFiltersMain()) keepScroll = true;
    const saved = !keepScroll && nextSig !== this.lastFilterSig ? this.scrollMemory.restore(nextSig) : undefined;
    this.lastFilterSig = nextSig;
    if (saved) {
      if (saved.selectedId && this.keyToIndex.has(saved.selectedId) && !this.selectedKeys.size) {
        this.selectedKeys.add(saved.selectedId);
        this.anchorKey = saved.selectedId;
        this.focusKey = saved.selectedId;
      }
      this.table.setItems(this.rows, true);
      this.viewport.scrollTop = saved.scrollTop;
    } else {
      this.table.setItems(this.rows, keepScroll);
    }

    this.updateStatusBar();
    this.renderIncomingBar();
    this.paintCover();
  }

  private updateStatusBar() {
    const allCount = store.tracks.length;
    const pl = this.activePlaylistSummary();
    const selN = this.selectedKeys.size;
    const selSuffix = selN > 1 ? ` · ${selN.toLocaleString()} selected` : "";
    if (this.playlistSel === INCOMING_PLAYLIST_ID) {
      this.statusCount.textContent = `${this.rows.length.toLocaleString()} of ${this.incomingTracks.length.toLocaleString()} in Incoming${selSuffix}`;
      this.renderIncomingBar();
    } else if (pl) {
      const missingPart = pl.unresolved_count > 0 ? ` · ${pl.unresolved_count} missing` : "";
      const srcPart =
        pl.source_status === "source_changed"
          ? " · source changed"
          : pl.source_status === "source_missing"
            ? " · source missing"
            : "";
      this.statusCount.textContent = `${this.rows.length.toLocaleString()} of ${pl.item_count.toLocaleString()} in "${pl.name}"${missingPart}${srcPart}${selSuffix}`;
    } else {
      this.statusCount.textContent = `${this.rows.length.toLocaleString()} of ${allCount.toLocaleString()} tracks${selSuffix}`;
    }
    this.renderStatusChips();
  }

  private renderStatusChips() {
    this.statusChips.textContent = "";
    const addChip = (label: string, onClear: () => void, cls = "status-rule-chip") => {
      const b = h("button", cls, { type: "button", title: label });
      b.textContent = label;
      b.addEventListener("click", onClear);
      this.statusChips.append(b);
    };

    // Browsing beside a playlist: say what the browser holds and offer the one-click add.
    if (!this.cascadeFiltersMain() && this.hasBrowserPick()) {
      const n = this.browserPick.length;
      const pl = this.activePlaylistSummary();
      const what = `${n.toLocaleString()} track${n === 1 ? "" : "s"} in browser`;
      if (pl?.capabilities.can_append && n > 0) {
        addChip(`${what} · Add to "${pl.name}" (Enter)`, () => this.activateBrowser(), "status-rule-chip status-browser-add");
      } else {
        addChip(`${what} · Clear ×`, () => {
          this.facetSel = this.artistSel = this.albumSel = null;
          this.recompute();
        });
      }
    }

    // P1-3: 1-click Reset to stored playlist order (+ optional Save Order) when temporarily sorted inside a playlist.
    if (this.isInPlaylist() && this.playlistSortKey !== null) {
      const colLabel = COLS.find((c) => c.key === this.playlistSortKey)?.label ?? this.playlistSortKey;
      addChip(
        `Sorted by ${colLabel} ${this.playlistSortDir === 1 ? "▲" : "▼"} · Reset to playlist order`,
        () => {
          this.playlistSortKey = null;
          this.playlistSortDir = 1;
          this.renderHeader();
          this.recompute(true);
        },
        "status-rule-chip status-sort-reset",
      );
      if (!(this.cascadeFiltersMain() && this.hasBrowserPick()) && !this.bpmMin && !this.bpmMax && !this.camelotKey && !this.unplayedOnly) {
        addChip(
          "Save as playlist order",
          () => void this.commitPermanentSort(),
          "status-rule-chip status-sort-save",
        );
      }
    }

    if (this.bpmMin != null || this.bpmMax != null) {
      const bpmLabel =
        this.bpmMin != null && this.bpmMax != null
          ? `${this.bpmMin}–${this.bpmMax} BPM ×`
          : this.bpmMin != null
            ? `≥${this.bpmMin} BPM ×`
            : `≤${this.bpmMax} BPM ×`;
      addChip(bpmLabel, () => {
        this.activeCrateId = null;
        this.bpmMin = null;
        this.bpmMax = null;
        this.renderRail();
        this.recompute();
      });
    }
    if (this.camelotKey) {
      addChip(`Key ${this.camelotKey.toUpperCase()} ×`, () => {
        this.activeCrateId = null;
        this.camelotKey = null;
        this.renderRail();
        this.recompute();
      });
    }
    if (this.unplayedOnly) {
      addChip("Unplayed ×", () => {
        this.activeCrateId = null;
        this.unplayedOnly = false;
        this.renderRail();
        this.recompute();
      });
    }
  }

  private sortRows(src: ProjectedRow[]): ProjectedRow[] {
    const natural = (a: ProjectedRow, b: ProjectedRow) => {
      const ta = a.track;
      const tb = b.track;
      if (!ta && !tb) return (a.ordinal ?? 0) - (b.ordinal ?? 0);
      if (!ta) return 1;
      if (!tb) return -1;
      return (
        collator.compare(ta.album_artist ?? ta.artist, tb.album_artist ?? tb.artist) ||
        collator.compare(ta.album, tb.album) ||
        (ta.track_no ?? 0) - (tb.track_no ?? 0) ||
        collator.compare(ta.title, tb.title)
      );
    };

    const sKey = this.activeSortKey();
    const col = COLS.find((c) => c.key === sKey);
    if (!col?.sort) {
      // P1-3: Preserve exact stored playlist order by default (and reverse-chronological order in Recently Played / natural folder order in Incoming).
      if (this.isInPlaylist() || this.playlistSel === RECENT_PLAYLIST_ID || this.playlistSel === INCOMING_PLAYLIST_ID) return src.slice();
      if (this.albumMode === "gems" && this.albumSel == null) return src.slice();
      return src.slice().sort(natural);
    }
    const getter = col.sort;
    const dir = this.activeSortDir();
    const keyed = src.map((r, i) => ({ r, k: getter(r), i }));
    keyed.sort((a, b) => {
      const ka = a.k;
      const kb = b.k;
      if (ka == null || ka === "") return kb == null || kb === "" ? a.i - b.i : 1;
      if (kb == null || kb === "") return -1;
      const c = typeof ka === "number" && typeof kb === "number" ? ka - kb : collator.compare(String(ka), String(kb));
      return c * dir || (this.isInPlaylist() ? a.i - b.i : natural(a.r, b.r));
    });
    return keyed.map((x) => x.r);
  }

  private playProjectedFrom(rowIndex: number) {
    const playableIds: string[] = [];
    let targetPlayableIdx = -1;
    for (let i = 0; i < this.rows.length; i++) {
      const id = this.rows[i].trackId;
      if (!id) continue;
      if (i === rowIndex) targetPlayableIdx = playableIds.length;
      playableIds.push(id);
    }
    if (!playableIds.length) {
      toast("No playable tracks in this view", "error");
      return;
    }
    if (targetPlayableIdx < 0) {
      const r = this.rows[rowIndex];
      if (r && !r.trackId) {
        toast(`Track is missing on disk: ${r.entry?.display_name ?? ""}`, "error");
        return;
      }
      targetPlayableIdx = 0;
    }
    void playFrom(
      playableIds,
      targetPlayableIdx,
      this.rows.filter(r => r.trackId).map(r => r.key),
      this.currentSessionSource(),
    );
  }

  /**
   * Clears filters/selection and points the rail at `id` (Library = null). A rail click keeps the
   * browser's picks (`keepBrowser`): the browser is its own panel, so switching what the track
   * list shows never loses your place in it.
   */
  private resetForRailSource(id: string | null, keepBrowser = false) {
    this.activeCrateId = null;
    this.playlistSel = id;
    this.playlistSortKey = null;
    this.playlistSortDir = 1;
    if (!keepBrowser) this.facetSel = this.artistSel = this.albumSel = null;
    this.bpmMin = this.bpmMax = null;
    this.camelotKey = null;
    this.unplayedOnly = false;
    this.selectedKeys.clear();
    this.anchorKey = null;
    this.focusKey = null;
  }

  /** The playback context of the visible rows, recorded for session restore. */
  private currentSessionSource(): SessionSource {
    if (this.playlistSel === INCOMING_PLAYLIST_ID) return { kind: "incoming" };
    if (this.isInPlaylist() && this.playlistSel && !this.activeCrateId) {
      return { kind: "playlist", id: this.playlistSel };
    }
    return { kind: "library" };
  }

  /**
   * Restores the last session: reopens its view, primes the queue with the last track (stopped,
   * position 0) and highlights it. Falls back to the plain Library when the track is gone.
   */
  async restoreSession(snap: SessionSnapshot | null): Promise<boolean> {
    if (!snap) return false;
    // The user (or an Explorer "Play" launch) already started something: leave it alone.
    const userStarted = () => store.nowPlayingId != null || store.queue.length > 0;
    await this.playlistsReady;
    if (userStarted()) return false;
    const needsIncoming =
      snap.source.kind === "incoming" || snap.queue.some((id) => id.startsWith("ext:"));
    if (needsIncoming) await this.loadIncoming(false);
    // A playlist's external (`ext:`) items exist in store.byId only after its detail loads, so
    // load it BEFORE planning, or they would be dropped from the restored queue.
    const src = snap.source;
    const savedPlaylist = src.kind === "playlist" && this.playlists.some((p) => p.id === src.id) ? src.id : null;
    if (savedPlaylist) {
      this.resetForRailSource(savedPlaylist);
      this.renderHeader();
      this.renderRail();
      await this.loadPlaylistDetail(savedPlaylist);
      if (userStarted()) return false;
    }
    const plan = planSessionRestore(snap, {
      hasTrack: (id) => store.byId.has(id),
      hasPlaylist: (id) => this.playlists.some((p) => p.id === id),
    });
    if (!plan || userStarted()) return false; // gone, or the user already started playing

    if (!(plan.source.kind === "playlist" && plan.source.id === savedPlaylist)) {
      const railId =
        plan.source.kind === "playlist" ? plan.source.id
        : plan.source.kind === "incoming" ? INCOMING_PLAYLIST_ID
        : null;
      this.resetForRailSource(railId);
      this.renderHeader();
      this.renderRail();
      if (plan.source.kind === "playlist") await this.loadPlaylistDetail(plan.source.id);
      else this.recompute();
    }
    if (userStarted()) return false;
    primeRestoredSession(plan);
    this.refreshPlayingIndex();
    this.snapToTrackInView(plan.trackId, true);
    return true;
  }

  /** Scrolls `id` into view if present in the current filter (never wipes active filters). */
  private snapToTrackInView(id: string, repaint = true): boolean {
    const idx = id === store.nowPlayingId ? this.playingIndex : this.rows.findIndex((r) => r.trackId === id);
    if (idx < 0) return false;
    const key = this.rows[idx].key;
    this.selectedKeys.clear();
    this.selectedKeys.add(key);
    this.anchorKey = key;
    this.focusKey = key;
    this.drawer.setInspectedTrack(id);
    this.table.scrollToIndex(idx, true);
    if (repaint) {
      this.table.invalidate();
      this.updateStatusBar();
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

  /**
   * Inspector pill (Creator / Label / Scene / Genre): points the browser at it. With the Library
   * open that filters the list; with a playlist open the playlist stays put.
   */
  applyFilterPill(kind: FilterPillKind, value: string) {
    this.leaveCrate();
    this.albumSel = null;
    this.albumMode = "all";
    if (this.playlistSel === null) {
      this.bpmMin = null;
      this.bpmMax = null;
      this.camelotKey = null;
      this.unplayedOnly = false;
    }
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
    this.renderHeader();
    this.renderCascadeHeads();
    this.renderRail();
    this.recompute();
  }

  /**
   * Ctrl+K artist/album result: shows it in the browser (genre cleared, artist → album picked) and
   * focuses that column, so Enter / right-click / Ctrl+C act on it. The track list changes only
   * when it is showing the Library.
   */
  browseTo(kind: "artist" | "album", artistKey: string | null, albumKey?: string) {
    this.leaveCrate();
    this.facetSel = null;
    if (this.artistMode !== "moniker") {
      this.artistMode = "moniker";
      uiPrefs.save({ artistMode: "moniker" });
    }
    if (this.albumMode !== "all") {
      this.albumMode = "all";
      uiPrefs.save({ albumMode: "all" });
    }
    this.artistSel = artistKey;
    this.albumSel = kind === "album" ? albumKey ?? null : null;
    this.cascadeScope = { facet: "", artist: "", album: "" }; // re-centre every column on its pick
    this.renderCascadeHeads();
    this.renderRail();
    this.recompute();
    const list = kind === "album" ? this.albumList : this.artistList;
    list.viewport.focus({ preventScroll: true });
  }

  /** Clears filters and scrolls `id` into view (used by Ctrl+K "reveal" & Locate playing). */
  revealTrack(id: string) {
    this.activeCrateId = null;
    this.playlistSel = null;
    this.playlistSortKey = null;
    this.facetSel = this.artistSel = this.albumSel = null;
    this.albumMode = "all";
    this.bpmMin = null;
    this.bpmMax = null;
    this.camelotKey = null;
    this.unplayedOnly = false;
    this.renderHeader();
    this.renderCascadeHeads();
    this.renderRail();
    this.recompute();
    const i = this.rows.findIndex((r) => r.trackId === id);
    if (i >= 0) {
      this.selectSingle(i);
      this.table.scrollToIndex(i, true);
      this.viewport.focus({ preventScroll: true });
    }
  }

  // -------------------------------------------------------------- playlists & mutations

  private registerExtraTracks(extra: Track[]) {
    for (const ext of extra) {
      if (!store.byId.has(ext.id)) store.byId.set(ext.id, ext);
    }
  }

  private applyMutationResult(res: PlaylistMutationResult, opts?: { snapToInserted?: boolean; insertedIds?: readonly string[] }) {
    this.registerExtraTracks(res.extra_tracks ?? []);
    if (!res.summary) {
      // Deleted native playlist
      this.playlists = this.playlists.filter((p) => p.id !== res.playlist_id);
      this.playlistDetails.delete(res.playlist_id);
      if (this.playlistSel === res.playlist_id) {
        this.playlistSel = null;
        this.playlistSortKey = null;
        this.renderHeader();
      }
    } else {
      const idx = this.playlists.findIndex((p) => p.id === res.playlist_id);
      if (idx >= 0) this.playlists[idx] = res.summary;
      else this.playlists.unshift(res.summary);
      this.playlistDetails.set(res.playlist_id, {
        summary: res.summary,
        entries: res.entries,
        extra_tracks: res.extra_tracks,
      });
      if (res.summary.hidden && this.playlistSel === res.playlist_id) {
        this.playlistSel = null;
        this.playlistSortKey = null;
        this.renderHeader();
      }
    }
    this.renderRail();
    if (this.playlistSel === res.playlist_id || !res.summary) {
      const shouldSnap = Boolean(
        res.summary && res.inserted_count > 0 && (opts?.snapToInserted ?? true),
      );
      if (shouldSnap && this.playlistSortKey !== null) {
        this.playlistSortKey = null;
        this.playlistSortDir = 1;
        this.renderHeader();
      }
      this.recompute(true);
      if (shouldSnap) {
        const plan = computeAppendSnapPlan(this.rows, res.entries, res.inserted_count, opts?.insertedIds);
        if (plan.visibleIndices.length > 0) {
          this.selectedKeys.clear();
          for (const rowIdx of plan.visibleIndices) {
            this.selectedKeys.add(this.rows[rowIdx].key);
          }
          this.anchorKey = this.rows[plan.firstVisibleIdx].key;
          this.focusKey = this.rows[plan.lastVisibleIdx].key;
          const firstTrackId = this.rows[plan.firstVisibleIdx].trackId;
          if (firstTrackId) this.drawer.setInspectedTrack(firstTrackId);
          this.table.scrollToRangeBottom(plan.firstVisibleIdx, plan.lastVisibleIdx);
          this.table.invalidate();
          this.updateStatusBar();
          this.paintCover();
        } else if (plan.hiddenByFilter) {
          toast(
            `Added ${res.inserted_count} track${res.inserted_count === 1 ? "" : "s"} to bottom of "${res.summary?.name ?? "playlist"}" (hidden by active filter)`,
          );
        }
      }
    }
  }

  private enqueuePlaylistOp<T>(playlistId: string, fn: () => Promise<T>): Promise<T> {
    const prev = this.playlistMutationChains.get(playlistId) ?? Promise.resolve();
    const next = prev.catch(() => undefined).then(fn);
    const tail = next.finally(() => {
      if (this.playlistMutationChains.get(playlistId) === tail) {
        this.playlistMutationChains.delete(playlistId);
      }
    });
    this.playlistMutationChains.set(playlistId, tail);
    return next;
  }

  /**
   * `op` may be a function: it is built when the mutation's turn comes, after earlier queued
   * mutations of this playlist have landed (a paste anchor must survive a preceding cut).
   * Returning null skips the mutation.
   */
  private runPlaylistMutation(
    playlistId: string,
    op: PlaylistMutationOp | (() => PlaylistMutationOp | null),
    opts?: { undoMessage?: string; expectedRevision?: number },
  ): Promise<PlaylistMutationResult | null> {
    return this.enqueuePlaylistOp(playlistId, async () => {
      const sum = this.playlists.find((p) => p.id === playlistId);
      const rev = opts?.expectedRevision ?? sum?.revision ?? 1;
      try {
        const resolved = typeof op === "function" ? op() : op;
        if (!resolved) return null;
        const res = await api.mutatePlaylist(playlistId, rev, newRequestId(), resolved);
        this.applyMutationResult(res, { snapToInserted: resolved.op === "append", insertedIds: res.inserted_entry_ids });
        if (opts?.undoMessage && res.operation_id) {
          const opId = res.operation_id;
          toastAction({
            message: opts.undoMessage,
            durationMs: 5000,
            onUndo: () => {
              void this.enqueuePlaylistOp(playlistId, async () => {
                const curRev = this.playlists.find((p) => p.id === playlistId)?.revision ?? res.revision;
                try {
                  const undoRes = await api.mutatePlaylist(playlistId, curRev, newRequestId(), {
                    op: "undo",
                    operation_id: opId,
                  });
                  this.applyMutationResult(undoRes, { snapToInserted: false });
                  toast("Undid playlist change");
                } catch (err) {
                  toast(`Cannot undo: ${err}`, "error");
                  void this.loadPlaylists();
                  if (this.playlistSel === playlistId) void this.loadPlaylistDetail(playlistId);
                }
              });
            },
          });
        }
        return res;
      } catch (e) {
        const msg = String(e);
        if (msg.includes("CONFLICT")) {
          toast(`Playlist changed externally — reloading (${msg})`, "error");
          void this.loadPlaylists();
          if (this.playlistSel === playlistId) void this.loadPlaylistDetail(playlistId);
        } else {
          toast(`Playlist update failed: ${msg}`, "error");
        }
        return null;
      }
    });
  }

  private async loadPlaylists() {
    try {
      this.playlists = await api.listPlaylists();
    } catch (e) {
      this.playlists = [];
      toast(`Playlists unavailable: ${e}`, "error");
    }
    this.renderRail();
    if (this.isInPlaylist() && this.playlistSel) {
      void this.loadPlaylistDetail(this.playlistSel);
    }
  }

  private async loadPlaylistDetail(id: string, snapToPlaying = false) {
    const run = this.playlistLoadRunner.next();
    try {
      const detail = await api.getPlaylist(id);
      if (!run.isCurrent()) return;
      this.registerExtraTracks(detail.extra_tracks ?? []);
      this.playlistDetails.set(id, detail);
      const idx = this.playlists.findIndex((p) => p.id === id);
      if (idx >= 0) this.playlists[idx] = detail.summary;
      this.renderRail();
      if (this.playlistSel === id) {
        this.recompute(false);
        if (snapToPlaying && store.followPlaying && store.nowPlayingId) {
          this.snapToTrackInView(store.nowPlayingId, true);
        }
      }
    } catch (e) {
      if (!run.isCurrent()) return;
      toast(`Failed to load playlist: ${e}`, "error");
    }
  }

  private async promptCreatePlaylist(initialItems?: PlaylistItemInput[]) {
    const name = window.prompt("New playlist name:", "New Playlist")?.trim();
    if (!name) return;
    try {
      const created = await api.createPlaylist(name);
      this.playlists.unshift(created);
      this.playlistDetails.set(created.id, { summary: created, entries: [], extra_tracks: [] });
      this.renderRail();
      if (initialItems && initialItems.length) {
        const res = await this.runPlaylistMutation(
          created.id,
          { op: "append", items: initialItems },
          {
            expectedRevision: created.revision,
            undoMessage: `Created "${created.name}" with ${initialItems.length} track${initialItems.length === 1 ? "" : "s"}`,
          },
        );
        if (res && !res.inserted_count) {
          toast(`Created "${created.name}"`);
        }
      } else {
        toast(`Created playlist "${created.name}"`);
      }
    } catch (e) {
      toast(`Could not create playlist: ${e}`, "error");
    }
  }

  private async commitPermanentSort() {
    const pl = this.activePlaylistSummary();
    if (!pl || !this.rows.length) return;
    const ok = window.confirm(`Save the current sorted order permanently to "${pl.name}"?`);
    if (!ok) return;
    const orderedIds = this.rows.map((r) => r.key);
    const res = await this.runPlaylistMutation(
      pl.id,
      { op: "permanent_sort", ordered_entry_ids: orderedIds },
      { undoMessage: `Saved sorted order to "${pl.name}"` },
    );
    if (res) {
      this.playlistSortKey = null;
      this.playlistSortDir = 1;
      this.renderHeader();
      this.recompute(true);
    }
  }

  private async sortSelectedByTrackOrder(pl: PlaylistSummary) {
    const detail = this.playlistDetails.get(pl.id);
    const entries = detail?.entries;
    if (!entries || entries.length < 2) return;
    const plan = buildSelectedAlbumSortOrder(
      entries,
      this.selectedKeys,
      (tid) => (tid ? store.byId.get(tid) ?? null : null),
    );
    if (plan.slotIndices.length < 2) return;
    if (!plan.changed) {
      toast("Selected tracks are already in album / track # order");
      return;
    }
    const res = await this.runPlaylistMutation(
      pl.id,
      { op: "permanent_sort", ordered_entry_ids: plan.orderedEntryIds },
      { undoMessage: `Sorted ${plan.slotIndices.length} selected tracks by album & track #` },
    );
    if (res) {
      if (this.playlistSortKey !== null) {
        this.playlistSortKey = null;
        this.playlistSortDir = 1;
        this.renderHeader();
      }
      this.recompute(true);
      // Re-highlight the exact sorted slots using canonical post-mutation entry_ids
      // (preserves selection even on first-time live_import -> snapshot materialization).
      this.selectedKeys.clear();
      const restoredKeys: string[] = [];
      for (const slotIdx of plan.slotIndices) {
        const eid = res.entries[slotIdx]?.entry_id;
        if (eid && this.keyToIndex.has(eid)) {
          this.selectedKeys.add(eid);
          restoredKeys.push(eid);
        }
      }
      if (restoredKeys.length > 0) {
        this.anchorKey = restoredKeys[0];
        this.focusKey = restoredKeys[restoredKeys.length - 1];
      }
      this.table.invalidate();
      this.updateStatusBar();
      this.paintCover();
    }
  }

  /**
   * Appends track IDs to the currently selected Playlist (foobar2000 enqueue / Move-to-Library)
   * using the serialized transactional overlay API and returning canonical committed counts.
   * Returns `null` if no editable playlist is currently selected.
   */
  async appendToCurrentPlaylist(
    ids: string[],
    opts?: { undoToast?: boolean },
  ): Promise<AppendPlaylistOutcome | null> {
    const pl = this.activePlaylistSummary();
    if (!pl || !pl.capabilities.can_append || !ids.length) return null;

    const items: PlaylistItemInput[] = [];
    for (const id of ids) {
      const t = store.byId.get(id);
      if (t?.path) {
        items.push({
          locator: t.path,
          cue_locator: t.cue_start_sample != null ? String(t.cue_start_sample) : null,
          track_id_hint: id,
        });
      }
    }
    if (!items.length) return { name: pl.name, inserted: 0, skipped: ids.length };

    const res = await this.runPlaylistMutation(
      pl.id,
      { op: "append", items, skip_existing: false },
      opts?.undoToast
        ? {
            undoMessage: `Added ${items.length} track${items.length === 1 ? "" : "s"} to "${pl.name}"`,
          }
        : undefined,
    );
    if (!res) return { name: pl.name, inserted: 0, skipped: ids.length, failed: true };
    return { name: res.summary?.name ?? pl.name, inserted: res.inserted_count, skipped: res.skipped_count };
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

  private async loadIncoming(showError = false) {
    const run = this.incomingRunner.next();
    this.incomingLoading = true;
    if (this.playlistSel === INCOMING_PLAYLIST_ID) this.renderIncomingBar();
    try {
      const res = await api.scanIncomingFolders();
      if (!run.isCurrent()) return;
      this.incomingLoading = false;
      this.incomingFolders = res.folders;
      this.incomingTracks = res.tracks;
      this.incomingAlbumCount = res.album_count;
      for (const t of res.tracks) {
        store.byId.set(t.id, t);
      }
      this.renderRail();
      if (this.playlistSel === INCOMING_PLAYLIST_ID) {
        this.recompute(true);
      }
    } catch (e) {
      if (!run.isCurrent()) return;
      this.incomingLoading = false;
      if (showError) toast(`Incoming scan failed: ${e}`, "error");
      if (this.playlistSel === INCOMING_PLAYLIST_ID) this.renderIncomingBar();
    }
  }

  private async pickIncomingFolder() {
    try {
      const dir = await api.pickMusicFolder();
      if (!dir) return;
      const saved = await api.setIncomingFolders([dir]);
      this.incomingFolders = saved;
      if (store.appConfig) {
        store.appConfig.config.incoming_folders = saved;
      }
      toast(`Incoming folder set to ${dir}`);
      await this.loadIncoming(true);
    } catch (e) {
      toast(`Could not set Incoming folder: ${e}`, "error");
    }
  }

  private async recycleFiles(paths: string[]) {
    const unique = Array.from(new Set(paths.map((p) => p.trim()).filter(Boolean)));
    if (!unique.length) return;
    const ok = window.confirm(
      `Move ${unique.length === 1 ? "this file" : `these ${unique.length} files`} to the Recycle Bin?\n\n${unique.join("\n")}\n\nThis removes the files from disk, not just from this playlist.`,
    );
    if (!ok) return;
    try {
      const res = await api.moveToRecycleBin(unique);
      if (res.trashed.length) {
        removeTracksByPath(res.trashed);
        toast(`Moved ${res.trashed.length} ${res.trashed.length === 1 ? "file" : "files"} to Recycle Bin`);
      }
      if (res.errors.length) {
        toast(`Recycle Bin warning: ${res.errors[0]}`, "error");
      }
      await this.loadIncoming(false);
    } catch (e) {
      toast(`Could not move to Recycle Bin: ${e}`, "error");
    }
  }

  private renderIncomingBar() {
    const active = this.playlistSel === INCOMING_PLAYLIST_ID;
    if (!active) {
      this.incomingBar.hidden = true;
      this.incomingEmpty.hidden = true;
      this.head.hidden = false;
      this.viewport.hidden = false;
      return;
    }

    if (!this.incomingFolders.length) {
      this.incomingBar.hidden = true;
      this.incomingEmpty.hidden = false;
      this.head.hidden = true;
      this.viewport.hidden = true;
      this.incomingEmpty.innerHTML = `
        <div class="incoming-empty-card">
          <h3>Incoming — Audition new downloads before moving them to your library</h3>
          <p>Point this at your Soulseek, Bandcamp, or Downloads folder to listen, move keepers into your library, or send duds to the Recycle Bin without leaving music-deck.</p>
          <div class="incoming-empty-actions">
            <button type="button" class="btn-primary" id="incoming-pick-btn">Choose Incoming Folder…</button>
          </div>
        </div>
      `;
      this.incomingEmpty.querySelector("#incoming-pick-btn")?.addEventListener("click", () => {
        void this.pickIncomingFolder();
      });
      return;
    }

    this.incomingEmpty.hidden = true;
    this.incomingBar.hidden = false;
    this.head.hidden = false;
    this.viewport.hidden = false;

    const selectedExternalPaths = this.rows
      .filter((r) => this.selectedKeys.has(r.key))
      .map((r) => r.track?.path ?? r.entry?.locator ?? "")
      .filter(Boolean);
    const moveTargets = selectedExternalPaths.length
      ? selectedExternalPaths
      : this.rows.map((r) => r.track?.path ?? "").filter(Boolean);
    const folderLabel = this.incomingFolders.join(", ");
    const folderSummary = this.incomingLoading
      ? "Scanning…"
      : `${this.incomingTracks.length.toLocaleString()} ${this.incomingTracks.length === 1 ? "track" : "tracks"} · ${this.incomingAlbumCount} ${this.incomingAlbumCount === 1 ? "folder" : "folders"}`;

    this.incomingBar.innerHTML = `
      <div class="incoming-bar-info">
        <span class="incoming-pill">Not in Library</span>
        <span class="incoming-path" title="${folderLabel.replace(/"/g, "&quot;")}"></span>
        <span class="incoming-meta num-tabular"></span>
      </div>
      <div class="incoming-bar-actions">
        <button type="button" class="btn-subtle" id="incoming-refresh-btn" title="Rescan Incoming folder">Refresh</button>
        <button type="button" class="btn-subtle" id="incoming-folder-btn" title="Change Incoming folder">Folder…</button>
        <button type="button" class="btn-subtle" id="incoming-tag-btn" ${moveTargets.length ? "" : "disabled"} title="Look up tags on MusicBrainz / Discogs and fix them before moving">Find Tags…</button>
        <button type="button" class="btn-primary" id="incoming-move-btn" ${moveTargets.length ? "" : "disabled"}>
          ${selectedExternalPaths.length ? `Move ${selectedExternalPaths.length} to Library…` : "Move All to Library…"}
        </button>
        <button type="button" class="btn-danger" id="incoming-trash-btn" ${selectedExternalPaths.length ? "" : "disabled"} title="Move selected files to Recycle Bin">
          Recycle Bin${selectedExternalPaths.length ? ` (${selectedExternalPaths.length})` : ""}
        </button>
      </div>
    `;
    const pathEl = this.incomingBar.querySelector<HTMLElement>(".incoming-path");
    if (pathEl) pathEl.textContent = folderLabel;
    const metaEl = this.incomingBar.querySelector<HTMLElement>(".incoming-meta");
    if (metaEl) metaEl.textContent = folderSummary;

    this.incomingBar.querySelector("#incoming-refresh-btn")?.addEventListener("click", () => {
      void this.loadIncoming(true);
    });
    this.incomingBar.querySelector("#incoming-folder-btn")?.addEventListener("click", () => {
      void this.pickIncomingFolder();
    });
    const tagBtn = this.incomingBar.querySelector<HTMLButtonElement>("#incoming-tag-btn");
    tagBtn?.addEventListener("click", () => {
      if (moveTargets.length) this.taggerDialog.open(moveTargets, tagBtn);
    });
    this.incomingBar.querySelector("#incoming-move-btn")?.addEventListener("click", () => {
      if (moveTargets.length) this.onMoveToLibrary?.(moveTargets);
    });
    this.incomingBar.querySelector("#incoming-trash-btn")?.addEventListener("click", () => {
      if (selectedExternalPaths.length) void this.recycleFiles(selectedExternalPaths);
    });
  }

  private saveSmartCrates() {
    smartCratesStore.save({ items: this.smartCrates });
  }

  private applySmartCrate(crate: SmartCrate) {
    this.activeCrateId = crate.id;
    this.playlistSel = crate.playlistId;
    this.playlistSortKey = null;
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
    this.renderHeader();
    this.renderCascadeHeads();
    this.renderRail();
    if (this.isInPlaylist() && this.playlistSel && !this.playlistDetails.has(this.playlistSel)) {
      void this.loadPlaylistDetail(this.playlistSel);
    } else {
      this.recompute();
    }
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

  private closeCratePopover(restore = true) {
    escapeStack.remove("smart-crate-popover");
    if (this.cratePopover.hidden) return;
    this.cratePopover.hidden = true;
    const trig = this.cratePopoverTrigger;
    this.cratePopoverTrigger = null;
    if (restore) trig?.focus({ preventScroll: true });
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
        facetSel: this.cascadeFiltersMain() ? this.facetSel : null,
        artistMode: this.artistMode,
        artistSel: this.cascadeFiltersMain() ? this.artistSel : null,
        albumMode: this.cascadeFiltersMain() ? this.albumMode : "all",
        albumSel: this.cascadeFiltersMain() ? this.albumSel : null,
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

    escapeStack.push("smart-crate-popover", () => this.closeCratePopover(false), trigger);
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

    const add = (id: string | null, name: string, count: number, plSummary?: PlaylistSummary) => {
      const selected = this.activeCrateId == null && this.playlistSel === id;
      const li = h("li", "rail-item", { role: "option", "aria-selected": String(selected), tabindex: "-1" });
      if (plSummary) {
        li.dataset.playlistId = plSummary.id;
        li.dataset.playlistName = plSummary.name;
      }
      li.innerHTML = `<span class="rail-name"></span><span class="rail-count num-tabular"></span>`;
      (li.children[0] as HTMLElement).textContent = name;
      (li.children[1] as HTMLElement).textContent = count.toLocaleString();
      if (plSummary?.mode === "snapshot") {
        li.title =
          plSummary.source_status === "source_changed"
            ? `${name} (edited copy · imported source changed)`
            : `${name} (edited playlist)`;
      }
      li.addEventListener("click", () => {
        this.resetForRailSource(id, true);
        this.renderHeader();
        this.renderRail();
        if (plSummary) {
          if (this.playlistDetails.has(plSummary.id)) {
            this.recompute();
            if (store.followPlaying && store.nowPlayingId) {
              this.snapToTrackInView(store.nowPlayingId, true);
            }
          }
          void this.loadPlaylistDetail(plSummary.id, true);
        } else {
          this.recompute();
          if (store.followPlaying && store.nowPlayingId) {
            this.snapToTrackInView(store.nowPlayingId, true);
          }
        }
      });
      li.addEventListener("dblclick", () => this.playProjectedFrom(0));
      if (plSummary) {
        li.addEventListener("contextmenu", (e) => {
          e.preventDefault();
          this.openRailPlaylistMenu(plSummary, e.clientX, e.clientY, li);
        });
      }
      this.railList.append(li);
    };

    add(null, "Library", store.tracks.length);
    const recentCount = this.recentPlays.reduce((n, r) => n + (store.byId.has(r.track_id) ? 1 : 0), 0);
    add(RECENT_PLAYLIST_ID, "Recently Played", recentCount);
    const incomingSelected = this.activeCrateId == null && this.playlistSel === INCOMING_PLAYLIST_ID;
    const incomingLi = h("li", "rail-item", {
      role: "option",
      "aria-selected": String(incomingSelected),
      tabindex: "-1",
      title: this.incomingFolders.length
        ? `Incoming downloads (${this.incomingFolders.join(", ")})`
        : "Audition new downloads before moving them to your library",
    });
    incomingLi.innerHTML = `<span class="rail-name">Incoming</span><span class="rail-count num-tabular"></span>`;
    (incomingLi.children[1] as HTMLElement).textContent = this.incomingFolders.length
      ? this.incomingTracks.length.toLocaleString()
      : "Set up";
    incomingLi.addEventListener("click", () => {
      this.resetForRailSource(INCOMING_PLAYLIST_ID, true);
      this.renderHeader();
      this.renderRail();
      this.recompute();
      void this.loadIncoming(false);
    });
    incomingLi.addEventListener("dblclick", () => this.playProjectedFrom(0));
    this.railList.append(incomingLi);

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
        const delBtn = h("button", "rail-del", {
          type: "button",
          title: `Remove "${crate.name}"`,
          "aria-label": `Remove Smart Crate ${crate.name}`,
        });
        delBtn.textContent = "×";
        delBtn.addEventListener("click", (e) => {
          e.stopPropagation();
          this.deleteSmartCrate(crate.id);
        });
        right.append(cntEl, delBtn);
        li.append(nameEl, right);
        li.addEventListener("click", () => this.applySmartCrate(crate));
        li.addEventListener("dblclick", () => this.playProjectedFrom(0));
        this.railList.append(li);
      }
    }

    const visiblePlaylists = this.playlists.filter((p) => !p.hidden);
    addSection("Playlists", {
      text: "+ New",
      title: "Create a new native playlist",
      onClick: () => void this.promptCreatePlaylist(),
    });
    if (!visiblePlaylists.length) {
      const empty = h("li", "rail-empty", { role: "presentation" });
      empty.textContent = "Click + New or import foobar2000/M3U";
      this.railList.append(empty);
    } else {
      for (const p of visiblePlaylists) {
        add(p.id, p.name, p.item_count, p);
      }
    }
  }

  private paintCover() {
    const focused = this.focusedRow();
    const t = focused?.track ?? store.nowPlaying;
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

  // -------------------------------------------------------------- projected-key selection

  private afterSelectionChange() {
    const focused = this.focusedRow();
    this.drawer.setInspectedTrack(focused?.trackId ?? null);
    this.table.invalidate();
    this.updateStatusBar();
    this.paintCover();
  }

  private selectSingle(i: number) {
    const r = this.rows[i];
    if (!r) return;
    this.selectedKeys.clear();
    this.selectedKeys.add(r.key);
    this.anchorKey = r.key;
    this.focusKey = r.key;
    this.afterSelectionChange();
  }

  private selectToggle(i: number) {
    const r = this.rows[i];
    if (!r) return;
    if (this.selectedKeys.has(r.key)) this.selectedKeys.delete(r.key);
    else this.selectedKeys.add(r.key);
    this.anchorKey = r.key;
    this.focusKey = r.key;
    this.afterSelectionChange();
  }

  private selectRange(toIndex: number, additive: boolean) {
    const target = this.rows[toIndex];
    if (!target) return;
    const anchorIdx =
      this.anchorKey != null && this.keyToIndex.has(this.anchorKey)
        ? this.keyToIndex.get(this.anchorKey)!
        : this.focusKey != null && this.keyToIndex.has(this.focusKey)
          ? this.keyToIndex.get(this.focusKey)!
          : toIndex;
    if (!additive) this.selectedKeys.clear();
    const lo = Math.min(anchorIdx, toIndex);
    const hi = Math.max(anchorIdx, toIndex);
    for (let k = lo; k <= hi; k++) {
      this.selectedKeys.add(this.rows[k].key);
    }
    if (!this.anchorKey || !this.keyToIndex.has(this.anchorKey)) {
      this.anchorKey = this.rows[anchorIdx].key;
    }
    this.focusKey = target.key;
    this.afterSelectionChange();
  }

  private selectAll() {
    if (!this.rows.length) return;
    this.selectedKeys.clear();
    for (const r of this.rows) this.selectedKeys.add(r.key);
    if (!this.focusKey || !this.keyToIndex.has(this.focusKey)) {
      this.focusKey = this.rows[0].key;
    }
    if (!this.anchorKey || !this.keyToIndex.has(this.anchorKey)) {
      this.anchorKey = this.focusKey;
    }
    this.afterSelectionChange();
  }

  private focusedIndex(): number {
    return this.focusKey != null ? this.keyToIndex.get(this.focusKey) ?? -1 : -1;
  }

  private rowIndexFromEvent(e: Event): number {
    const r = (e.target as HTMLElement).closest<HTMLElement>(".row");
    return r ? Number(r.dataset.index) : -1;
  }

  private async removeSelectedFromPlaylist() {
    const pl = this.activePlaylistSummary();
    if (!pl || !pl.capabilities.can_remove) return;
    const sel = this.selectedRowsInProjectedOrder();
    if (!sel.length) return;
    const entryIds = sel.map((r) => r.key);
    await this.runPlaylistMutation(
      pl.id,
      { op: "remove", entry_ids: entryIds },
      {
        undoMessage: `Removed ${entryIds.length} track${entryIds.length === 1 ? "" : "s"} from "${pl.name}"`,
      },
    );
  }

  private async nudgeSelectedInPlaylist(delta: -1 | 1) {
    if (!this.canReorderInTable()) return;
    const pl = this.activePlaylistSummary();
    if (!pl) return;
    const selIndices = this.rows
      .map((r, i) => (this.selectedKeys.has(r.key) ? i : -1))
      .filter((i) => i >= 0);
    if (!selIndices.length) return;
    const entryIds = selIndices.map((i) => this.rows[i].key);
    const selSet = new Set(selIndices);

    let beforeEntryId: string | null = null;
    if (delta === -1) {
      const first = selIndices[0];
      if (first <= 0) return;
      let target = first - 1;
      while (target >= 0 && selSet.has(target)) target--;
      if (target < 0) return;
      beforeEntryId = this.rows[target].key;
    } else {
      const last = selIndices[selIndices.length - 1];
      if (last >= this.rows.length - 1) return;
      // Place after the next unselected row -> before the row after that (or null for end).
      let afterNext = last + 2;
      while (afterNext < this.rows.length && selSet.has(afterNext)) afterNext++;
      beforeEntryId = afterNext < this.rows.length ? this.rows[afterNext].key : null;
    }

    await this.runPlaylistMutation(
      pl.id,
      { op: "move", entry_ids: entryIds, before_entry_id: beforeEntryId },
      { undoMessage: `Moved ${entryIds.length} track${entryIds.length === 1 ? "" : "s"} in "${pl.name}"` },
    );
  }

  private bindTableEvents() {
    const sig = this.abortCtrl.signal;
    this.viewport.addEventListener(
      "click",
      (e) => {
        if (this.suppressNextClick) {
          this.suppressNextClick = false;
          return;
        }
        const i = this.rowIndexFromEvent(e);
        if (i < 0) return;
        const ctrl = e.ctrlKey || e.metaKey;
        if (e.shiftKey) this.selectRange(i, ctrl);
        else if (ctrl) this.selectToggle(i);
        else this.selectSingle(i);
      },
      { signal: sig },
    );

    this.viewport.addEventListener(
      "dblclick",
      (e) => {
        const i = this.rowIndexFromEvent(e);
        if (i >= 0) {
          e.preventDefault();
          window.getSelection()?.removeAllRanges();
          this.playProjectedFrom(i);
        }
      },
      { signal: sig },
    );

    this.viewport.addEventListener(
      "contextmenu",
      (e) => {
        const i = this.rowIndexFromEvent(e);
        if (i < 0) return;
        e.preventDefault();
        const row = this.rows[i];
        if (!this.selectedKeys.has(row.key)) {
          this.selectSingle(i);
        } else {
          this.focusKey = row.key;
          this.afterSelectionChange();
        }
        this.openRowContextMenu(e.clientX, e.clientY);
      },
      { signal: sig },
    );

    this.viewport.addEventListener(
      "keydown",
      (e) => {
        if (isEditableTarget(e.target)) return;
        const ctrl = e.ctrlKey || e.metaKey;

        if (ctrl && e.key.toLowerCase() === "a") {
          e.preventDefault();
          this.selectAll();
          return;
        }
        if (ctrl && !e.altKey && (e.key.toLowerCase() === "c" || e.key.toLowerCase() === "x")) {
          const sel = this.selectedRowsInProjectedOrder();
          const rows = sel.length ? sel : [this.focusedRow()].filter((r): r is ProjectedRow => !!r);
          if (!rows.length) return;
          e.preventDefault();
          const copied = this.copyRows(rows, "table");
          // Ctrl+X = copy, then remove exactly those rows from the open playlist (one Undo).
          if (copied && e.key.toLowerCase() === "x") void this.removeRowsFromPlaylist(rows);
          return;
        }
        if (ctrl && !e.altKey && e.key.toLowerCase() === "v") {
          e.preventDefault();
          void this.pasteClipboard(this.pasteAnchor());
          return;
        }
        if (e.key === "Delete" && this.activePlaylistSummary()?.capabilities.can_remove && this.selectedKeys.size > 0) {
          e.preventDefault();
          void this.removeSelectedFromPlaylist();
          return;
        }
        if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown") && this.canReorderInTable()) {
          e.preventDefault();
          void this.nudgeSelectedInPlaylist(e.key === "ArrowUp" ? -1 : 1);
          return;
        }

        const cur = this.focusedIndex();
        let n = cur;
        switch (e.key) {
          case "ArrowDown":
            n = Math.min(this.rows.length - 1, cur + 1);
            break;
          case "ArrowUp":
            n = Math.max(0, cur <= 0 ? 0 : cur - 1);
            break;
          case "PageDown":
            n = Math.min(this.rows.length - 1, Math.max(0, cur) + this.table.pageSize());
            break;
          case "PageUp":
            n = Math.max(0, Math.max(0, cur) - this.table.pageSize());
            break;
          case "Home":
            n = 0;
            break;
          case "End":
            n = this.rows.length - 1;
            break;
          case "Enter":
            if (cur >= 0) this.playProjectedFrom(cur);
            e.preventDefault();
            return;
          case "ContextMenu":
          case "F10": {
            if (e.key === "F10" && !e.shiftKey) return;
            if (cur < 0) return;
            e.preventDefault();
            const r = this.viewport.getBoundingClientRect();
            this.openRowContextMenu(
              r.left + 80,
              r.top + (cur * store.rowHeight - this.viewport.scrollTop) + store.rowHeight,
            );
            return;
          }
          default:
            return;
        }
        e.preventDefault();
        if (n >= 0 && n < this.rows.length) {
          if (e.shiftKey) this.selectRange(n, ctrl);
          else this.selectSingle(n);
          this.table.scrollToIndex(n);
        }
      },
      { signal: sig },
    );
  }

  // -------------------------------------------------------------- pointer-capture drag-and-drop

  private bindDragEvents() {
    const sig = this.abortCtrl.signal;

    this.viewport.addEventListener(
      "pointerdown",
      (e) => {
        if (e.button !== 0) return;
        if ((e.target as HTMLElement).closest(".row-thumb, button")) return;
        const i = this.rowIndexFromEvent(e);
        if (i < 0 || !this.rows[i]) return;
        const clickedRow = this.rows[i];

        const draggedRows = this.selectedKeys.has(clickedRow.key)
          ? this.selectedRowsInProjectedOrder()
          : [clickedRow];
        const pl = this.activePlaylistSummary();

        this.drag = {
          pointerId: e.pointerId,
          startX: e.clientX,
          startY: e.clientY,
          lastX: e.clientX,
          lastY: e.clientY,
          active: false,
          draggedRows,
          canReorderSelf: this.canReorderInTable(),
          sourcePlaylistId: pl?.id ?? null,
          sourcePlaylistRev: pl?.revision ?? 1,
          viewportRect: this.viewport.getBoundingClientRect(),
          railTargets: [],
          queueRect: null,
          hoverRailId: null,
          hoverQueueIndex: null,
          hoverSelfInsertIndex: null,
          scrollRaf: 0,
          captureEl: this.viewport,
          fromBrowser: false,
        };
      },
      { signal: sig },
    );
    this.bindDragTarget(this.viewport);
    window.addEventListener("blur", () => this.cancelDrag(), { signal: sig });
  }

  /** Starts a (pending) drag of the browser's picks from a browser column row. */
  private beginBrowserDrag(e: PointerEvent, vp: HTMLElement, pick: () => void) {
    if (e.button !== 0) return;
    this.drag = {
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      lastX: e.clientX,
      lastY: e.clientY,
      active: false,
      draggedRows: [],
      canReorderSelf: false,
      sourcePlaylistId: null,
      sourcePlaylistRev: 1,
      viewportRect: this.viewport.getBoundingClientRect(),
      railTargets: [],
      queueRect: null,
      hoverRailId: null,
      hoverQueueIndex: null,
      hoverSelfInsertIndex: null,
      scrollRaf: 0,
      captureEl: vp,
      fromBrowser: true,
      pickOnStart: pick,
    };
  }

  /** Pointer move/up/cancel for a drag whose pointer `el` captures. */
  private bindDragTarget(el: HTMLElement) {
    const sig = this.abortCtrl.signal;
    el.addEventListener(
      "pointermove",
      (e) => {
        const d = this.drag;
        if (!d || e.pointerId !== d.pointerId || d.captureEl !== el) return;
        d.lastX = e.clientX;
        d.lastY = e.clientY;

        if (!d.active) {
          if (Math.hypot(e.clientX - d.startX, e.clientY - d.startY) < DRAG_THRESHOLD_PX) return;
          if (d.fromBrowser) {
            // Picking recomputes (which cancels any drag), so pick with the drag set aside.
            this.drag = null;
            d.pickOnStart?.();
            this.drag = d;
            d.draggedRows = this.browserTracks();
            if (!d.draggedRows.length) {
              this.drag = null;
              return;
            }
          }
          d.active = true;
          // The click that ends a drag must not count as a click (a browser drop over another row
          // would otherwise re-pick that row).
          this.suppressNextClick = true;
          d.captureEl.setPointerCapture(d.pointerId);
          // Snapshot cached target rectangles once at drag start (zero DOM layout walk per pointermove).
          d.viewportRect = this.viewport.getBoundingClientRect();
          d.railTargets = [...this.railList.querySelectorAll<HTMLElement>(".rail-item[data-playlist-id]")].map((el) => ({
            id: el.dataset.playlistId!,
            name: el.dataset.playlistName ?? "Playlist",
            rect: el.getBoundingClientRect(),
            el,
          }));
          d.queueRect = this.drawer.getQueueDropRect();
          this.dragGhost.textContent =
            d.draggedRows.length === 1
              ? d.draggedRows[0].track?.title ?? d.draggedRows[0].entry?.display_name ?? "1 track"
              : `${d.draggedRows.length.toLocaleString()} tracks`;
          this.dragGhost.hidden = false;
          this.el.classList.add("is-row-dragging");
          // Push Escape cancel at top of LIFO stack so Escape cancels drag BEFORE underlying overlays.
          escapeStack.push("table-drag", () => this.cancelDrag());
          this.startDragLoop();
        }

        this.updateDragVisuals(d);
      },
      { signal: sig },
    );

    el.addEventListener(
      "pointerup",
      (e) => {
        const d = this.drag;
        if (!d || e.pointerId !== d.pointerId || d.captureEl !== el) return;
        const wasActive = d.active;
        const snapshot = d;
        this.cleanupDragVisuals(d);
        this.drag = null;
        if (wasActive) {
          void this.commitDragDrop(snapshot);
        }
      },
      { signal: sig },
    );

    const onAbort = (e: PointerEvent) => {
      if (this.drag && e.pointerId === this.drag.pointerId) {
        this.cancelDrag();
      }
    };
    el.addEventListener("pointercancel", onAbort, { signal: sig });
    el.addEventListener("lostpointercapture", onAbort, { signal: sig });
  }

  private startDragLoop() {
    const tick = () => {
      const d = this.drag;
      if (!d || !d.active) return;
      const r = d.viewportRect;
      if (d.lastX >= r.left && d.lastX <= r.right && d.lastY >= r.top && d.lastY <= r.bottom) {
        const distTop = d.lastY - r.top;
        const distBot = r.bottom - d.lastY;
        if (distTop < EDGE_SCROLL_PX) {
          this.viewport.scrollTop -= Math.ceil(((EDGE_SCROLL_PX - distTop) / EDGE_SCROLL_PX) * 14);
          this.updateDragVisuals(d);
        } else if (distBot < EDGE_SCROLL_PX) {
          this.viewport.scrollTop += Math.ceil(((EDGE_SCROLL_PX - distBot) / EDGE_SCROLL_PX) * 14);
          this.updateDragVisuals(d);
        }
      }
      d.scrollRaf = requestAnimationFrame(tick);
    };
    if (this.drag) this.drag.scrollRaf = requestAnimationFrame(tick);
  }

  private updateDragVisuals(d: ActiveDragState) {
    this.dragGhost.style.transform = `translate3d(${Math.round(d.lastX + 14)}px, ${Math.round(d.lastY + 12)}px, 0)`;

    // Clear previous hover targets
    for (const rt of d.railTargets) rt.el.classList.remove("is-drop-target");
    d.hoverRailId = null;
    d.hoverQueueIndex = null;
    d.hoverSelfInsertIndex = null;
    this.dragInsertLine.hidden = true;
    this.drawer.setQueueDropIndicator(null);

    // 1. Check rail playlist targets
    for (const rt of d.railTargets) {
      if (
        d.lastX >= rt.rect.left &&
        d.lastX <= rt.rect.right &&
        d.lastY >= rt.rect.top &&
        d.lastY <= rt.rect.bottom &&
        rt.id !== d.sourcePlaylistId
      ) {
        d.hoverRailId = rt.id;
        rt.el.classList.add("is-drop-target");
        return;
      }
    }

    // 2. Check Queue drawer drop target
    if (
      d.queueRect &&
      d.lastX >= d.queueRect.left &&
      d.lastX <= d.queueRect.right &&
      d.lastY >= d.queueRect.top &&
      d.lastY <= d.queueRect.bottom
    ) {
      const idx = this.drawer.queueInsertIndexAt(d.lastY, d.queueRect);
      d.hoverQueueIndex = idx;
      this.drawer.setQueueDropIndicator(idx);
      return;
    }

    // 3. Browser drag over the track list: insert into the open playlist (at the row when the
    //    list shows stored order, else at the end).
    if (
      d.fromBrowser &&
      this.activePlaylistSummary()?.capabilities.can_append &&
      d.lastX >= d.viewportRect.left &&
      d.lastX <= d.viewportRect.right &&
      d.lastY >= d.viewportRect.top &&
      d.lastY <= d.viewportRect.bottom
    ) {
      if (this.canReorderInTable()) {
        const relY = d.lastY - d.viewportRect.top + this.viewport.scrollTop;
        const insertIdx = Math.max(0, Math.min(this.rows.length, Math.round(relY / store.rowHeight)));
        d.hoverSelfInsertIndex = insertIdx;
        this.dragInsertLine.hidden = false;
        this.dragInsertLine.style.transform = `translateY(${insertIdx * store.rowHeight}px)`;
      } else {
        d.hoverSelfInsertIndex = this.rows.length;
      }
      return;
    }

    // 4. Check same-playlist reorder inside viewport (disabled in sorted/filtered projections)
    if (
      d.canReorderSelf &&
      d.lastX >= d.viewportRect.left &&
      d.lastX <= d.viewportRect.right &&
      d.lastY >= d.viewportRect.top &&
      d.lastY <= d.viewportRect.bottom
    ) {
      const relY = d.lastY - d.viewportRect.top + this.viewport.scrollTop;
      const insertIdx = Math.max(0, Math.min(this.rows.length, Math.round(relY / store.rowHeight)));
      d.hoverSelfInsertIndex = insertIdx;
      this.dragInsertLine.hidden = false;
      this.dragInsertLine.style.transform = `translateY(${insertIdx * store.rowHeight}px)`;
    }
  }

  private cleanupDragVisuals(d: ActiveDragState) {
    escapeStack.remove("table-drag");
    if (d.scrollRaf) {
      cancelAnimationFrame(d.scrollRaf);
      d.scrollRaf = 0;
    }
    if (d.active && d.captureEl.hasPointerCapture(d.pointerId)) {
      d.captureEl.releasePointerCapture(d.pointerId);
    }
    for (const rt of d.railTargets) rt.el.classList.remove("is-drop-target");
    this.dragInsertLine.hidden = true;
    this.dragGhost.hidden = true;
    this.drawer.setQueueDropIndicator(null);
    this.el.classList.remove("is-row-dragging");
  }

  private cancelDrag() {
    if (!this.drag) return;
    this.cleanupDragVisuals(this.drag);
    this.drag = null;
  }

  private async commitDragDrop(d: ActiveDragState) {
    // 1. Drop onto rail playlist -> Append in projected order
    if (d.hoverRailId) {
      const target = this.playlists.find((p) => p.id === d.hoverRailId);
      if (!target) return;
      const items = d.draggedRows.map(toPlaylistItemInput).filter((x): x is PlaylistItemInput => !!x);
      if (!items.length) return;
      const res = await this.runPlaylistMutation(
        target.id,
        { op: "append", items },
        {
          undoMessage: `Added ${items.length} track${items.length === 1 ? "" : "s"} to "${target.name}"`,
        },
      );
      if (res && res.inserted_count === 0) toast(`No tracks added to "${target.name}"`);
      return;
    }

    // 2. Drop onto Queue drawer -> Insert at anchor (never moves currently playing item)
    if (d.hoverQueueIndex != null) {
      const ids = d.draggedRows.map((r) => r.trackId).filter((id): id is string => !!id);
      if (!ids.length) {
        toast("Selected items are not playable", "error");
        return;
      }
      insertIntoQueueAt(ids, d.hoverQueueIndex);
      toast(`Inserted ${ids.length} track${ids.length === 1 ? "" : "s"} into Queue`);
      return;
    }

    // 3. Browser picks dropped on the open playlist
    if (d.fromBrowser) {
      const pl = this.activePlaylistSummary();
      if (!pl || d.hoverSelfInsertIndex == null) return;
      const items = d.draggedRows.map(toPlaylistItemInput).filter((x): x is PlaylistItemInput => !!x);
      await this.addItemsToPlaylist(pl, items, this.anchorsAfter(d.hoverSelfInsertIndex - 1));
      return;
    }

    // 4. Same-playlist reorder
    if (d.canReorderSelf && d.sourcePlaylistId && d.hoverSelfInsertIndex != null) {
      const movedSet = new Set(d.draggedRows.map((r) => r.key));
      // Preserve stored relative order of moved entries.
      const movedEntryIds = this.rows.filter((r) => movedSet.has(r.key)).map((r) => r.key);
      if (!movedEntryIds.length) return;

      // Resolve anchor `before_entry_id` skipping moved rows so anchor is never inside moved set.
      let anchorIdx = d.hoverSelfInsertIndex;
      while (anchorIdx < this.rows.length && movedSet.has(this.rows[anchorIdx].key)) {
        anchorIdx++;
      }
      const beforeEntryId = anchorIdx < this.rows.length ? this.rows[anchorIdx].key : null;

      // Skip pure no-op drops
      const currentNonMovedBeforeAnchor = this.rows
        .slice(0, anchorIdx)
        .filter((r) => !movedSet.has(r.key)).length;
      const currentOrder = this.rows.map((r) => r.key);
      const nextOrder: string[] = [];
      let inserted = false;
      for (const r of this.rows) {
        if (movedSet.has(r.key)) continue;
        if (beforeEntryId === r.key) {
          nextOrder.push(...movedEntryIds);
          inserted = true;
        }
        nextOrder.push(r.key);
      }
      if (!inserted) nextOrder.push(...movedEntryIds);
      const unchanged = nextOrder.length === currentOrder.length && nextOrder.every((k, idx) => k === currentOrder[idx]);
      if (unchanged && currentNonMovedBeforeAnchor >= 0) return;

      await this.runPlaylistMutation(
        d.sourcePlaylistId,
        { op: "move", entry_ids: movedEntryIds, before_entry_id: beforeEntryId },
        {
          expectedRevision: d.sourcePlaylistRev,
          undoMessage: `Reordered ${movedEntryIds.length} track${movedEntryIds.length === 1 ? "" : "s"}`,
        },
      );
    }
  }

  // -------------------------------------------------------------- context menu & submenu

  private bindMenu() {
    const sig = this.abortCtrl.signal;
    const close = () => this.closeMenu(false);
    document.addEventListener(
      "pointerdown",
      (e) => {
        const target = e.target as Node;
        if (!this.menu.hidden && !this.menu.contains(target) && !this.submenu.contains(target)) {
          this.closeMenu(false);
        }
      },
      { signal: sig },
    );
    this.viewport.addEventListener("scroll", close, { passive: true, signal: sig });
    window.addEventListener("blur", close, { signal: sig });

    const bindMenuKeys = (el: HTMLElement, isSub: boolean) => {
      el.addEventListener(
        "keydown",
        (e) => {
          const items = [...el.querySelectorAll<HTMLButtonElement>("button:not([disabled])")];
          const i = items.indexOf(document.activeElement as HTMLButtonElement);
          if (e.key === "ArrowDown") {
            items[(i + 1) % items.length]?.focus();
            e.preventDefault();
          } else if (e.key === "ArrowUp") {
            items[(i - 1 + items.length) % items.length]?.focus();
            e.preventDefault();
          } else if (isSub && e.key === "ArrowLeft") {
            this.closeSubmenu(true);
            e.preventDefault();
          }
        },
        { signal: sig },
      );
    };
    bindMenuKeys(this.menu, false);
    bindMenuKeys(this.submenu, true);
  }

  private closeSubmenu(restoreParentFocus = false) {
    escapeStack.remove("ctx-submenu");
    if (this.submenu.hidden) return;
    this.submenu.hidden = true;
    if (restoreParentFocus) {
      this.menu.querySelector<HTMLButtonElement>("[data-submenu='add-to-playlist']")?.focus({ preventScroll: true });
    }
  }

  // -------------------------------------------------------------- browser actions & clipboard

  /**
   * Adds `items` to `pl`: at the end, or before the first of `anchorCandidates` (entry ids in list
   * order after the insertion point) still in the playlist when the mutation runs.
   */
  private async addItemsToPlaylist(pl: PlaylistSummary, items: PlaylistItemInput[], anchorCandidates: readonly string[] = []) {
    if (!items.length) return;
    if (!pl.capabilities.can_append) {
      toast(`"${pl.name}" cannot be edited`, "error");
      return;
    }
    const n = items.length;
    const res = await this.runPlaylistMutation(
      pl.id,
      () => {
        const live = new Set((this.playlistDetails.get(pl.id)?.entries ?? []).map((e) => e.entry_id));
        const before = anchorCandidates.find((id) => live.has(id)) ?? null;
        return { op: "append", items, before_entry_id: before };
      },
      { undoMessage: `Added ${n.toLocaleString()} track${n === 1 ? "" : "s"} to "${pl.name}"` },
    );
    if (res && res.inserted_count === 0) toast(`No tracks added to "${pl.name}"`);
  }

  /**
   * Enter or double-click in the browser. With the Library open it plays the filtered list, as
   * before; with a playlist open it adds the picked tracks to that playlist; with Recently Played
   * or Incoming open (nothing to add to) it plays the picks.
   */
  private activateBrowser() {
    if (this.cascadeFiltersMain()) {
      this.playProjectedFrom(0);
      return;
    }
    const rows = this.browserTracks();
    if (!rows.length) return;
    const pl = this.activePlaylistSummary();
    if (pl?.capabilities.can_append) {
      void this.addItemsToPlaylist(pl, rows.map(toPlaylistItemInput).filter((x): x is PlaylistItemInput => !!x));
      return;
    }
    const playable = rows.filter((r) => r.trackId);
    if (playable.length) void playFrom(playable.map((r) => r.trackId!), 0, playable.map((r) => r.key));
  }

  private openBrowserMenu(x: number, y: number, vp: HTMLElement) {
    const rows = this.browserTracks();
    if (!rows.length) {
      toast("Pick a genre, artist or album first");
      return;
    }
    this.openCapabilityMenu(rows, rows[0], x, y, vp, "browser");
  }

  /** Ctrl+C: remembers the tracks for Ctrl+V and puts their file paths on the system clipboard. */
  private copyRows(rows: readonly ProjectedRow[], from: "table" | "browser"): number {
    const items = rows.map(toPlaylistItemInput).filter((x): x is PlaylistItemInput => !!x);
    if (!items.length) {
      if (from === "browser") toast("Pick a genre, artist or album first");
      return 0;
    }
    trackClipboard = items;
    void navigator.clipboard?.writeText(items.map((i) => i.locator).join("\n")).catch(() => undefined);
    toast(`Copied ${items.length.toLocaleString()} track${items.length === 1 ? "" : "s"} · Ctrl+V pastes into a playlist`);
    return items.length;
  }

  /** Ctrl+V: inserts the copied tracks into the open playlist after the focused row, or at the end. */
  private async pasteClipboard(anchorCandidates: readonly string[]) {
    const pl = this.activePlaylistSummary();
    if (!pl) {
      toast("Open a playlist to paste tracks into", "error");
      return;
    }
    if (!trackClipboard.length) {
      toast("Nothing copied yet: select tracks and press Ctrl+C");
      return;
    }
    await this.addItemsToPlaylist(pl, trackClipboard, anchorCandidates);
  }

  /**
   * Where a paste lands: before the first row after `index` that still exists when the paste
   * runs (rows being cut are skipped then), or at the end. Empty in a sorted/filtered view,
   * where the on-screen spot is not a stored spot.
   */
  private anchorsAfter(index: number): string[] {
    if (!this.canReorderInTable() || index < -1) return [];
    return this.rows.slice(index + 1).map((r) => r.entry?.entry_id).filter((id): id is string => !!id);
  }

  private pasteAnchor(): string[] {
    const i = this.focusedIndex();
    return i < 0 ? [] : this.anchorsAfter(i);
  }

  /** Removes exactly `rows` from the open playlist (Ctrl+X removes what it copied, nothing else). */
  private async removeRowsFromPlaylist(rows: readonly ProjectedRow[]) {
    const pl = this.activePlaylistSummary();
    if (!pl || !pl.capabilities.can_remove) return;
    const entryIds = rows.map((r) => r.entry?.entry_id).filter((id): id is string => !!id);
    if (!entryIds.length) return;
    await this.runPlaylistMutation(
      pl.id,
      { op: "remove", entry_ids: entryIds },
      { undoMessage: `Cut ${entryIds.length} track${entryIds.length === 1 ? "" : "s"} from "${pl.name}"` },
    );
  }

  private openAddToPlaylistSubmenu(anchorBtn: HTMLButtonElement, itemsToAdd: PlaylistItemInput[]) {
    this.submenu.textContent = "";
    const addBtn = (label: string, onClick: () => void, opts: { hint?: string; primary?: boolean } = {}) => {
      const b = h("button", `ctx-item${opts.primary ? " ctx-item-accent" : ""}`, { type: "button", role: "menuitem" });
      b.innerHTML = `<span class="ctx-label"></span><span class="ctx-hint"></span>`;
      (b.children[0] as HTMLElement).textContent = label;
      (b.children[1] as HTMLElement).textContent = opts.hint ?? "";
      b.addEventListener("click", () => {
        this.closeMenu(false);
        onClick();
      });
      this.submenu.append(b);
    };

    addBtn(
      "+ New Playlist…",
      () => void this.promptCreatePlaylist(itemsToAdd),
      { primary: true },
    );

    const editable = this.playlists.filter((p) => !p.hidden && p.capabilities.can_append);
    if (editable.length) {
      this.submenu.append(h("div", "ctx-sep", { role: "separator" }));
      for (const pl of editable) {
        addBtn(
          pl.name,
          () => {
            void this.runPlaylistMutation(
              pl.id,
              { op: "append", items: itemsToAdd },
              {
                undoMessage: `Added ${itemsToAdd.length} track${itemsToAdd.length === 1 ? "" : "s"} to "${pl.name}"`,
              },
            );
          },
          { hint: pl.item_count.toLocaleString() },
        );
      }
    }

    this.submenu.hidden = false;
    const ar = anchorBtn.getBoundingClientRect();
    const sr = this.submenu.getBoundingClientRect();
    const fitsRight = ar.right + sr.width + 8 <= window.innerWidth;
    const left = fitsRight ? ar.right + 2 : Math.max(8, ar.left - sr.width - 2);
    const top = Math.max(8, Math.min(window.innerHeight - sr.height - 8, ar.top));
    this.submenu.style.left = `${Math.round(left)}px`;
    this.submenu.style.top = `${Math.round(top)}px`;
    escapeStack.push("ctx-submenu", () => this.closeSubmenu(true));
  }

  private openRowContextMenu(x: number, y: number, trigger?: HTMLElement | null) {
    const selRows = this.selectedRowsInProjectedOrder();
    const focused = this.focusedRow() ?? selRows[0] ?? null;
    if (!focused) return;
    const targetRows = selRows.length ? selRows : [focused];
    const savedFocusKey = focused.key;
    const restoreFocus: FocusTarget = trigger ?? (() => this.restoreTableFocus(savedFocusKey));
    this.openCapabilityMenu(targetRows, focused, x, y, restoreFocus, "table");
  }

  private openCapabilityMenu(
    targetRows: ProjectedRow[],
    focused: ProjectedRow,
    x: number,
    y: number,
    restoreFocus: FocusTarget,
    origin: "table" | "browser",
  ) {
    this.closeSubmenu(false);
    this.menuRestoreFocus = restoreFocus;
    this.menu.textContent = "";

    const count = targetRows.length;
    const multi = count > 1;
    const playableIds = targetRows.map((r) => r.trackId).filter((id): id is string => !!id);
    const catalogTracks = targetRows
      .map((r) => r.track)
      .filter((t): t is Track => !!t && !t.id.startsWith("ext:"));
    const focusTrack = focused.track;
    const focusIsCatalog = !!focusTrack && !focusTrack.id.startsWith("ext:");
    const playlistInputs = targetRows.map(toPlaylistItemInput).filter((x): x is PlaylistItemInput => !!x);
    const activePl = this.activePlaylistSummary();

    // Deduplicated physical paths for file operations
    const physicalPaths = Array.from(
      new Set(
        targetRows
          .map((r) => r.track?.path ?? r.entry?.locator ?? "")
          .map((p) => p.trim())
          .filter(Boolean),
      ),
    );

    const addHeader = (text: string) => {
      const hdr = h("div", "ctx-header", { role: "presentation" });
      hdr.textContent = text;
      this.menu.append(hdr);
    };
    const item = (
      label: string,
      run: () => void,
      opts: { disabled?: boolean; hint?: string; checked?: boolean; danger?: boolean; keepFocus?: boolean } = {},
    ) => {
      const b = h("button", `ctx-item${opts.danger ? " ctx-item-danger" : ""}`, {
        type: "button",
        role: opts.checked == null ? "menuitem" : "menuitemcheckbox",
      });
      if (opts.checked != null) b.setAttribute("aria-checked", String(opts.checked));
      b.disabled = !!opts.disabled;
      b.innerHTML = `<span class="ctx-label"></span><span class="ctx-hint"></span>`;
      (b.children[0] as HTMLElement).textContent = label;
      (b.children[1] as HTMLElement).textContent = opts.hint ?? "";
      b.addEventListener("mouseenter", () => this.closeSubmenu(false));
      b.addEventListener("click", () => {
        // For atomic menu->modal transitions, close menu without bouncing focus back to the table.
        this.closeMenu(!opts.keepFocus);
        run();
      });
      this.menu.append(b);
      return b;
    };
    const sep = () => this.menu.append(h("div", "ctx-sep", { role: "separator" }));

    const fromBrowser = origin === "browser";
    if (fromBrowser) {
      addHeader(`${count.toLocaleString()} track${multi ? "s" : ""} in browser`);
      if (activePl?.capabilities.can_append) {
        item(`Add to "${activePl.name}"`, () => void this.addItemsToPlaylist(activePl, playlistInputs), {
          disabled: !playlistInputs.length,
          hint: "Enter",
        });
        sep();
      }
    } else if (multi) {
      addHeader(`${count.toLocaleString()} tracks selected`);
    }

    // Playback group
    item(
      multi ? `Play ${playableIds.length.toLocaleString()} Selected` : "Play Now",
      () => {
        if (multi || fromBrowser) {
          void playFrom(
            playableIds,
            0,
            targetRows.filter(r => r.trackId).map(r => r.key),
            fromBrowser ? { kind: "library" } : this.currentSessionSource(),
          );
        } else {
          const idx = this.keyToIndex.get(focused.key);
          if (idx != null) this.playProjectedFrom(idx);
          else if (focused.trackId) void playFrom([focused.trackId], 0);
        }
      },
      { disabled: !playableIds.length, hint: multi ? "" : "Enter" },
    );
    item(
      "Play Next",
      () => {
        enqueueAfterCurrent(playableIds);
        toast(multi ? `Queued ${playableIds.length} tracks up next` : `Queued next: ${focusTrack?.title ?? ""}`);
      },
      { disabled: !playableIds.length },
    );
    item(
      "Add to Queue",
      () => {
        appendToQueue(playableIds);
        toast(multi ? `Added ${playableIds.length} tracks to Queue` : `Added to Queue: ${focusTrack?.title ?? ""}`);
      },
      { disabled: !playableIds.length },
    );

    sep();

    // Playlist group
    const subTrigger = h("button", "ctx-item ctx-has-sub", {
      type: "button",
      role: "menuitem",
      "aria-haspopup": "menu",
      "data-submenu": "add-to-playlist",
    });
    subTrigger.disabled = !playlistInputs.length;
    subTrigger.innerHTML = `<span class="ctx-label">Add to Playlist</span><span class="ctx-hint">▸</span>`;
    subTrigger.addEventListener("mouseenter", () => {
      if (!subTrigger.disabled) this.openAddToPlaylistSubmenu(subTrigger, playlistInputs);
    });
    subTrigger.addEventListener("click", (e) => {
      e.stopPropagation();
      if (!subTrigger.disabled) {
        this.openAddToPlaylistSubmenu(subTrigger, playlistInputs);
        this.submenu.querySelector<HTMLButtonElement>("button:not([disabled])")?.focus({ preventScroll: true });
      }
    });
    subTrigger.addEventListener("keydown", (e) => {
      if (e.key === "ArrowRight" && !subTrigger.disabled) {
        e.preventDefault();
        this.openAddToPlaylistSubmenu(subTrigger, playlistInputs);
        this.submenu.querySelector<HTMLButtonElement>("button:not([disabled])")?.focus({ preventScroll: true });
      }
    });
    this.menu.append(subTrigger);

    item(multi ? `Copy ${count.toLocaleString()} Tracks` : "Copy Track", () => this.copyRows(targetRows, origin), {
      disabled: !playlistInputs.length,
      hint: "Ctrl+C",
    });
    if (!fromBrowser && activePl) {
      item(
        trackClipboard.length ? `Paste ${trackClipboard.length.toLocaleString()} Track${trackClipboard.length === 1 ? "" : "s"}` : "Paste",
        () => void this.pasteClipboard(this.pasteAnchor()),
        { disabled: !trackClipboard.length || !activePl.capabilities.can_append, hint: "Ctrl+V" },
      );
    }

    if (activePl && !fromBrowser) {
      if (activePl.capabilities.can_reorder && this.rows.length > 1) {
        item(
          multi ? `Sort ${count.toLocaleString()} Selected by Album / Track #` : "Sort Selected by Album / Track #",
          () => void this.sortSelectedByTrackOrder(activePl),
          { disabled: !multi, hint: multi ? "in place" : "select 2+" },
        );
      }
      item(
        multi ? `Remove ${count.toLocaleString()} from "${activePl.name}"` : `Remove from "${activePl.name}"`,
        () => void this.removeSelectedFromPlaylist(),
        { disabled: !activePl.capabilities.can_remove, hint: "Del", danger: true },
      );
    }

    sep();

    // File & Inspection group (foobar2000 essentials)
    item(
      "Open Containing Folder",
      () => {
        if (!physicalPaths.length) return;
        const parentFolders = new Set(
          physicalPaths.map((p) => {
            const norm = p.replace(/^file:\/\//i, "").replace(/\//g, "\\");
            const idx = norm.lastIndexOf("\\");
            return idx > 0 ? norm.slice(0, idx).toLowerCase() : norm.toLowerCase();
          }),
        );
        if (parentFolders.size > 5) {
          const ok = window.confirm(`Open ${parentFolders.size} separate Explorer windows?`);
          if (!ok) return;
        }
        void api
          .revealInFileManager(physicalPaths)
          .then((res) => {
            if (res.errors.length) toast(res.errors[0], "error");
          })
          .catch((e) => toast(`Reveal failed: ${e}`, "error"));
      },
      { disabled: !physicalPaths.length, hint: physicalPaths.length > 1 ? `${physicalPaths.length} files` : "" },
    );

    item(
      "Copy Artist – Title",
      () => {
        const lines = targetRows.map((r) =>
          r.track ? `${r.track.artist} – ${r.track.title}` : r.entry?.display_name ?? r.key,
        );
        void navigator.clipboard
          ?.writeText(lines.join("\n"))
          .then(() => toast(`Copied ${lines.length === 1 ? lines[0] : `${lines.length} titles`}`))
          .catch(() => toast("Clipboard unavailable", "error"));
      },
    );

    item(
      physicalPaths.length > 1 ? `Copy ${physicalPaths.length} File Paths` : "Copy File Path",
      () => {
        void navigator.clipboard
          ?.writeText(physicalPaths.join("\n"))
          .then(() => toast(`Copied ${physicalPaths.length === 1 ? "file path" : `${physicalPaths.length} paths`}`))
          .catch(() => toast("Clipboard unavailable", "error"));
      },
      { disabled: !physicalPaths.length },
    );

    const externalPaths = Array.from(
      new Set(
        targetRows
          .filter((r) => r.trackId?.startsWith("ext:"))
          .map((r) => r.track?.path ?? r.entry?.locator ?? "")
          .filter(Boolean),
      ),
    );
    sep();
    item(
      externalPaths.length > 1 ? `Move ${externalPaths.length} Files to Library…` : "Move to Library…",
      () => {
        this.onMoveToLibrary?.(externalPaths);
      },
      { disabled: !externalPaths.length, hint: externalPaths.length ? "not in library" : "external files only" },
    );
    const recyclePaths = [...new Set(targetRows.filter(r => r.track && r.track.cue_start_sample == null && r.entry?.cue_locator == null).map(r => r.track!.path).filter(Boolean))];
    item(
      recyclePaths.length > 1 ? `Move ${recyclePaths.length} Files to Recycle Bin…` : "Move to Recycle Bin…",
      () => {
        void this.recycleFiles(recyclePaths);
      },
      { disabled: !recyclePaths.length, danger: true, hint: recyclePaths.length ? "trash" : "no standalone files" },
    );

    item(
      "Find Tags…",
      () => this.taggerDialog.open(physicalPaths, restoreFocus),
      {
        keepFocus: true,
        disabled: !physicalPaths.length,
        hint: "MusicBrainz · Discogs",
      },
    );

    item(
      "Properties…",
      () => {
        // Inspect from focused entry first, followed by rest of selection for mixed-selection summary.
        const ordered: ProjectedRow[] = [focused, ...targetRows.filter((r) => r.key !== focused.key)];
        const inspectInputs: InspectTrackInput[] = ordered.map((r) => ({
          track_id: r.trackId,
          locator: r.track?.path ?? r.entry?.locator ?? null,
          cue_locator: r.entry?.cue_locator ?? null,
        }));
        const heading = multi
          ? `Properties — ${count.toLocaleString()} tracks selected`
          : `Properties — ${focusTrack ? `${focusTrack.artist} – ${focusTrack.title}` : focused.entry?.display_name ?? "Track"}`;
        this.propertiesModal.open(inspectInputs, heading, restoreFocus);
      },
      { keepFocus: true },
    );

    sep();

    // Sonic / Catalog capability group
    const cur = store.nowPlaying;
    const canBridge = !multi && focusIsCatalog && !!cur && cur.id !== focusTrack.id;
    item(
      "Bridge here from current song (8 tracks)",
      () => {
        if (focusTrack) void this.bridgeTo(focusTrack);
      },
      {
        disabled: !canBridge,
        hint: multi
          ? "single track"
          : !focusIsCatalog
            ? "catalog only"
            : cur
              ? cur.id === focusTrack?.id
                ? "current track"
                : "geodesic"
              : "nothing playing",
      },
    );

    if (this.onShowInGalaxy) {
      item(
        "Show in 3D Galaxy",
        () => {
          if (focusTrack) this.onShowInGalaxy?.(focusTrack.id);
        },
        {
          disabled: multi || !focusIsCatalog,
          hint: multi ? "single track" : focusIsCatalog ? "galaxy" : "catalog only",
        },
      );
    }

    item(
      "Start Auto DJ from track",
      () => {
        if (focusTrack) void startRadioFromTrack(focusTrack.id);
      },
      {
        disabled: multi || !focusIsCatalog,
        hint: multi ? "single track" : focusIsCatalog ? "dj" : "catalog only",
      },
    );

    item(
      multi ? `Save ${catalogTracks.length} to Sample Jar` : "Save to Sample Jar (Ableton)",
      () => {
        void Promise.all(catalogTracks.map((t) => api.stageRoulette(t.id, "track")))
          .then(() =>
            toast(
              catalogTracks.length === 1
                ? `Saved to Sample Jar: ${catalogTracks[0].title}`
                : `Saved ${catalogTracks.length} tracks to Sample Jar`,
            ),
          )
          .catch((e) => toast(`Sample Jar failed: ${e}`, "error"));
      },
      {
        disabled: !catalogTracks.length,
        hint: catalogTracks.length ? "roulette" : "catalog only",
      },
    );

    // Rating group (catalog tracks only)
    const applyRating = (stars: number | null) => {
      void Promise.all(
        catalogTracks.map(async (t) => {
          await api.rateTrack(t.id, stars);
          t.rating = stars;
        }),
      )
        .then(() => {
          this.table.invalidate();
          store.emit("nowplaying");
          const label = stars === 5 ? "Liked (5★)" : stars === 0.5 ? "Disliked (0.5★)" : "Cleared rating";
          toast(`${label}${catalogTracks.length > 1 ? ` · ${catalogTracks.length} tracks` : ""}`);
        })
        .catch((e) => toast(`Rating failed: ${e}`, "error"));
    };
    item("Rate: Like (5★)", () => applyRating(5), {
      disabled: !catalogTracks.length,
      checked: !multi && focusTrack?.rating != null && focusTrack.rating >= 4.5,
      hint: catalogTracks.length ? "" : "catalog only",
    });
    item("Rate: Dislike (0.5★)", () => applyRating(0.5), {
      disabled: !catalogTracks.length,
      checked: !multi && focusTrack?.rating != null && focusTrack.rating <= 0.5,
    });
    if (catalogTracks.some((t) => t.rating != null)) {
      item("Clear Rating", () => applyRating(null));
    }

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

    this.positionAndShowMenu(x, y, restoreFocus);
  }

  private openRailPlaylistMenu(pl: PlaylistSummary, x: number, y: number, trigger: HTMLElement) {
    this.closeSubmenu(false);
    this.menuRestoreFocus = trigger;
    this.menu.textContent = "";

    const item = (label: string, run: () => void, opts: { disabled?: boolean; danger?: boolean; hint?: string } = {}) => {
      const b = h("button", `ctx-item${opts.danger ? " ctx-item-danger" : ""}`, { type: "button", role: "menuitem" });
      b.disabled = !!opts.disabled;
      b.innerHTML = `<span class="ctx-label"></span><span class="ctx-hint"></span>`;
      (b.children[0] as HTMLElement).textContent = label;
      (b.children[1] as HTMLElement).textContent = opts.hint ?? "";
      b.addEventListener("click", () => {
        this.closeMenu(false);
        run();
      });
      this.menu.append(b);
    };

    item("+ New Playlist…", () => void this.promptCreatePlaylist());
    this.menu.append(h("div", "ctx-sep", { role: "separator" }));
    item("Rename…", () => {
      const next = window.prompt("Rename playlist:", pl.name)?.trim();
      if (!next || next === pl.name) return;
      void this.runPlaylistMutation(pl.id, { op: "rename", name: next }, { undoMessage: `Renamed to "${next}"` });
    });
    if (pl.capabilities.can_reset) {
      item(
        "Reset to Imported Source",
        () => {
          const ok = window.confirm(
            `Discard local edits to "${pl.name}" and revert to the live imported file? (Your foobar2000/M3U file is never modified.)`,
          );
          if (!ok) return;
          void this.runPlaylistMutation(pl.id, { op: "reset" }, { undoMessage: `Reset "${pl.name}" to imported source` });
        },
        { hint: pl.source_kind },
      );
    }
    if (pl.capabilities.can_hide) {
      item(
        "Hide Imported Playlist",
        () => {
          void this.runPlaylistMutation(pl.id, { op: "set_hidden", hidden: true }, { undoMessage: `Hid "${pl.name}"` });
        },
        { danger: true },
      );
    }
    if (pl.capabilities.can_delete) {
      item(
        "Delete Playlist",
        () => {
          const ok = window.confirm(`Permanently delete native playlist "${pl.name}"?`);
          if (!ok) return;
          void this.runPlaylistMutation(pl.id, { op: "delete" }).then((res) => {
            if (res) toast(`Deleted playlist "${pl.name}"`);
          });
        },
        { danger: true },
      );
    }

    this.positionAndShowMenu(x, y, trigger);
  }

  private positionAndShowMenu(x: number, y: number, restoreFocus: FocusTarget) {
    this.menu.hidden = false;
    const r = this.menu.getBoundingClientRect();
    const px = Math.min(x, window.innerWidth - r.width - 8);
    const py = Math.min(y, window.innerHeight - r.height - 8);
    this.menu.style.left = `${Math.max(8, px)}px`;
    this.menu.style.top = `${Math.max(8, py)}px`;
    this.menu.querySelector<HTMLButtonElement>("button:not([disabled])")?.focus({ preventScroll: true });
    escapeStack.push("ctxmenu", () => this.closeMenu(false), restoreFocus);
  }

  private closeMenu(restore = true) {
    this.closeSubmenu(false);
    escapeStack.remove("ctxmenu");
    if (this.menu.hidden) return;
    const focusInside = this.menu.contains(document.activeElement) || this.submenu.contains(document.activeElement);
    this.menu.hidden = true;
    const target = this.menuRestoreFocus;
    this.menuRestoreFocus = null;
    if (restore && focusInside) {
      if (typeof target === "function") target();
      else if (target && target.isConnected) target.focus({ preventScroll: true });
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

  /** Opens the context menu for the now-playing track (bottom-bar ⋮). */
  openMenuForNowPlaying(anchor: HTMLElement) {
    const t = store.nowPlaying;
    if (!t) return;
    const row: ProjectedRow = { key: t.id, trackId: t.id, track: t };
    const r = anchor.getBoundingClientRect();
    this.openCapabilityMenu([row], row, r.left, r.top - 8 - 280, anchor, "table");
  }
}
