// Auto-tagger dialog (v0.5.7 Step 1): search MusicBrainz/Discogs → pick a release → per-file,
// per-field diff → Apply (in-place tag edits, journaled) → Undo from the toast, or later from
// the banner this dialog shows when the selected files hold tags it wrote earlier.

import {
  api,
  type ReleaseCandidate,
  type TagApplyFile,
  type TagField,
  type TagPreview,
  type TagUndoCandidate,
} from "../api";
import { createLatestRunner, escapeStack, type FocusTarget } from "../dom";
import { store, toast, toastAction } from "../store";
import {
  fmtTrackLength,
  selectedTagEdits,
  TAG_FIELD_LABELS,
  tagChangeKey,
  tagPathKey,
  undoBannerText,
} from "../tagOps";

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);
const baseName = (p: string) => p.split(/[\\/]/).pop() ?? p;
const WRITING = "Writing tags…";

export class TaggerDialog {
  private backdrop = document.createElement("div");
  private body: HTMLElement;
  private applyBtn: HTMLButtonElement;
  private runner = createLatestRunner();
  private restoreFocus: FocusTarget = null;

  private paths: string[] = [];
  private artist = "";
  private album = "";
  private candidates: ReleaseCandidate[] = [];
  private searchErrors: string[] = [];
  private discogsEnabled = false;
  private preview: TagPreview | null = null;
  /** Earlier tag operations Undo would still accept on the selected files (newest first). */
  private undoCands: TagUndoCandidate[] = [];
  /** `tagChangeKey(path, field)` keys the user unchecked. */
  private excluded = new Set<string>();
  private excludedFiles = new Set<string>();
  private busy: string | null = null;
  /** Bumped on every open: async completions from an earlier session must not touch this one. */
  private session = 0;
  private unsubNowPlaying: (() => void) | null = null;

  constructor() {
    this.backdrop.className = "prop-backdrop";
    this.backdrop.hidden = true;
    this.backdrop.innerHTML = `
      <div class="prop-modal tagger-modal" role="dialog" aria-modal="true" aria-labelledby="tagger-title">
        <div class="prop-head">
          <div class="prop-head-text">
            <h2 class="prop-title" id="tagger-title">Find Tags</h2>
            <span class="prop-sub">MusicBrainz${" "}· Discogs · edits tags in place, never renames or moves files</span>
          </div>
          <button type="button" class="ibtn prop-close" data-act="close" aria-label="Close">✕</button>
        </div>
        <div class="prop-body tagger-body"></div>
        <div class="prop-foot">
          <span class="prop-hint">Undo restores the previous tags. Library tracks need a stable FLAC ID (others: Step 2).</span>
          <button type="button" class="crate-btn" data-act="close">Cancel</button>
          <button type="button" class="crate-btn crate-btn-primary" data-act="apply" disabled>Apply</button>
        </div>
      </div>`;
    this.body = this.backdrop.querySelector(".tagger-body")!;
    this.applyBtn = this.backdrop.querySelector('[data-act="apply"]')!;
    document.body.append(this.backdrop);
    this.backdrop.addEventListener("click", (e) => {
      const t = e.target as HTMLElement;
      const act = t.closest<HTMLElement>("[data-act]")?.dataset.act;
      if (this.busy === WRITING && act) return; // no close / re-apply / navigation mid-write
      if (act === "close") this.close(true);
      else if (act === "apply") void this.apply();
      else if (act === "search") void this.search();
      else if (act === "undo-prev" && !this.busy) void this.undoPrevious(t.closest<HTMLElement>("[data-op]")?.dataset.op);
      else if (act === "back") {
        this.preview = null;
        this.render();
      }
      const pick = t.closest<HTMLElement>("[data-pick]");
      if (pick && !this.busy) void this.pick(Number(pick.dataset.pick));
    });
    this.backdrop.addEventListener("change", (e) => {
      const el = e.target as HTMLInputElement;
      if (el.dataset.file != null) {
        const path = this.preview?.files[Number(el.dataset.file)]?.path;
        if (path) el.checked ? this.excludedFiles.delete(path) : this.excludedFiles.add(path);
      } else if (el.dataset.key) {
        el.checked ? this.excluded.delete(el.dataset.key) : this.excluded.add(el.dataset.key);
      }
      this.updateApply();
    });
    this.backdrop.addEventListener("pointerdown", (e) => {
      if (e.target === this.backdrop) this.close(true);
    });
    this.backdrop.addEventListener("keydown", (e) => {
      const id = (e.target as HTMLElement).id;
      if (e.key === "Enter" && (id === "tagger-artist" || id === "tagger-album") && !this.busy) {
        e.preventDefault();
        void this.search();
      }
    });
  }

