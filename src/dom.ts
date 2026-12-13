// Shared DOM interaction physics, async race guards, LIFO Escape stack, and UI persistence.

export interface ScrubCallbacks {
  canStart?: (e: PointerEvent) => boolean;
  onStart: (clientX: number, clientY: number, e: PointerEvent) => void;
  onMove: (clientX: number, clientY: number, isDragging: boolean) => void;
  onCommit: (clientX: number, clientY: number, wasClick: boolean) => void;
  onCancel: () => void;
}

/**
 * Complete pointer-capture scrubber / platter lifecycle:
 * primary button only, respects aria-disabled, captures pointer,
 * commits on pointerup, and rolls back (never commits) on pointercancel / lostpointercapture.
 */
export function bindPointerScrub(el: HTMLElement, cb: ScrubCallbacks, dragPx = 3): () => void {
  let pid: number | null = null;
  let sx = 0;
  let sy = 0;
  let dragged = false;

  const reset = () => {
    const id = pid;
    pid = null;
    dragged = false;
    el.classList.remove("is-dragging");
    if (id !== null && el.hasPointerCapture(id)) {
      el.releasePointerCapture(id);
    }
  };

  const onDown = (e: PointerEvent) => {
    if (e.button !== 0 || el.getAttribute("aria-disabled") === "true" || (cb.canStart && !cb.canStart(e))) return;
    e.preventDefault();
    pid = e.pointerId;
    sx = e.clientX;
    sy = e.clientY;
    dragged = false;
    el.setPointerCapture(pid);
    cb.onStart(sx, sy, e);
  };

  const onMove = (e: PointerEvent) => {
    if (e.pointerId !== pid) return;
    if (!dragged && Math.hypot(e.clientX - sx, e.clientY - sy) >= dragPx) {
      dragged = true;
      el.classList.add("is-dragging");
    }
    cb.onMove(e.clientX, e.clientY, dragged);
  };

  const onUp = (e: PointerEvent) => {
    if (e.pointerId !== pid) return;
    const wasClick = !dragged;
    reset();
    cb.onCommit(e.clientX, e.clientY, wasClick);
  };

  const onAbort = (e: PointerEvent) => {
    if (e.pointerId !== pid) return;
    reset();
    cb.onCancel();
  };

  el.addEventListener("pointerdown", onDown);
  el.addEventListener("pointermove", onMove);
  el.addEventListener("pointerup", onUp);
  el.addEventListener("pointercancel", onAbort);
  el.addEventListener("lostpointercapture", onAbort);
  return () => {
    el.removeEventListener("pointerdown", onDown);
    el.removeEventListener("pointermove", onMove);
    el.removeEventListener("pointerup", onUp);
    el.removeEventListener("pointercancel", onAbort);
    el.removeEventListener("lostpointercapture", onAbort);
  };
}

/** Monotonic sequence + AbortController guard so stale async completions drop cleanly. */
export function createLatestRunner() {
  let seq = 0;
  let ctrl: AbortController | null = null;
  return {
    next() {
      ctrl?.abort();
      const myCtrl = (ctrl = new AbortController());
      const mySeq = ++seq;
      return {
        seq: mySeq,
        signal: myCtrl.signal,
        isCurrent: () => mySeq === seq && !myCtrl.signal.aborted,
      };
    },
    cancelAll() {
      seq++;
      ctrl?.abort();
      ctrl = null;
    },
  };
}

/** Per-filter-signature virtual scroll & selection memory. */
export class ScrollMemory {
  private map = new Map<string, { scrollTop: number; selectedId: string | null }>();

  save(key: string, scrollTop: number, selectedId: string | null) {
    this.map.set(key, { scrollTop, selectedId });
  }

  restore(key: string) {
    return this.map.get(key);
  }
}

export function persistJson<T extends Record<string, unknown>>(key: string, fallback: T) {
  return {
    load(): T {
      try {
        const raw = localStorage.getItem(key);
        return raw ? { ...fallback, ...(JSON.parse(raw) as Partial<T>) } : { ...fallback };
      } catch {
        return { ...fallback };
      }
    },
    save(patch: Partial<T>) {
      try {
        localStorage.setItem(key, JSON.stringify({ ...this.load(), ...patch }));
      } catch {
        /* ignore storage quota errors */
      }
    },
  };
}

export const isEditableTarget = (el: EventTarget | null): boolean =>
  el instanceof HTMLElement &&
  el.matches('input:not([type="range"]):not([type="checkbox"]), textarea, select, [contenteditable], [role="combobox"], [role="listbox"]');

export type FocusTarget = HTMLElement | (() => void) | null;

export interface EscapeStack {
  push(id: string, close: () => void, restoreFocus?: FocusTarget): void;
  remove(id: string): void;
  has(id: string): boolean;
}

export function createEscapeStack(): EscapeStack {
  const stack: { id: string; close: () => void; restoreFocus?: FocusTarget }[] = [];
  window.addEventListener(
    "keydown",
    (e) => {
      if (e.key !== "Escape" || !stack.length) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      const top = stack.pop()!;
      top.close();
      if (typeof top.restoreFocus === "function") {
        top.restoreFocus();
      } else if (top.restoreFocus && top.restoreFocus.isConnected) {
        top.restoreFocus.focus({ preventScroll: true });
      }
    },
    { capture: true },
  );
  return {
    push(id: string, close: () => void, restoreFocus?: FocusTarget) {
      const i = stack.findIndex((x) => x.id === id);
      if (i >= 0) stack.splice(i, 1);
      stack.push({ id, close, restoreFocus });
    },
    remove(id: string) {
      const i = stack.findIndex((x) => x.id === id);
      if (i >= 0) stack.splice(i, 1);
    },
    has(id: string) {
      return stack.some((x) => x.id === id);
    },
  };
}

/** App-wide LIFO Escape stack shared by context menu, search listbox, and Galaxy overlays. */
export const escapeStack = createEscapeStack();

export type RowDensity = 26 | 30 | 34;

export interface UiPrefs {
  activeTab: number;
  facetMode: "genre" | "scene" | "label";
  artistMode: "moniker" | "creator";
  albumMode: "all" | "gems";
  sortKey: string | null;
  sortDir: 1 | -1;
  optionalCols: boolean;
  followPlaying: boolean;
  rowHeight: RowDensity;
  drawerOpen: boolean;
  drawerTab: "queue" | "inspector";
  drawerWidth: number;
  railWidth: number;
  surpriseScope: "library" | "filter";
  preferredDevice: string | null;
  galaxyPalette: "starlight" | "harmonic" | "biolum" | "thermal";
  galaxyAudition: boolean;
  /** Reopen the last playlist/track (stopped) on startup, like foobar2000. */
  restoreSession: boolean;
  mobileStep3Done?: boolean;
  mobileStep4Done?: boolean;
  [key: string]: unknown;
}

export const uiPrefs = persistJson<UiPrefs>("music-deck:ui:v1", {
  activeTab: 0,
  facetMode: "genre",
  artistMode: "moniker",
  albumMode: "all",
  sortKey: null,
  sortDir: 1,
  optionalCols: false,
  followPlaying: true,
  rowHeight: 26,
  drawerOpen: false,
  drawerTab: "inspector",
  drawerWidth: 312,
  railWidth: 256,
  surpriseScope: "library",
  preferredDevice: null,
  galaxyPalette: "starlight",
  galaxyAudition: true,
  restoreSession: true,
});

/** Creates an element with an optional class and attributes. */
export const h = <K extends keyof HTMLElementTagNameMap>(tag: K, cls = "", attrs: Record<string, string> = {}) => {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
};
