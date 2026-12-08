// External Release Scout view (Track C2).
//
// * External discovery only: New Drops from high-retention artists & labels,
//   Similar Artists not yet in your library, and an auto-acquired Wantlist.
// * All preview audio plays natively through the Rust single-owner audio engine
//   via `api.scoutPlayPreview` (works in WASAPI Exclusive, Shared, CoreAudio, PipeWire).

import {
  api,
  on,
  type ScoutItem,
  type ScoutMute,
  type ScoutProgress,
  type ScoutSnapshot,
  type TasteProfile,
  type WantlistItem,
} from "../api";
import { icons } from "../icons";
import { store, toast, togglePlay } from "../store";

type ScoutSubTab = "new_drop" | "similar_artist" | "wantlist" | "mutes";

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);

function safeHttps(u: string | null | undefined): string | null {
  if (!u) return null;
  const t = u.trim();
  return t.startsWith("https://") ? t : null;
}

function monogram(artist: string, title: string): string {
  const a = (artist.trim()[0] ?? "").toUpperCase();
  const b = (title.trim()[0] ?? "").toUpperCase();
  return `${a}${b}` || "♪";
}

function relTime(iso: string | null | undefined): string {
  if (!iso) return "Never scanned";
  const ms = Date.now() - Date.parse(iso);
  if (!Number.isFinite(ms) || ms < 0) return "Just now";
  const mins = Math.floor(ms / 60_000);
  if (mins < 1) return "Just now";
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 48) return `${hrs}h ago`;
  return `${Math.floor(hrs / 24)}d ago`;
}

function sourceBadge(src: string): string {
  if (src === "bandcamp") return "Bandcamp";
  if (src === "listenbrainz") return "ListenBrainz";
  if (src === "musicbrainz") return "MusicBrainz";
  return src;
}

function wantKey(artist: string, title: string): string {
  return `${artist.trim().toLowerCase()}::${title.trim().toLowerCase()}`;
}

export interface ScoutViewOpts {
  onJumpToLibrary?: (query: string) => void;
}

export class ScoutView {
  private root!: HTMLElement;
  private subTab: ScoutSubTab = "similar_artist";
  private chaos: number = (() => {
    try {
      const saved = Number(localStorage.getItem("music-deck:scout-chaos"));
      return Number.isFinite(saved) && saved >= 0 && saved <= 1 ? saved : 0.5;
    } catch {
      return 0.5;
    }
  })();
  private snapshot: ScoutSnapshot = {
    items: [],
    wantlist: [],
    mutes: [],
    last_fetched_at: null,
    refreshing: false,
  };
  private taste: TasteProfile | null = null;
  private progress: ScoutProgress | null = null;
  private rabbitHole: { artist: string; title: string; label: string | null; seedReason: string; trail: string[] } | null = null;
  private loadingPreviewId: string | null = null;
  private activePreviewMap = new Map<string, string>(); // item_id -> scout_preview:<hash>
  private loadedOnce = false;
  private opts: ScoutViewOpts;

  constructor(opts: ScoutViewOpts = {}) {
    this.opts = opts;
  }

  mount(el: HTMLElement) {
    this.root = el;
    this.root.className = "view scout-view";
    this.render();

    void on("scout://progress", (p) => {
      this.progress = p;
      if (p.phase === "done") {
        this.snapshot.refreshing = false;
      }
      this.render();
    });

    store.sub("nowplaying", () => this.syncPlayState());
    store.sub("status", () => this.syncPlayState());
    store.sub("tracks", () => {
      if (this.loadedOnce) void this.loadSnapshot();
    });
  }