  open(paths: string[], restoreFocus: FocusTarget) {
    const unique = [...new Set(paths.filter(Boolean))];
    if (!unique.length) return;
    if (this.busy === WRITING) {
      toast("Still writing tags: try again in a moment");
      return;
    }
    this.session++;
    this.paths = unique;
    this.restoreFocus = restoreFocus;
    this.artist = this.album = "";
    this.candidates = [];
    this.preview = null;
    this.undoCands = [];
    this.excluded.clear();
    this.excludedFiles.clear();
    this.body.innerHTML = ""; // drop the previous session's search inputs
    this.backdrop.hidden = false;
    escapeStack.push("tagger-dialog", () => this.close(false), restoreFocus);
    // The playing file is excluded from Apply; keep that in step with playback while open.
    this.unsubNowPlaying?.();
    this.unsubNowPlaying = store.sub("nowplaying", () => {
      if (this.preview && !this.busy) this.render();
    });
    void this.search();
    void this.loadUndoCandidates();
  }

  private async loadUndoCandidates() {
    const session = this.session;
    let cands: TagUndoCandidate[] = [];
    try {
      cands = await api.taggerUndoCandidates(this.paths);
    } catch {
      // No banner when the catalog/journals can't be read; the search still works.
    }
    if (session !== this.session || this.backdrop.hidden) return;
    this.undoCands = cands;
    if (!this.busy && !this.preview) this.render();
  }

  /** Restores the earlier tags on just the selected files that operation can restore. */
  private async undoPrevious(op: string | undefined) {
    const cand = this.undoCands.find((c) => c.operation_id === op);
    if (!cand) return;
    const session = this.session;
    this.busy = WRITING;
    this.render();
    try {
      const u = await api.taggerUndo(cand.operation_id, cand.paths);
      if (u.applied) store.emit("incoming");
      toast(`Restored previous tags on ${u.applied} file${u.applied === 1 ? "" : "s"}`);
      if (u.halted) toast("Undo stopped: a file could not be restored; its original is kept in the tag journal folder.", "error");
      else if (u.errors.length) toast(u.errors[0], "error");
    } catch (e) {
      toast(`Tag undo failed: ${e}`, "error");
    }
    this.busy = null;
    if (session !== this.session) return;
    this.render();
    await this.loadUndoCandidates();
  }

  /** Closing is refused while tags are being written (the result must land in this dialog). */
  close(restore = false, force = false) {
    if (this.busy === WRITING && !force) return;
    this.unsubNowPlaying?.();
    this.unsubNowPlaying = null;
    this.runner.cancelAll();
    escapeStack.remove("tagger-dialog");
    if (this.backdrop.hidden) return;
    this.backdrop.hidden = true;
    this.busy = null;
    const target = this.restoreFocus;
    this.restoreFocus = null;
    if (restore) {
      if (typeof target === "function") target();
      else if (target && target.isConnected) target.focus({ preventScroll: true });
    }
  }

  private async search() {
    const a = this.body.querySelector<HTMLInputElement>("#tagger-artist")?.value;
    const b = this.body.querySelector<HTMLInputElement>("#tagger-album")?.value;
    const run = this.runner.next();
    this.busy = "Searching MusicBrainz and Discogs…";
    this.render();
    try {
      const res = await api.taggerSearch(this.paths, a ?? null, b ?? null);
      if (!run.isCurrent()) return;
      this.artist = res.artist;
      this.album = res.album;
      this.candidates = res.candidates;
      this.searchErrors = res.errors;
      this.discogsEnabled = res.discogs_enabled;
    } catch (e) {
      if (!run.isCurrent()) return;
      this.candidates = [];
      this.searchErrors = [String(e)];
    }
    this.busy = null;
    this.render();
  }

