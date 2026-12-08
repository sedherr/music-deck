// Read-only foobar2000-style Track Properties modal with off-thread stat/tag probing.

import {
  api,
  type InspectedTrackProperties,
  type InspectTrackInput,
  type TrackPropertiesReport,
} from "../api";
import { createLatestRunner, escapeStack, type FocusTarget } from "../dom";
import { fmtTime, toast } from "../store";

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);

function fmtBytes(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes)) return "—";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function fmtDate(iso: string | null | undefined): string {
  if (!iso) return "—";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

export class PropertiesModal {
  private backdrop: HTMLElement;
  private titleEl: HTMLElement;
  private bodyEl: HTMLElement;
  private closeBtn: HTMLButtonElement;
  private runner = createLatestRunner();
  private abortCtrl = new AbortController();
  private restoreFocus: FocusTarget = null;

  constructor() {
    this.backdrop = document.createElement("div");
    this.backdrop.className = "prop-backdrop";
    this.backdrop.hidden = true;
    this.backdrop.innerHTML = `
      <div class="prop-modal" role="dialog" aria-modal="true" aria-labelledby="prop-title">
        <div class="prop-head">
          <div class="prop-head-text">
            <h2 class="prop-title" id="prop-title">Properties</h2>
            <span class="prop-sub" id="prop-sub">Read-only file &amp; tag inspection</span>
          </div>
          <button type="button" class="ibtn prop-close" id="prop-close" aria-label="Close properties">✕</button>
        </div>
        <div class="prop-body" id="prop-body"></div>
        <div class="prop-foot">
          <span class="prop-hint">Read-only · D:\\Music archive is never modified</span>
          <button type="button" class="crate-btn crate-btn-primary" id="prop-done">Close</button>
        </div>
      </div>
    `;
    this.titleEl = this.backdrop.querySelector("#prop-title")!;
    this.bodyEl = this.backdrop.querySelector("#prop-body")!;
    this.closeBtn = this.backdrop.querySelector("#prop-close")!;
    document.body.append(this.backdrop);

    const sig = this.abortCtrl.signal;
    this.closeBtn.addEventListener("click", () => this.close(true), { signal: sig });
    this.backdrop.querySelector("#prop-done")?.addEventListener("click", () => this.close(true), { signal: sig });
    this.backdrop.addEventListener(
      "pointerdown",
      (e) => {
        if (e.target === this.backdrop) this.close(true);
      },
      { signal: sig },
    );
  }

  open(items: InspectTrackInput[], heading: string, restoreFocus: FocusTarget) {
    if (!items.length) return;
    this.restoreFocus = restoreFocus;
    this.titleEl.textContent = heading;
    this.bodyEl.innerHTML = `<div class="prop-loading">Inspecting ${items.length.toLocaleString()} ${items.length === 1 ? "item" : "items"}…</div>`;
    this.backdrop.hidden = false;
    this.closeBtn.focus({ preventScroll: true });

    escapeStack.push("properties-modal", () => this.close(false), restoreFocus);

    const run = this.runner.next();
    void api
      .inspectTrackProperties(items)
      .then((report) => {
        if (!run.isCurrent() || this.backdrop.hidden) return;
        this.renderReport(report);
      })
      .catch((err) => {
        if (!run.isCurrent() || this.backdrop.hidden) return;
        this.bodyEl.innerHTML = `<div class="prop-error">Failed to inspect properties: ${esc(err)}</div>`;
      });
  }

  close(restore = false) {
    this.runner.cancelAll();
    escapeStack.remove("properties-modal");
    if (this.backdrop.hidden) return;
    this.backdrop.hidden = true;
    const target = this.restoreFocus;
    this.restoreFocus = null;
    if (restore) {
      if (typeof target === "function") target();
      else if (target && target.isConnected) target.focus({ preventScroll: true });
    }
  }

  destroy() {
    this.close(false);
    this.abortCtrl.abort();
    this.backdrop.remove();
  }

  private renderReport(report: TrackPropertiesReport) {
    const { items, summary } = report;
    const parts: string[] = [];

    if (summary.total_entries > 1) {
      const codecStr = Object.entries(summary.codecs)
        .sort((a, b) => b[1] - a[1])
        .map(([k, v]) => `${k} (${v})`)
        .join(", ");
      parts.push(`
        <section class="prop-section">
          <div class="prop-sec-title">Selection Summary (${summary.total_entries.toLocaleString()} entries)</div>
          <dl class="prop-grid">
            <dt>Unique files</dt><dd class="num-tabular">${summary.unique_files.toLocaleString()} (${summary.existing_files.toLocaleString()} present${summary.missing_files ? `, ${summary.missing_files.toLocaleString()} missing` : ""})</dd>
            <dt>Total duration</dt><dd class="num-tabular">${fmtTime(summary.total_duration_ms)}</dd>
            <dt>Total size</dt><dd class="num-tabular">${fmtBytes(summary.total_size_bytes)}</dd>
            <dt>Folders</dt><dd class="num-tabular">${summary.unique_folders.toLocaleString()}</dd>
            <dt>Formats</dt><dd>${esc(codecStr || "—")}</dd>
          </dl>
        </section>
      `);
    }

    const focus: InspectedTrackProperties | undefined = items[0];
    if (focus) {
      const rateStr = focus.sample_rate ? `${(focus.sample_rate / 1000).toFixed(1)} kHz` : null;
      const bitStr = focus.bit_depth ? `${focus.bit_depth}-bit` : null;
      const chStr = focus.channels ? (focus.channels === 2 ? "Stereo (2ch)" : focus.channels === 1 ? "Mono (1ch)" : `${focus.channels}ch`) : null;
      const fmtLine = [focus.codec, bitStr, rateStr, chStr, focus.bitrate_kbps ? `${focus.bitrate_kbps} kbps` : null]
        .filter(Boolean)
        .join(" · ");
      const cueLine =
        focus.cue_locator || focus.cue_start_sample != null
          ? [
              focus.cue_locator ? `Subsong #${focus.cue_locator}` : null,
              focus.cue_start_sample != null
                ? `samples ${focus.cue_start_sample.toLocaleString()}..${focus.cue_end_sample != null ? focus.cue_end_sample.toLocaleString() : "EOF"}`
                : null,
            ]
              .filter(Boolean)
              .join(" · ")
          : null;

      parts.push(`
        <section class="prop-section">
          <div class="prop-sec-title">${summary.total_entries > 1 ? "Focused Track Metadata" : "Metadata"}</div>
          <dl class="prop-grid">
            <dt>Title</dt><dd>${esc(focus.title ?? "—")}</dd>
            <dt>Artist</dt><dd>${esc(focus.artist ?? "—")}</dd>
            <dt>Album</dt><dd>${esc(focus.album ?? "—")}</dd>
            <dt>Album Artist</dt><dd>${esc(focus.album_artist ?? "—")}</dd>
            <dt>Track / Disc</dt><dd class="num-tabular">${esc(
              [focus.track_no != null ? `#${focus.track_no}` : null, focus.disc_no != null ? `Disc ${focus.disc_no}` : null]
                .filter(Boolean)
                .join(" · ") || "—",
            )}</dd>
            <dt>Date / Genre</dt><dd>${esc([focus.year != null ? String(focus.year) : null, focus.genre].filter(Boolean).join(" · ") || "—")}</dd>
            ${focus.comment ? `<dt>Comment</dt><dd>${esc(focus.comment)}</dd>` : ""}
          </dl>
        </section>
        <section class="prop-section">
          <div class="prop-sec-title">Technical &amp; Location</div>
          <dl class="prop-grid">
            <dt>Status</dt><dd><span class="prop-badge prop-badge-${esc(focus.resolution)}">${esc(focus.resolution)}</span>${
              focus.exists ? "" : " · file not found on disk"
            }</dd>
            <dt>Audio</dt><dd class="num-tabular">${esc(fmtLine || "—")}</dd>
            <dt>Duration</dt><dd class="num-tabular">${focus.duration_ms != null ? fmtTime(focus.duration_ms) : "—"}</dd>
            <dt>File size</dt><dd class="num-tabular">${fmtBytes(focus.file_size_bytes)}</dd>
            <dt>Modified</dt><dd class="num-tabular">${esc(fmtDate(focus.modified_at))}</dd>
            ${cueLine ? `<dt>CUE span</dt><dd class="num-tabular">${esc(cueLine)}</dd>` : ""}
            <dt>Location</dt>
            <dd class="prop-path-cell">
              <code class="prop-path">${esc(focus.display_path || "—")}</code>
              <div class="prop-path-actions">
                ${focus.display_path ? `<button type="button" class="crate-btn" id="prop-copy-path">Copy Path</button>` : ""}
                ${focus.exists && focus.display_path ? `<button type="button" class="crate-btn" id="prop-reveal">Open Containing Folder</button>` : ""}
              </div>
            </dd>
          </dl>
          ${focus.error ? `<div class="prop-warn">${esc(focus.error)}</div>` : ""}
        </section>
      `);
    }

    this.bodyEl.innerHTML = parts.join("");

    if (focus?.display_path) {
      this.bodyEl.querySelector("#prop-copy-path")?.addEventListener("click", () => {
        void navigator.clipboard
          ?.writeText(focus.display_path)
          .then(() => toast("Copied file path"))
          .catch(() => toast("Clipboard unavailable", "error"));
      });
      this.bodyEl.querySelector("#prop-reveal")?.addEventListener("click", () => {
        void api
          .revealInFileManager([focus.display_path])
          .then((res) => {
            if (res.errors.length) toast(res.errors[0], "error");
          })
          .catch((e) => toast(`Reveal failed: ${e}`, "error"));
      });
    }
  }
}