  /** Patches play/pause state in-place without rebuilding DOM or resetting scroll. */
  private syncPlayState() {
    if (!this.root) return;
    this.root.querySelectorAll<HTMLElement>(".scout-card[data-item-id]").forEach((card) => {
      const id = card.dataset.itemId!;
      const playing = this.isItemPlaying(id);
      const loading = this.loadingPreviewId === id;
      card.classList.toggle("is-playing", playing);
      const btn = card.querySelector<HTMLButtonElement>("[data-play]");
      if (btn) {
        btn.classList.toggle("is-active", playing);
        btn.setAttribute("aria-label", playing ? "Pause preview" : "Play preview");
        btn.innerHTML = loading ? "…" : playing ? icons.pause : icons.play;
      }
    });
    this.root.querySelectorAll<HTMLElement>(".scout-card[data-want-id]").forEach((card) => {
      const id = card.dataset.wantId!;
      const playing = this.isItemPlaying(id);
      const loading = this.loadingPreviewId === id;
      card.classList.toggle("is-playing", playing);
      const btn = card.querySelector<HTMLButtonElement>("[data-want-play]");
      if (btn) {
        btn.classList.toggle("is-active", playing);
        btn.setAttribute("aria-label", playing ? "Pause preview" : "Play preview");
        btn.innerHTML = loading ? "…" : playing ? icons.pause : icons.play;
      }
    });
  }

  onShow() {
    if (!this.loadedOnce) {
      this.loadedOnce = true;
      void this.loadAll();
    } else {
      void this.loadSnapshot();
    }
  }

  private async loadAll() {
    await Promise.all([this.loadSnapshot(), this.loadTaste()]);
    if (this.snapshot.items.length === 0 && !this.snapshot.refreshing && store.tracks.length > 0) {
      void this.refresh();
    }
  }

  private async loadTaste() {
    try {
      this.taste = await api.getTasteProfile();
      this.render();
    } catch {
      /* optional before catalog loads */
    }
  }

  private async loadSnapshot() {
    try {
      this.snapshot = await api.scoutSnapshot();
      this.render();
    } catch (e) {
      toast(`Scout load failed: ${e}`, "error");
    }
  }

  private async refresh(reroll = false) {
    if (this.snapshot.refreshing) return;
    if (reroll) this.rabbitHole = null;
    this.snapshot.refreshing = true;
    this.progress = {
      phase: "start",
      done: 0,
      total: 12,
      message: reroll ? "Rerolling fresh taste seeds…" : "Analyzing listening taste…",
      found: 0,
    };
    this.render();
    try {
      await this.loadTaste();
      if (this.rabbitHole && !reroll) {
        this.snapshot = await api.scoutRabbitHole({
          artist: this.rabbitHole.artist,
          title: this.rabbitHole.title,
          label: this.rabbitHole.label,
          seedReason: this.rabbitHole.seedReason,
          chaos: this.chaos,
        });
      } else {
        this.snapshot = await api.scoutRefresh(this.chaos, reroll);
      }
      this.progress = null;
      toast(
        this.rabbitHole
          ? `Rabbit hole (${this.rabbitHole.artist}) · ${this.snapshot.items.length} picks`
          : `Scout refreshed · ${this.snapshot.items.length} discoveries`,
      );
    } catch (e) {
      this.snapshot.refreshing = false;
      this.progress = null;
      toast(`Scout refresh failed: ${e}`, "error");
    }
    this.render();
  }

  private async enterRabbitHole(artist: string, title: string, label: string | null, seedReason: string) {
    if (this.snapshot.refreshing) return;
    const prevTrail = this.rabbitHole?.trail ?? [];
    const nextTrail = [...prevTrail.filter((a) => a !== artist), artist].slice(-2);
    this.rabbitHole = { artist, title, label, seedReason, trail: nextTrail };
    this.subTab = "similar_artist";
    this.snapshot.refreshing = true;
    this.progress = {
      phase: "similar",
      done: 1,
      total: 5,
      message: `Entering rabbit hole from ${artist}…`,
      found: 0,
    };
    this.render();
    try {
      this.snapshot = await api.scoutRabbitHole({
        artist,
        title,
        label,
        seedReason,
        chaos: this.chaos,
      });
      this.progress = null;
      toast(`Rabbit hole: ${artist} · ${this.snapshot.items.length} similar picks`);
    } catch (e) {
      this.snapshot.refreshing = false;
      this.progress = null;
      toast(`Rabbit hole failed: ${e}`, "error");
    }
    this.render();
  }