  private async pick(i: number) {
    const cand = this.candidates[i];
    if (!cand) return;
    const run = this.runner.next();
    this.busy = `Loading ${cand.source === "discogs" ? "Discogs" : "MusicBrainz"} release…`;
    this.render();
    try {
      const release = await api.taggerRelease(cand.source, cand.id);
      if (!run.isCurrent()) return;
      this.busy = "Reading current tags…";
      this.render();
      const preview = await api.taggerPreview(this.paths, release);
      if (!run.isCurrent()) return;
      this.preview = preview;
      this.excluded.clear();
      this.excludedFiles.clear();
    } catch (e) {
      if (!run.isCurrent()) return;
      toast(`Could not load release: ${e}`, "error");
    }
    this.busy = null;
    this.render();
  }

  private edits(): TagApplyFile[] {
    if (!this.preview) return [];
    return selectedTagEdits(this.preview.files, this.excludedFiles, this.excluded).filter(
      (f) => !this.isPlaying(f.path),
    );
  }

  private isPlaying(path: string) {
    const p = store.nowPlaying?.path;
    return !!p && tagPathKey(p) === tagPathKey(path);
  }

  private updateApply() {
    const edits = this.edits();
    const fields = edits.reduce((n, f) => n + Object.keys(f.set).length, 0);
    this.applyBtn.disabled = !!this.busy || !edits.length;
    this.applyBtn.textContent = edits.length
      ? `Apply ${fields} change${fields === 1 ? "" : "s"} to ${edits.length} file${edits.length === 1 ? "" : "s"}`
      : "Apply";
  }

  private async apply() {
    const edits = this.edits();
    if (!edits.length || !this.preview) return;
    const release = this.preview.release;
    const session = this.session;
    this.busy = WRITING;
    this.render();
    try {
      const res = await api.taggerApply(edits, release.source, release.id, `${release.artist} – ${release.title}`);
      this.busy = null;
      if (session === this.session) this.close(true, true);
      if (res.applied) store.emit("incoming"); // Incoming rows show the new tags
      if (res.halted) {
        toast(
          "Tagging stopped: a file could not be restored after a failed write. Its original is kept in the tag journal folder.",
          "error",
        );
      }
      const msg = `Tagged ${res.applied} file${res.applied === 1 ? "" : "s"}${
        res.skipped ? `, skipped ${res.skipped}` : ""
      }${res.failed ? `, ${res.failed} failed` : ""}`;
      if (res.errors.length) toast(res.errors[0], "error");
      if (res.undo_available) {
        toastAction({
          message: msg,
          durationMs: 12000,
          onUndo: async () => {
            try {
              const u = await api.taggerUndo(res.operation_id);
              if (u.applied) store.emit("incoming");
              toast(`Restored previous tags on ${u.applied} file${u.applied === 1 ? "" : "s"}`);
              if (u.halted) toast("Undo stopped: a file could not be restored; its original is kept in the tag journal folder.", "error");
              else if (u.errors.length) toast(u.errors[0], "error");
            } catch (e) {
              toast(`Tag undo failed: ${e}`, "error");
            }
          },
        });
      } else {
        toast(msg, res.failed ? "error" : "info");
      }
    } catch (e) {
      this.busy = null;
      if (session === this.session) this.render();
      toast(`Tagging failed: ${e}`, "error");
    }
  }

