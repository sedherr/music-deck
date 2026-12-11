// Fixed-row-height virtualized list used by the Library table.

import { h } from "../dom";
import { computeRangeBottomScrollTop } from "../playlistOps";

const OVERSCAN = 6;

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