  private isItemPlaying(itemId: string): boolean {
    const tid = this.activePreviewMap.get(itemId);
    return !!tid && store.nowPlayingId === tid && Boolean(store.status?.playing);
  }

  private isItemLoaded(itemId: string): boolean {
    const tid = this.activePreviewMap.get(itemId);
    return !!tid && store.nowPlayingId === tid;
  }

  private async playPreview(itemId: string, artist: string, title: string, existingUrl: string | null) {
    if (this.isItemLoaded(itemId)) {
      await togglePlay();
      return;
    }
    this.loadingPreviewId = itemId;
    this.syncPlayState();
    try {
      const res = await api.scoutPlayPreview({
        itemId,
        artist,
        title,
        existingPreviewUrl: existingUrl,
      });
      this.activePreviewMap.set(itemId, res.track_id);
      const item = this.snapshot.items.find((x) => x.item_id === itemId);
      if (item) {
        item.preview_url = res.preview_url;
        if (!item.cover_url && res.cover_url) item.cover_url = res.cover_url;
      }
    } catch (e) {
      toast(`${e}`, "error");
    } finally {
      if (this.loadingPreviewId === itemId) this.loadingPreviewId = null;
      this.syncPlayState();
    }
  }

  private async toggleWant(it: ScoutItem, existing: WantlistItem | undefined) {
    try {
      if (existing) {
        this.snapshot.wantlist = await api.scoutWantlistRemove(existing.want_id);
        toast(`Removed "${it.title}" from Wantlist`);
      } else {
        this.snapshot.wantlist = await api.scoutWantlistAdd({
          artist: it.artist,
          title: it.title,
          label: it.label,
          releaseDate: it.release_date,
          coverUrl: it.cover_url,
          externalUrl: it.external_url,
          source: it.source,
        });
        toast(`Saved "${it.title}" to Wantlist`);
      }
      this.render();
    } catch (e) {
      toast(`Wantlist update failed: ${e}`, "error");
    }
  }

  private async dismiss(itemId: string) {
    try {
      await api.scoutDismissItem(itemId);
      this.snapshot.items = this.snapshot.items.filter((i) => i.item_id !== itemId);
      this.render();
    } catch (e) {
      toast(`Dismiss failed: ${e}`, "error");
    }
  }

  private async mute(kind: "artist" | "label", name: string) {
    try {
      this.snapshot = await api.scoutMuteEntity(kind, name);
      toast(`Muted ${kind}: ${name}`);
      this.render();
    } catch (e) {
      toast(`Mute failed: ${e}`, "error");
    }
  }

  private async unmute(m: ScoutMute) {
    try {
      this.snapshot.mutes = await api.scoutUnmuteEntity(m.kind as "artist" | "label", m.name_norm);
      toast(`Unmuted ${m.display_name}`);
      this.render();
    } catch (e) {
      toast(`Unmute failed: ${e}`, "error");
    }
  }