  private render() {
    const head = `
      <div class="tagger-search">
        <input id="tagger-artist" class="settings-input" placeholder="Artist" value="${esc(this.artist)}" />
        <input id="tagger-album" class="settings-input" placeholder="Album" value="${esc(this.album)}" />
        <button type="button" class="crate-btn" data-act="search" ${this.busy ? "disabled" : ""}>Search</button>
      </div>`;
    if (this.busy) {
      this.body.innerHTML = `${head}<div class="prop-loading" role="status">${esc(this.busy)}</div>`;
      this.updateApply();
      return;
    }
    if (this.preview) {
      this.body.innerHTML = this.renderPreview(this.preview);
      this.updateApply();
      return;
    }
    const notes = [
      ...this.searchErrors.map((e) => `<div class="prop-error">${esc(e)}</div>`),
      this.discogsEnabled
        ? ""
        : `<div class="prop-hint">Discogs is off: add a personal access token in Settings → Tagging.</div>`,
    ].join("");
    const rows = this.candidates.length
      ? this.candidates
          .map(
            (c, i) => `
          <button type="button" class="tagger-cand" data-pick="${i}">
            <span class="tagger-score num-tabular">${Math.round(c.score)}</span>
            <span class="tagger-src tagger-src-${c.source}">${c.source === "discogs" ? "Discogs" : "MB"}</span>
            <span class="tagger-cand-main"><strong>${esc(c.artist)}</strong> – ${esc(c.title)}</span>
            <span class="tagger-cand-meta">${esc(
              [c.year, c.country, c.label, c.catalog_no, c.format, c.track_count != null ? `${c.track_count} tracks` : null]
                .filter(Boolean)
                .join(" · "),
            )}</span>
          </button>`,
          )
          .join("")
      : `<div class="prop-hint">No releases found. Adjust artist/album and search again.</div>`;
    const undo = this.undoCands
      .map(
        (c) => `<div class="tagger-undo" role="status" data-op="${esc(c.operation_id)}">
          <span>${esc(undoBannerText(c, this.paths.length))}</span>
          <button type="button" class="crate-btn" data-act="undo-prev">Undo tag changes</button>
        </div>`,
      )
      .join("");
    this.body.innerHTML = `${undo}${head}${notes}<div class="tagger-list">${rows}</div>
      <div class="prop-hint">${this.paths.length} file${this.paths.length === 1 ? "" : "s"} selected</div>`;
    this.updateApply();
  }

  private renderPreview(p: TagPreview) {
    const r = p.release;
    const files = p.files
      .map((f, i) => {
        const playing = this.isPlaying(f.path);
        const fileOn = f.taggable && !this.excludedFiles.has(f.path) && !playing;
        const reason = playing ? "Playing now: stop playback to tag this file" : f.reason;
        const changes = f.changes.length
          ? f.changes
              .map((c) => {
                const key = tagChangeKey(f.path, c.field);
                return `<label class="tagger-change">
                  <input type="checkbox" data-key="${esc(key)}" ${!this.excluded.has(key) ? "checked" : ""} ${fileOn ? "" : "disabled"} />
                  <span class="tagger-field">${esc(TAG_FIELD_LABELS[c.field as TagField] ?? c.field)}</span>
                  <span class="tagger-old">${esc(c.current ?? "—")}</span>
                  <span class="tagger-arrow">→</span>
                  <span class="tagger-new">${esc(c.proposed)}</span>
                </label>`;
              })
              .join("")
          : `<div class="prop-hint">${f.taggable ? "Already matches this release" : ""}</div>`;
        return `<section class="tagger-file${fileOn ? "" : " is-off"}">
          <label class="tagger-file-head">
            <input type="checkbox" data-file="${i}" ${fileOn ? "checked" : ""} ${f.taggable && !playing ? "" : "disabled"} />
            <span class="tagger-fname" title="${esc(f.path)}">${esc(baseName(f.path))}</span>
            <span class="tagger-match">${
              f.matched ? `→ ${r.disc_total > 1 ? `${f.matched.disc}-` : ""}${f.matched.position}. ${esc(f.matched.title)} ${fmtTrackLength(f.matched.length_ms)}` : ""
            }</span>
            ${f.duration_warning ? `<span class="move-badge-warn">length differs</span>` : ""}
          </label>
          ${reason ? `<div class="tagger-reason">${esc(reason)}</div>` : ""}
          ${changes}
        </section>`;
      })
      .join("");
    return `
      <div class="tagger-release">
        <button type="button" class="crate-btn" data-act="back">← Releases</button>
        <div><strong>${esc(r.artist)}</strong> – ${esc(r.title)}
          <span class="tagger-cand-meta">${esc([r.date, r.label, r.catalog_no, `${r.tracks.length} tracks`].filter(Boolean).join(" · "))}</span>
        </div>
      </div>
      ${p.unmatched_tracks ? `<div class="prop-hint">${p.unmatched_tracks} release track(s) have no matching file.</div>` : ""}
      <div class="tagger-files">${files}</div>`;
  }
}