  private render() {
    if (!this.root) return;
    const prevScroll = this.root.querySelector<HTMLElement>("#scout-body")?.scrollTop ?? 0;
    const newDrops = this.snapshot.items.filter((i) => i.kind === "new_drop");
    const similar = this.snapshot.items.filter((i) => i.kind === "similar_artist");
    const wanted = this.snapshot.wantlist.filter((w) => w.status !== "acquired");
    const acquired = this.snapshot.wantlist.filter((w) => w.status === "acquired");
    const mutes = this.snapshot.mutes;

    const wantLookup = new Map<string, WantlistItem>();
    for (const w of this.snapshot.wantlist) wantLookup.set(wantKey(w.artist, w.title), w);

    const tasteTitle = this.taste
      ? [
          `Signal: ${this.taste.signal_source} (${this.taste.total_play_events} plays)`,
          `Top artists: ${this.taste.top_artists.slice(0, 6).map((a) => a.name).join(", ") || "—"}`,
          `Top labels: ${this.taste.top_labels.slice(0, 4).map((l) => l.name).join(", ") || "—"}`,
        ].join("\n")
      : "Taste profile loading…";
    const tasteBadge = this.taste
      ? `${this.taste.signal_source.includes("cold_start") ? "Library seeds" : "Behavioral taste"} · ${Math.min(6, this.taste.top_artists.length)} artists · ${Math.min(4, this.taste.top_labels.length)} labels`
      : "Analyzing taste…";

    const prog = this.progress;
    const progPct = prog && prog.total > 0 ? Math.min(100, Math.round((prog.done / prog.total) * 100)) : 0;

    this.root.innerHTML = `
      <div class="scout-shell">
        <div class="scout-header">
          <div class="scout-subtabs" role="tablist" aria-label="Scout sections">
            <button type="button" class="scout-subtab${this.subTab === "similar_artist" ? " is-active" : ""}" data-sub="similar_artist">
              Similar Artists <span class="scout-cnt">${similar.length}</span>
            </button>
            <button type="button" class="scout-subtab${this.subTab === "new_drop" ? " is-active" : ""}" data-sub="new_drop">
              New Drops <span class="scout-cnt">${newDrops.length}</span>
            </button>
            <button type="button" class="scout-subtab${this.subTab === "wantlist" ? " is-active" : ""}" data-sub="wantlist">
              Wantlist <span class="scout-cnt">${wanted.length}</span>${acquired.length > 0 ? `<span class="scout-cnt scout-cnt-acq">+${acquired.length}</span>` : ""}
            </button>
            ${
              mutes.length > 0
                ? `<button type="button" class="scout-subtab${this.subTab === "mutes" ? " is-active" : ""}" data-sub="mutes">
                    Muted <span class="scout-cnt">${mutes.length}</span>
                  </button>`
                : ""
            }
          </div>
          <div class="scout-controls">
            <div class="scout-chaos" role="group" aria-label="Discovery temperature" title="Controls how far Scout wanders from your top artists">
              <button type="button" class="scout-chaos-btn${this.chaos < 0.25 ? " is-active" : ""}" data-chaos="0">Focused</button>
              <button type="button" class="scout-chaos-btn${this.chaos >= 0.25 && this.chaos < 0.75 ? " is-active" : ""}" data-chaos="0.5">Balanced</button>
              <button type="button" class="scout-chaos-btn${this.chaos >= 0.75 ? " is-active" : ""}" data-chaos="1">Wild</button>
            </div>
            ${
              this.rabbitHole
                ? `<button type="button" class="scout-taste-pill scout-rabbit-pill" id="scout-exit-rabbit" title="Exit similar trail and return to Behavioral Taste">
                     <span>Similar to: ${esc(this.rabbitHole.trail.join(" → "))}</span>
                     <span class="scout-pill-x" aria-hidden="true">×</span>
                   </button>`
                : `<button type="button" class="scout-taste-pill scout-taste-btn" id="scout-reroll-taste" ${this.snapshot.refreshing ? "disabled" : ""} title="${esc(tasteTitle)}&#10;&#10;Click to reroll a fresh slice of your library's taste seeds">
                     ↻ ${esc(tasteBadge)}
                   </button>`
            }
            <span class="scout-updated muted">${esc(relTime(this.snapshot.last_fetched_at))}</span>
            <button type="button" class="scout-refresh-btn" id="scout-refresh" ${this.snapshot.refreshing ? "disabled" : ""}>
              ${this.snapshot.refreshing ? "Scanning…" : "Refresh Scout"}
            </button>
          </div>
        </div>

        ${
          this.snapshot.refreshing && prog
            ? `<div class="scout-progress">
                 <div class="scout-progress-text"><span>${esc(prog.message)}</span><span class="muted">${prog.found} found</span></div>
                 <div class="scout-progress-bar"><div class="scout-progress-fill" style="width:${progPct}%"></div></div>
               </div>`
            : ""
        }

        <div class="scout-body" id="scout-body">
          ${this.renderContent(newDrops, similar, wanted, acquired, mutes, wantLookup)}
        </div>
      </div>
    `;

    this.bindEvents(wantLookup);
    const body = this.root.querySelector<HTMLElement>("#scout-body");
    if (body && prevScroll > 0) body.scrollTop = prevScroll;
  }

  private renderContent(
    newDrops: ScoutItem[],
    similar: ScoutItem[],
    wanted: WantlistItem[],
    acquired: WantlistItem[],
    mutes: ScoutMute[],
    wantLookup: Map<string, WantlistItem>,
  ): string {
    if (this.subTab === "wantlist") {
      if (wanted.length === 0 && acquired.length === 0) {
        return `
          <div class="scout-empty">
            <h3>Your Wantlist is empty</h3>
            <p class="muted">Star any discovery in New Drops or Similar Artists. When you later add the files to your music library, music-deck automatically marks it <strong>Acquired</strong>.</p>
          </div>
        `;
      }
      return `
        ${
          wanted.length > 0
            ? `<section class="scout-section">
                 <h3 class="scout-sec-title">Wanted (${wanted.length})</h3>
                 <div class="scout-grid">${wanted.map((w) => this.renderWantCard(w)).join("")}</div>
               </section>`
            : ""
        }
        ${
          acquired.length > 0
            ? `<section class="scout-section">
                 <h3 class="scout-sec-title">Acquired in Library (${acquired.length})</h3>
                 <div class="scout-grid">${acquired.map((w) => this.renderWantCard(w)).join("")}</div>
               </section>`
            : ""
        }
      `;
    }

    if (this.subTab === "mutes") {
      return `
        <section class="scout-section">
          <h3 class="scout-sec-title">Muted Artists &amp; Labels</h3>
          <div class="scout-mute-list">
            ${mutes
              .map(
                (m) => `
              <div class="scout-mute-row">
                <span><strong>${esc(m.display_name)}</strong> <span class="muted">(${esc(m.kind)})</span></span>
                <button type="button" class="scout-btn-sm" data-unmute-kind="${esc(m.kind)}" data-unmute-norm="${esc(m.name_norm)}">Unmute</button>
              </div>
            `,
              )
              .join("")}
          </div>
        </section>
      `;
    }

    const list = this.subTab === "new_drop" ? newDrops : similar;
    if (list.length === 0) {
      return `
        <div class="scout-empty">
          <h3>${this.subTab === "new_drop" ? "No external drops cached yet" : "No similar-artist discoveries yet"}</h3>
          <p class="muted">Release Scout scans Bandcamp, MusicBrainz, and ListenBrainz using your top artists &amp; labels and streams 30-second previews directly through your Rust audio engine.</p>
          <button type="button" class="scout-refresh-btn" data-empty-refresh ${this.snapshot.refreshing ? "disabled" : ""}>
            ${this.snapshot.refreshing ? "Scanning…" : "Scan for New Releases"}
          </button>
        </div>
      `;
    }

    return `<div class="scout-grid">${list.map((it) => this.renderScoutCard(it, wantLookup.get(wantKey(it.artist, it.title)))).join("")}</div>`;
  }

  private renderScoutCard(it: ScoutItem, want: WantlistItem | undefined): string {
    const cover = safeHttps(it.cover_url);
    const playing = this.isItemPlaying(it.item_id);
    const loading = this.loadingPreviewId === it.item_id;
    const extUrl = safeHttps(it.external_url);
    const reason = it.seed_reason
      .replace(/^(?:Rabbit hole|Deep cut|Deep tail)\s*[·:]\s*/i, "")
      .replace(/^(?:Deep cut|Deep tail)$/i, "")
      .trim();

    return `
      <article class="scout-card${playing ? " is-playing" : ""}" data-item-id="${esc(it.item_id)}">
        <div class="scout-art-wrap">
          ${
            cover
              ? `<img class="scout-art" src="${esc(cover)}" alt="" loading="lazy" onerror="this.style.display='none'" />`
              : ""
          }
          <div class="scout-art-fallback">${esc(monogram(it.artist, it.title))}</div>
          <button type="button" class="scout-play-fab${playing ? " is-active" : ""}" data-play="${esc(it.item_id)}" aria-label="${playing ? "Pause preview" : "Play preview"}" title="Stream preview via Rust audio engine">
            ${loading ? "…" : playing ? icons.pause : icons.play}
          </button>
          <span class="scout-src-badge">${esc(sourceBadge(it.source))}</span>
        </div>
        <div class="scout-card-body">
          <div class="scout-title" title="${esc(it.title)}">${esc(it.title)}</div>
          <div class="scout-artist" title="${esc(it.artist)}">${esc(it.artist)}${it.label ? ` <span class="muted">· ${esc(it.label)}</span>` : ""}</div>
          ${
            reason
              ? `<div class="scout-meta-row">
                   <span class="scout-reason" title="${esc(reason)}">${esc(reason)}</span>
                 </div>`
              : ""
          }
          <div class="scout-actions">
            <button type="button" class="scout-btn-sm${want ? " is-wanted" : ""}" data-want="${esc(it.item_id)}" title="${want ? "Remove from Wantlist" : "Save to Wantlist"}">
              ${want ? (want.status === "acquired" ? "✓ Acquired" : "★ Wanted") : "☆ Want"}
            </button>
            <button type="button" class="scout-btn-sm" data-similar="${esc(it.item_id)}" title="Go down the rabbit hole from ${esc(it.artist)}">Similar</button>
            <button type="button" class="scout-btn-sm" data-copy="${esc(`${it.artist} - ${it.title}`)}" title="Copy Artist - Title">Copy</button>
            ${extUrl ? `<button type="button" class="scout-btn-sm" data-open="${esc(extUrl)}" title="Open release page">Link</button>` : ""}
            <span class="scout-spacer"></span>
            <button type="button" class="scout-btn-icon" data-mute-artist="${esc(it.artist)}" title="Mute artist ${esc(it.artist)}">⊘</button>
            <button type="button" class="scout-btn-icon" data-dismiss="${esc(it.item_id)}" title="Dismiss release">×</button>
          </div>
        </div>
      </article>
    `;
  }

  private renderWantCard(w: WantlistItem): string {
    const cover = safeHttps(w.cover_url);
    const playing = this.isItemPlaying(w.want_id);
    const loading = this.loadingPreviewId === w.want_id;
    const extUrl = safeHttps(w.external_url);
    const isAcq = w.status === "acquired";

    return `
      <article class="scout-card${playing ? " is-playing" : ""}${isAcq ? " is-acquired" : ""}" data-want-id="${esc(w.want_id)}">
        <div class="scout-art-wrap">
          ${
            cover
              ? `<img class="scout-art" src="${esc(cover)}" alt="" loading="lazy" onerror="this.style.display='none'" />`
              : ""
          }
          <div class="scout-art-fallback">${esc(monogram(w.artist, w.title))}</div>
          ${
            !isAcq
              ? `<button type="button" class="scout-play-fab${playing ? " is-active" : ""}" data-want-play="${esc(w.want_id)}" aria-label="${playing ? "Pause preview" : "Play preview"}">
                   ${loading ? "…" : playing ? icons.pause : icons.play}
                 </button>`
              : ""
          }
          <span class="scout-src-badge${isAcq ? " is-acq" : ""}">${isAcq ? "Acquired" : esc(sourceBadge(w.source))}</span>
        </div>
        <div class="scout-card-body">
          <div class="scout-title" title="${esc(w.title)}">${esc(w.title)}</div>
          <div class="scout-artist" title="${esc(w.artist)}">${esc(w.artist)}${w.label ? ` <span class="muted">· ${esc(w.label)}</span>` : ""}</div>
          <div class="scout-meta-row">
            <span class="muted">${isAcq ? `In library · ${esc(relTime(w.acquired_at))}` : `Added ${esc(relTime(w.added_at))}`}</span>
          </div>
          <div class="scout-actions">
            ${
              isAcq
                ? `<button type="button" class="scout-btn-sm is-wanted" data-jump-lib="${esc(`${w.artist} ${w.title}`)}">View in Library</button>`
                : `<button type="button" class="scout-btn-sm" data-want-similar="${esc(w.want_id)}" title="Go down the rabbit hole from ${esc(w.artist)}">Similar</button>
                   <button type="button" class="scout-btn-sm" data-copy="${esc(`${w.artist} - ${w.title}`)}">Copy</button>`
            }
            ${extUrl ? `<button type="button" class="scout-btn-sm" data-open="${esc(extUrl)}">Link</button>` : ""}
            <span class="scout-spacer"></span>
            <button type="button" class="scout-btn-icon" data-want-remove="${esc(w.want_id)}" title="Remove from Wantlist">×</button>
          </div>
        </div>
      </article>
    `;
  }

  private bindEvents(wantLookup: Map<string, WantlistItem>) {
    this.root.querySelectorAll<HTMLButtonElement>("[data-sub]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const sub = btn.dataset.sub as ScoutSubTab;
        if (sub) {
          this.subTab = sub;
          this.render();
        }
      });
    });

    this.root.querySelector("#scout-refresh")?.addEventListener("click", () => void this.refresh(false));
    this.root.querySelector("[data-empty-refresh]")?.addEventListener("click", () => void this.refresh(false));
    this.root.querySelector("#scout-reroll-taste")?.addEventListener("click", () => void this.refresh(true));
    this.root.querySelector("#scout-exit-rabbit")?.addEventListener("click", () => {
      this.rabbitHole = null;
      void this.refresh(true);
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-similar]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const it = this.snapshot.items.find((x) => x.item_id === btn.dataset.similar);
        if (it) void this.enterRabbitHole(it.artist, it.title, it.label, it.seed_reason);
      });
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-want-similar]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const w = this.snapshot.wantlist.find((x) => x.want_id === btn.dataset.wantSimilar);
        if (w) void this.enterRabbitHole(w.artist, w.title, w.label, "");
      });
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-chaos]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const val = Number(btn.dataset.chaos);
        if (!Number.isFinite(val)) return;
        this.chaos = val;
        try {
          localStorage.setItem("music-deck:scout-chaos", String(val));
        } catch {
          /* ignore storage quota */
        }
        this.render();
      });
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-play]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const id = btn.dataset.play!;
        const it = this.snapshot.items.find((x) => x.item_id === id);
        if (it) void this.playPreview(it.item_id, it.artist, it.title, it.preview_url);
      });
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-want-play]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const id = btn.dataset.wantPlay!;
        const w = this.snapshot.wantlist.find((x) => x.want_id === id);
        if (w) void this.playPreview(w.want_id, w.artist, w.title, null);
      });
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-want]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const id = btn.dataset.want!;
        const it = this.snapshot.items.find((x) => x.item_id === id);
        if (it) void this.toggleWant(it, wantLookup.get(wantKey(it.artist, it.title)));
      });
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-dismiss]").forEach((btn) => {
      btn.addEventListener("click", () => void this.dismiss(btn.dataset.dismiss!));
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-mute-artist]").forEach((btn) => {
      btn.addEventListener("click", () => void this.mute("artist", btn.dataset.muteArtist!));
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-unmute-norm]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const m = this.snapshot.mutes.find(
          (x) => x.kind === btn.dataset.unmuteKind && x.name_norm === btn.dataset.unmuteNorm,
        );
        if (m) void this.unmute(m);
      });
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-want-remove]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        try {
          this.snapshot.wantlist = await api.scoutWantlistRemove(btn.dataset.wantRemove!);
          this.render();
        } catch (e) {
          toast(`Remove failed: ${e}`, "error");
        }
      });
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-copy]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const text = btn.dataset.copy ?? "";
        void navigator.clipboard?.writeText(text).then(() => toast(`Copied "${text}"`));
      });
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-open]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const u = btn.dataset.open ?? "";
        void api.openExternalUrl(u).catch((e) => toast(`Could not open link: ${e}`, "error"));
      });
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-jump-lib]").forEach((btn) => {
      btn.addEventListener("click", () => {
        this.opts.onJumpToLibrary?.(btn.dataset.jumpLib ?? "");
      });
    });
  }
}
