// Stage 3: 3D CLAP Sonic Galaxy Tab ("Planetarium Star-Chart").

import { api, type Track } from "../api";
import { drawCover } from "../covers";
import { createLatestRunner, escapeStack, uiPrefs } from "../dom";
import { enqueueAfterCurrent, playFrom, startRadioFromTrack, startRadioWithCrate, store, toast } from "../store";
import { buildGalaxyDataset, type GalaxyDataset, type GalaxyPalette, type StarNode } from "../galaxy/data";
import { buildLandmarks, projectLandmarks, type Landmark, type LandmarkMode } from "../galaxy/landmarks";
import { GalaxyRenderer } from "../galaxy/renderer";

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);

export class GalaxyView {
  readonly el = document.createElement("section");

  private stageEl!: HTMLElement;
  private labelsLayer!: HTMLElement;
  private labelPool: HTMLButtonElement[] = [];
  private hoverTag!: HTMLElement;
  private htCover!: HTMLCanvasElement;
  private htTitle!: HTMLElement;
  private htSub!: HTMLElement;
  private starCard!: HTMLElement;
  private spotlightPill!: HTMLElement;
  private pathStrip!: HTMLElement;

  private renderer: GalaxyRenderer | null = null;
  private dataset: GalaxyDataset | null = null;
  private landmarksByMode: { tracks: Landmark[]; albums: Landmark[] } = { tracks: [], albums: [] };

  private active = false;
  private viewMode: "tracks" | "albums" = "tracks";
  private labelMode: LandmarkMode = "auto";
  private lens: "all" | "queue" | "filter" | "gems" = "all";
  private palette: GalaxyPalette = uiPrefs.load().galaxyPalette;
  private followPlaying = true;
  private auditionLatched = uiPrefs.load().galaxyAudition;
  private altHeld = false;
  private lastPannedId: string | null = null;

  private spotlight: Landmark | null = null;
  private spotlightSet: Set<number> | null = null;
  private searchSet: Set<string> | null = null;

  private hoveredNode: StarNode | null = null;
  private previewTimer = 0;
  private previewingId: string | null = null;
  private lastDacToastAt = 0;
  private lastPreviewErrToastAt = 0;

  private bridgeEndpoints: [string, string] | null = null;
  /** Signature of the DJ Mode trail last pushed to the renderer ("" = none drawn). */
  private radioTrailSig = "";
  private pathTrackCount = 8;
  private pathTracks: Track[] = [];
  private pathOffline = false;
  private geodesicRunner = createLatestRunner();
  private playedTrailIds: string[] = [];
  private clearTrailBtn!: HTMLButtonElement;

  constructor() {
    this.el.className = "galaxy-view";
    this.el.setAttribute("aria-label", "3D Galaxy");
    this.el.innerHTML = `
      <div class="galaxy-stage" id="galaxy-stage"></div>
      <div class="galaxy-labels" id="galaxy-labels" aria-hidden="false"></div>

      <div class="galaxy-hud-top">
        <div class="galaxy-bar">
          <div class="seg" role="group" aria-label="Star granularity">
            <button type="button" class="seg-btn" id="gx-mode-tracks" aria-pressed="true">Tracks</button>
            <button type="button" class="seg-btn" id="gx-mode-albums" aria-pressed="false">Albums</button>
          </div>
          <label class="gx-select-wrap">
            <span class="gx-lbl">Labels</span>
            <select id="gx-label-mode" class="gx-select">
              <option value="auto" selected>Auto</option>
              <option value="macro">Scenes &amp; genres</option>
              <option value="imprints">Imprints</option>
              <option value="artists">Artists</option>
              <option value="off">Off</option>
            </select>
          </label>
          <label class="gx-select-wrap">
            <span class="gx-lbl">Lens</span>
            <select id="gx-lens" class="gx-select" title="Highlight a session slice in 3D">
              <option value="all" selected>All</option>
              <option value="queue">Current Queue</option>
              <option value="filter">Library Filter</option>
              <option value="gems">Unheard Gems</option>
            </select>
          </label>
          <label class="gx-select-wrap">
            <span class="gx-lbl">Palette</span>
            <select id="gx-palette" class="gx-select">
              <option value="starlight">Midnight Gold</option>
              <option value="harmonic">Camelot Harmonic</option>
              <option value="biolum">Nebula Aurora</option>
              <option value="thermal">Infrared Rose</option>
            </select>
          </label>
        </div>

        <div class="galaxy-bar">
          <button type="button" class="gx-pill" id="gx-audition" aria-pressed="${this.auditionLatched}" title="Hover any star to audition (or hold Alt when toggled off)">Hover audition</button>
          <button type="button" class="gx-pill" id="gx-follow" aria-pressed="true">Follow playing</button>
          <button type="button" class="gx-pill" id="gx-clear-trail" hidden title="Clear listening constellation trail">Clear trail</button>
          <button type="button" class="gx-pill" id="gx-reset">Reset sky</button>
        </div>
      </div>

      <div class="gx-spotlight" id="gx-spotlight" hidden></div>
      <div class="gx-hover-tag" id="gx-hover-tag" hidden></div>
      <div class="gx-star-card" id="gx-star-card" hidden></div>
      <div class="gx-path-strip" id="gx-path-strip" hidden></div>
    `;

    this.stageEl = this.el.querySelector("#galaxy-stage")!;
    this.labelsLayer = this.el.querySelector("#galaxy-labels")!;
    this.hoverTag = this.el.querySelector("#gx-hover-tag")!;
    this.hoverTag.innerHTML = `
      <canvas class="gx-ht-cover" width="36" height="36"></canvas>
      <div class="gx-ht-meta">
        <div class="gx-ht-title"></div>
        <div class="gx-ht-sub"></div>
      </div>
    `;
    this.htCover = this.hoverTag.querySelector(".gx-ht-cover")!;
    this.htTitle = this.hoverTag.querySelector(".gx-ht-title")!;
    this.htSub = this.hoverTag.querySelector(".gx-ht-sub")!;
    this.starCard = this.el.querySelector("#gx-star-card")!;
    this.spotlightPill = this.el.querySelector("#gx-spotlight")!;
    this.pathStrip = this.el.querySelector("#gx-path-strip")!;
    this.clearTrailBtn = this.el.querySelector<HTMLButtonElement>("#gx-clear-trail")!;

    for (let i = 0; i < 12; i++) {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "gx-landmark";
      b.hidden = true;
      b.addEventListener("click", () => {
        const id = b.dataset.id;
        if (!id) return;
        const list = this.viewMode === "tracks" ? this.landmarksByMode.tracks : this.landmarksByMode.albums;
        const lm = list.find((x) => x.id === id);
        if (lm) this.activateSpotlight(lm, b);
      });
      this.labelPool.push(b);
      this.labelsLayer.append(b);
    }

    this.bindControls();
    store.sub("tracks", () => void this.rebuildDataset());
    store.sub("tracks-meta", () => this.refreshVisibility());
    store.sub("queue", () => {
      if (this.lens === "queue") this.refreshVisibility();
    });
    store.sub("radio", () => this.syncRadioTrail());
    store.sub("nowplaying", () => {
      const pid = store.nowPlayingId;
      if (pid && this.playedTrailIds[this.playedTrailIds.length - 1] !== pid) {
        this.playedTrailIds.push(pid);
        if (this.playedTrailIds.length > 32) {
          this.playedTrailIds.splice(0, this.playedTrailIds.length - 32);
        }
        this.syncListeningTrail();
      }
      this.refreshVisibility();
      this.panToPlayingIfNeeded(false);
    });
  }

  mount(host: HTMLElement) {
    host.append(this.el);
  }

  setActive(on: boolean) {
    this.active = on;
    if (on && !this.renderer) {
      this.renderer = new GalaxyRenderer(
        this.stageEl,
        (cam, dist) => this.onFrame(cam, dist),
        () => this.closeStarCard(),
      );
      this.renderer.setPalette(this.palette);
      this.bindCanvasEvents();
      if (store.tracks.length && !this.dataset) void this.rebuildDataset();
      else if (this.dataset) this.applyMode();
    }
    this.renderer?.setActive(on);
    if (!on) {
      this.stopPreviewNow();
      this.closeStarCard();
      escapeStack.remove("gx-spotlight");
    } else {
      this.radioTrailSig = "";
      this.syncRadioTrail();
      if (this.spotlight) {
        escapeStack.push("gx-spotlight", () => this.clearSpotlight(true), this.renderer?.canvas ?? null);
      }
      this.panToPlayingIfNeeded(false);
    }
  }

  setSearchMatches(ids: string[], query: string) {
    this.searchSet = query.trim() && ids.length ? new Set(ids) : null;
    this.refreshVisibility();
    if (this.active && ids.length && query.trim()) {
      this.focusTrack(ids[0], false);
    }
  }

  focusTrack(trackId: string, openCard = true, durationMs = 650): boolean {
    if (!this.dataset || !this.renderer) return false;
    const node =
      this.viewMode === "tracks"
        ? this.dataset.trackById.get(trackId)
        : this.dataset.albumByTrackId.get(trackId);
    if (!node) return false;
    this.renderer.flyTo(node.x, node.y, node.z, 24, durationMs);
    if (openCard) {
      this.renderStarCard(node, this.stageEl.clientWidth * 0.5, this.stageEl.clientHeight * 0.45);
    }
    return true;
  }

  private panToPlayingIfNeeded(respectOrbitGrace: boolean) {
    const pid = store.nowPlayingId;
    if (!this.active || !this.followPlaying || !pid || this.bridgeEndpoints) return;
    if (pid === this.lastPannedId) return;
    if (respectOrbitGrace && this.renderer?.isUserOrbitingRecently(6000)) return;
    if (this.focusTrack(pid, false, 950)) {
      this.lastPannedId = pid;
    }
  }

  private syncListeningTrail() {
    this.clearTrailBtn.hidden = this.playedTrailIds.length < 2;
    if (!this.dataset || !this.renderer) return;
    const nodes: StarNode[] = [];
    for (const id of this.playedTrailIds) {
      const n = this.viewMode === "tracks" ? this.dataset.trackById.get(id) : this.dataset.albumByTrackId.get(id);
      if (n && nodes[nodes.length - 1] !== n) nodes.push(n);
    }
    this.renderer.setListeningTrail(nodes);
  }

  private async rebuildDataset() {
    if (!store.tracks.length) return;
    const umap = await api.loadUmapPoints().catch(() => []);
    this.dataset = buildGalaxyDataset(store.tracks, umap);
    this.landmarksByMode = {
      tracks: buildLandmarks(this.dataset.tracks),
      albums: buildLandmarks(this.dataset.albums),
    };
    if (this.renderer) this.applyMode();
    this.radioTrailSig = "";
    this.syncRadioTrail();
  }

  /** While DJ Mode is on air (and no manual bridge is shown), draw on-air → cued → arc as a trail. */
  private syncRadioTrail() {
    if (!this.renderer || !this.dataset) return;
    if (this.bridgeEndpoints) {
      this.radioTrailSig = ""; // the bridge owns the path; redraw the trail once it is cleared
      return;
    }
    const rs = store.radio;
    if (!rs?.active) {
      if (this.radioTrailSig) {
        this.radioTrailSig = "";
        this.renderer.setGeodesicPath([]);
      }
      return;
    }
    const onAir = rs.active_deck === "B" ? rs.deck_b : rs.deck_a;
    const cued = rs.active_deck === "B" ? rs.deck_a : rs.deck_b;
    const ids = [onAir.track_id, cued.track_id, ...rs.queue.map((q) => q.track_id)].filter((x): x is string => Boolean(x));
    const nodes: StarNode[] = [];
    for (const id of ids) {
      const n = this.viewMode === "tracks" ? this.dataset.trackById.get(id) : this.dataset.albumByTrackId.get(id);
      if (n && nodes[nodes.length - 1] !== n) nodes.push(n);
    }
    const sig = `${this.viewMode}|${nodes.map((n) => n.index).join(",")}`;
    if (sig === this.radioTrailSig) return;
    this.radioTrailSig = sig;
    this.renderer.setGeodesicPath(nodes);
  }

  private applyMode() {
    if (!this.dataset || !this.renderer) return;
    const nodes = this.viewMode === "tracks" ? this.dataset.tracks : this.dataset.albums;
    this.renderer.setNodes(nodes);
    this.clearSpotlight(false);
    this.syncListeningTrail();
    this.refreshVisibility();
    this.panToPlayingIfNeeded(false);
  }

  private computeLensSet(): Set<string> | null {
    if (this.lens === "all") return null;
    if (this.lens === "queue") {
      return store.queue.length ? new Set(store.queue) : new Set();
    }
    if (this.lens === "filter") {
      if (store.filterLabel && store.visibleIds.length) {
        return new Set(store.visibleIds);
      }
      return null;
    }
    // "gems": unheard high-taste tracks (excluding 0.5★ cuts)
    const unheard = store.tracks.filter((t) => t.play_count === 0 && t.rating !== 0.5);
    const highPrior = unheard.filter((t) => (t.taste_prior ?? -1) >= 0.35);
    if (highPrior.length >= 10) return new Set(highPrior.map((t) => t.id));
    const withPrior = unheard.filter((t) => t.taste_prior != null).sort((a, b) => (b.taste_prior ?? 0) - (a.taste_prior ?? 0));
    if (withPrior.length) {
      const topN = Math.max(10, Math.ceil(withPrior.length * 0.15));
      return new Set(withPrior.slice(0, topN).map((t) => t.id));
    }
    return new Set(unheard.map((t) => t.id));
  }

  private refreshVisibility() {
    if (!this.renderer) return;
    const pathIds = this.pathTracks.length ? new Set(this.pathTracks.map((t) => t.id)) : null;
    const lensSet = this.computeLensSet();
    let filterSet = this.searchSet;
    if (lensSet && this.searchSet) {
      filterSet = new Set([...this.searchSet].filter((id) => lensSet.has(id)));
    } else if (lensSet) {
      filterSet = lensSet;
    }
    this.renderer.updateVisibility(this.spotlightSet, filterSet, store.nowPlayingId, pathIds);
  }

  private onFrame(cam: any, dist: number) {
    if (this.renderer) {
      const b = store.spectrum;
      const bass = ((b[0] ?? 0) + (b[1] ?? 0) + (b[2] ?? 0)) / 3;
      this.renderer.setAudioEnergy(store.status?.playing ? bass : 0);
    }
    const list = this.viewMode === "tracks" ? this.landmarksByMode.tracks : this.landmarksByMode.albums;
    const visible = projectLandmarks(
      list,
      this.labelMode,
      cam,
      dist,
      this.stageEl.clientWidth,
      this.stageEl.clientHeight,
      Boolean(this.spotlight),
      Boolean(this.bridgeEndpoints),
    );
    for (let i = 0; i < this.labelPool.length; i++) {
      const btn = this.labelPool[i];
      const item = visible[i];
      if (!item) {
        btn.hidden = true;
        continue;
      }
      btn.hidden = false;
      btn.dataset.id = item.landmark.id;
      btn.textContent = item.landmark.label;
      btn.classList.toggle("active", this.spotlight?.id === item.landmark.id);
      btn.style.transform = `translate3d(${Math.round(item.sx)}px, ${Math.round(item.sy)}px, 0) translate(-50%, -50%)`;
    }
  }

  private activateSpotlight(lm: Landmark, trigger?: HTMLElement | null) {
    if (!this.dataset || !this.renderer) return;
    const restoreEl = trigger ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    this.spotlight = lm;
    this.spotlightSet = new Set(lm.memberIndices);
    const nodes = this.viewMode === "tracks" ? this.dataset.tracks : this.dataset.albums;
    const members = lm.memberIndices.map((idx) => nodes[idx]).filter(Boolean);
    this.renderer.setSpotlightThreads(members);
    this.renderer.flyTo(lm.x, lm.y, lm.z, 46);
    this.refreshVisibility();

    this.spotlightPill.hidden = false;
    this.spotlightPill.innerHTML = `
      <span class="gx-sp-title">${esc(lm.label)}</span>
      <span class="gx-sp-meta">${lm.albumCount} albums · ${lm.count} ${this.viewMode}</span>
      <button type="button" class="gx-sp-btn" id="gx-sp-play">Play</button>
      <button type="button" class="gx-sp-btn" id="gx-sp-radio">Start Auto DJ</button>
      <button type="button" class="gx-sp-btn" id="gx-sp-clear" aria-label="Clear spotlight">Clear</button>
    `;
    this.spotlightPill.querySelector("#gx-sp-play")?.addEventListener("click", () => {
      const ids = members.flatMap((m) => m.trackIds);
      if (ids.length) void playFrom(ids, 0);
    });
    this.spotlightPill.querySelector("#gx-sp-radio")?.addEventListener("click", () => {
      if (lm.tier === 2) void startRadioWithCrate("label", lm.label);
      else if (lm.tier === 1) void startRadioWithCrate("scene", lm.label);
      else if (members[0]) void startRadioFromTrack(members[0].track.id);
    });
    this.spotlightPill.querySelector("#gx-sp-clear")?.addEventListener("click", () => this.clearSpotlight(true));
    escapeStack.push("gx-spotlight", () => this.clearSpotlight(true), restoreEl);
  }

  private clearSpotlight(refocus: boolean) {
    escapeStack.remove("gx-spotlight");
    this.spotlight = null;
    this.spotlightSet = null;
    this.spotlightPill.hidden = true;
    this.renderer?.setSpotlightThreads([]);
    this.refreshVisibility();
    if (refocus) this.renderer?.resetCamera();
  }

  private bindControls() {
    const btnTracks = this.el.querySelector<HTMLButtonElement>("#gx-mode-tracks")!;
    const btnAlbums = this.el.querySelector<HTMLButtonElement>("#gx-mode-albums")!;
    const setGranularity = (m: "tracks" | "albums") => {
      this.viewMode = m;
      btnTracks.setAttribute("aria-pressed", String(m === "tracks"));
      btnAlbums.setAttribute("aria-pressed", String(m === "albums"));
      this.closeStarCard();
      this.applyMode();
      this.syncRadioTrail();
    };
    btnTracks.addEventListener("click", () => setGranularity("tracks"));
    btnAlbums.addEventListener("click", () => setGranularity("albums"));

    const labelSel = this.el.querySelector<HTMLSelectElement>("#gx-label-mode")!;
    labelSel.addEventListener("change", () => {
      this.labelMode = labelSel.value as LandmarkMode;
    });

    const lensSel = this.el.querySelector<HTMLSelectElement>("#gx-lens")!;
    lensSel.addEventListener("change", () => {
      const next = lensSel.value as "all" | "queue" | "filter" | "gems";
      if (next === "filter" && !store.filterLabel) {
        toast("Pick a playlist, genre, artist, or album in Library first");
        lensSel.value = this.lens;
        return;
      }
      if (next === "queue" && !store.queue.length) {
        toast("Queue is empty — play or enqueue tracks first");
        lensSel.value = this.lens;
        return;
      }
      this.lens = next;
      this.refreshVisibility();
    });

    const palSel = this.el.querySelector<HTMLSelectElement>("#gx-palette")!;
    palSel.value = this.palette;
    palSel.addEventListener("change", () => {
      this.palette = palSel.value as GalaxyPalette;
      uiPrefs.save({ galaxyPalette: this.palette });
      this.renderer?.setPalette(this.palette);
    });

    const btnAudition = this.el.querySelector<HTMLButtonElement>("#gx-audition")!;
    btnAudition.addEventListener("click", () => {
      this.auditionLatched = !this.auditionLatched;
      btnAudition.setAttribute("aria-pressed", String(this.auditionLatched));
      uiPrefs.save({ galaxyAudition: this.auditionLatched });
      if (!this.auditionLatched && !this.altHeld) {
        this.stopPreviewNow();
      } else if (this.auditionLatched) {
        if (store.status?.dac_locked) {
          toast("Unlock DAC to audition stars");
        } else if (this.active && this.hoveredNode) {
          this.schedulePreview(this.hoveredNode);
        }
      }
    });

    const btnFollow = this.el.querySelector<HTMLButtonElement>("#gx-follow")!;
    btnFollow.addEventListener("click", () => {
      this.followPlaying = !this.followPlaying;
      btnFollow.setAttribute("aria-pressed", String(this.followPlaying));
      if (this.followPlaying) this.panToPlayingIfNeeded(false);
    });

    this.clearTrailBtn.addEventListener("click", () => {
      this.playedTrailIds = store.nowPlayingId ? [store.nowPlayingId] : [];
      this.syncListeningTrail();
    });

    this.el.querySelector("#gx-reset")?.addEventListener("click", () => {
      this.clearSpotlight(false);
      this.renderer?.resetCamera();
    });

    window.addEventListener("keydown", (e) => {
      if (e.key === "Alt") {
        if (this.active) e.preventDefault();
        if (!this.altHeld) {
          this.altHeld = true;
          if (this.active && this.hoveredNode) this.schedulePreview(this.hoveredNode);
        }
      }
    });
    window.addEventListener("keyup", (e) => {
      if (e.key === "Alt") {
        if (this.active) e.preventDefault();
        this.altHeld = false;
        if (!this.auditionLatched) this.stopPreviewNow();
      }
    });
    window.addEventListener("blur", () => {
      this.altHeld = false;
      this.stopPreviewNow();
    });
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) this.stopPreviewNow();
    });
  }

  private bindCanvasEvents() {
    if (!this.renderer) return;
    const canvas = this.renderer.canvas;
    let downX = 0;
    let downY = 0;

    canvas.addEventListener("pointerdown", (e) => {
      downX = e.clientX;
      downY = e.clientY;
    });

    canvas.addEventListener("pointermove", (e) => {
      if (!this.active || !this.renderer) return;
      // Keep altHeld in sync even if Windows/WebView2 swallows keyup or steals focus on Alt.
      if (e.altKey !== this.altHeld) {
        this.altHeld = e.altKey;
        if (!this.altHeld && !this.auditionLatched) this.stopPreviewNow();
      }
      if (e.buttons !== 0) {
        // User is dragging/orbiting the camera — pause hover audition until release.
        this.hoverTag.hidden = true;
        this.renderer.setHoveredStar(null);
        this.hoveredNode = null;
        this.stopPreviewNow();
        return;
      }
      const prevId = this.hoveredNode?.id ?? null;
      const node = this.renderer.pickStar(e.clientX, e.clientY);
      this.hoveredNode = node;
      canvas.style.cursor = node ? "pointer" : "grab";

      if (!node) {
        this.hoverTag.hidden = true;
        this.renderer.setHoveredStar(null);
        if (this.previewingId) this.stopPreviewNow();
        clearTimeout(this.previewTimer);
        return;
      }

      if (node.id !== prevId) {
        this.renderer.setHoveredStar(node);
        this.htTitle.textContent = node.track.title;
        this.htSub.textContent = [node.track.artist, node.track.album].filter(Boolean).join(" · ");
        void drawCover(this.htCover, node.track, false, 2);
      }

      const rect = this.stageEl.getBoundingClientRect();
      this.hoverTag.hidden = false;
      this.hoverTag.style.left = `${Math.min(rect.width - 270, Math.max(12, e.clientX - rect.left + 14))}px`;
      this.hoverTag.style.top = `${Math.min(rect.height - 56, Math.max(54, e.clientY - rect.top - 12))}px`;

      if (this.altHeld || this.auditionLatched) {
        this.schedulePreview(node);
      }
    });

    canvas.addEventListener("pointerleave", () => {
      this.hoveredNode = null;
      this.hoverTag.hidden = true;
      this.renderer?.setHoveredStar(null);
      this.stopPreviewNow();
    });

    canvas.addEventListener("click", (e) => {
      if (Math.hypot(e.clientX - downX, e.clientY - downY) > 6) return;
      const node = this.renderer?.pickStar(e.clientX, e.clientY) ?? null;
      if (!node) {
        this.closeStarCard();
        if (this.spotlight) this.clearSpotlight(false);
        return;
      }
      const rect = this.stageEl.getBoundingClientRect();
      this.renderStarCard(node, e.clientX - rect.left, e.clientY - rect.top);
    });

    canvas.addEventListener("dblclick", (e) => {
      const node = this.renderer?.pickStar(e.clientX, e.clientY);
      if (node) void playFrom(node.trackIds, 0);
    });
  }

  private schedulePreview(node: StarNode) {
    if (this.previewingId === node.id) return;
    clearTimeout(this.previewTimer);
    this.previewTimer = window.setTimeout(() => {
      if (!this.active || (!this.altHeld && !this.auditionLatched)) return;
      if (this.hoveredNode?.id !== node.id) return;
      this.previewingId = node.id;
      api.previewTrack(node.id, 0.35).catch((err) => {
        if (this.previewingId === node.id) this.previewingId = null;
        const msg = String(err);
        const now = performance.now();
        if (msg.includes("DAC_LOCKED")) {
          if (now - this.lastDacToastAt > 5000) {
            this.lastDacToastAt = now;
            toast("Unlock DAC to audition stars");
          }
        } else if (now - this.lastPreviewErrToastAt > 4000) {
          this.lastPreviewErrToastAt = now;
          toast(`Audition failed: ${msg}`, "error");
        }
      });
    }, 180);
  }

  private stopPreviewNow() {
    clearTimeout(this.previewTimer);
    if (this.previewingId !== null) {
      this.previewingId = null;
      api.stopPreview().catch(() => {});
    }
  }

  private renderStarCard(node: StarNode, px: number, py: number) {
    const restoreEl = document.activeElement instanceof HTMLElement ? document.activeElement : this.renderer?.canvas ?? null;
    const t = node.track;
    const canBridgeNow = store.nowPlayingId != null && store.nowPlayingId !== t.id;
    const rect = this.stageEl.getBoundingClientRect();
    const left = Math.min(Math.max(12, px + 14), Math.max(12, rect.width - 310));
    const top = Math.min(Math.max(56, py - 20), Math.max(56, rect.height - 200));

    this.starCard.hidden = false;
    this.starCard.style.left = `${left}px`;
    this.starCard.style.top = `${top}px`;
    this.starCard.innerHTML = `
      <div class="gx-sc-head">
        <canvas class="gx-sc-cover" width="64" height="64"></canvas>
        <div class="gx-sc-meta">
          <div class="gx-sc-title">${esc(t.title)}</div>
          <div class="gx-sc-sub">${esc(t.artist)}</div>
          <div class="gx-sc-sub">${esc([t.album, t.year].filter(Boolean).join(" · "))}</div>
        </div>
        <button type="button" class="ibtn gx-sc-close" aria-label="Close">✕</button>
      </div>
      <div class="gx-sc-actions">
        <button type="button" class="gx-sc-btn primary" id="gx-sc-play">Play</button>
        <button type="button" class="gx-sc-btn" id="gx-sc-bridge" ${canBridgeNow ? "" : "disabled"}>Bridge from playing</button>
        <button type="button" class="gx-sc-btn" id="gx-sc-next">Queue next</button>
        <button type="button" class="gx-sc-btn" id="gx-sc-radio">DJ Mode</button>
      </div>
    `;

    const cov = this.starCard.querySelector<HTMLCanvasElement>(".gx-sc-cover")!;
    void drawCover(cov, t, false);

    this.starCard.querySelector(".gx-sc-close")?.addEventListener("click", () => this.closeStarCard());
    this.starCard.querySelector("#gx-sc-play")?.addEventListener("click", () => void playFrom(node.trackIds, 0));
    this.starCard.querySelector("#gx-sc-next")?.addEventListener("click", () => {
      enqueueAfterCurrent(node.trackIds);
      toast(`Queued next: ${t.title}`);
    });
    this.starCard.querySelector("#gx-sc-radio")?.addEventListener("click", () => {
      this.closeStarCard();
      void startRadioFromTrack(t.id);
    });
    this.starCard.querySelector("#gx-sc-bridge")?.addEventListener("click", () => {
      const curId = store.nowPlayingId;
      if (!curId || !this.dataset) return;
      this.bridgeEndpoints = [curId, node.id];
      this.closeStarCard();
      void this.buildGeodesicPath();
    });
    escapeStack.push("gx-star-card", () => this.closeStarCard(), restoreEl);
  }

  private closeStarCard() {
    escapeStack.remove("gx-star-card");
    this.starCard.hidden = true;
  }

  private async buildGeodesicPath() {
    if (!this.bridgeEndpoints || !this.dataset) return;
    const run = this.geodesicRunner.next();
    const [fromId, toId] = this.bridgeEndpoints;
    const hops = Math.max(1, this.pathTrackCount - 1);
    let offline = false;
    let ids: string[];
    try {
      ids = await api.geodesic(fromId, toId, hops, true);
    } catch {
      offline = true;
      const a = this.dataset.trackById.get(fromId);
      const b = this.dataset.trackById.get(toId);
      ids = a && b ? this.offlineBridge(a, b, hops) : [fromId, toId];
    }
    if (!run.isCurrent() || !this.dataset) return;

    this.pathOffline = offline;
    this.pathTracks = ids.map((id) => store.byId.get(id)).filter((t): t is Track => Boolean(t));
    const nodes = this.pathTracks
      .map((t) =>
        this.viewMode === "tracks" ? this.dataset!.trackById.get(t.id) : this.dataset!.albumByTrackId.get(t.id),
      )
      .filter((n): n is StarNode => Boolean(n));
    this.renderer?.setGeodesicPath(nodes);
    this.refreshVisibility();
    this.renderPathStrip();
  }

  private offlineBridge(a: StarNode, b: StarNode, hops: number): string[] {
    if (!this.dataset) return [a.id, b.id];
    const pool = this.dataset.tracks;
    const out: string[] = [a.id];
    const used = new Set<string>([a.id, b.id]);
    for (let step = 1; step < hops; step++) {
      const f = step / hops;
      const tx = a.x + (b.x - a.x) * f;
      const ty = a.y + (b.y - a.y) * f;
      const tz = a.z + (b.z - a.z) * f;
      let best: StarNode | null = null;
      let bestD2 = Infinity;
      for (const n of pool) {
        if (used.has(n.id) || n.isRepelled) continue;
        const d2 = (n.x - tx) ** 2 + (n.y - ty) ** 2 + (n.z - tz) ** 2;
        if (d2 < bestD2) {
          bestD2 = d2;
          best = n;
        }
      }
      if (best) {
        used.add(best.id);
        out.push(best.id);
      }
    }
    out.push(b.id);
    return out;
  }

  private renderPathStrip() {
    if (!this.bridgeEndpoints) {
      this.pathStrip.hidden = true;
      return;
    }
    this.pathStrip.hidden = false;
    const countOpts = [6, 8, 12, 16]
      .map((n) => `<option value="${n}" ${this.pathTrackCount === n ? "selected" : ""}>${n} tracks</option>`)
      .join("");

    const chips = this.pathTracks
      .map(
        (t, i) => `
          <div class="gx-hop-chip" data-tid="${esc(t.id)}">
            <span class="gx-hop-num">${i + 1}</span>
            <span class="gx-hop-txt">${esc(t.title)} <span class="gx-hop-art">· ${esc(t.artist)}</span></span>
            <button type="button" class="gx-hop-rm" data-rm="${i}" aria-label="Remove ${esc(t.title)}">×</button>
          </div>`,
      )
      .join("");

    this.pathStrip.innerHTML = `
      <div class="gx-ps-head">
        <span class="gx-ps-title">Flight path${this.pathOffline ? " (Offline bridge)" : ""}</span>
        <select id="gx-ps-hops" class="gx-select" aria-label="Track count">${countOpts}</select>
        <div class="gx-ps-actions">
          <button type="button" class="gx-sc-btn" id="gx-ps-bridge" ${this.pathTracks.length ? "" : "disabled"}>Bridge after current</button>
          <button type="button" class="gx-sc-btn primary" id="gx-ps-play" ${this.pathTracks.length ? "" : "disabled"}>Play journey</button>
          <button type="button" class="gx-sc-btn" id="gx-ps-clear">Close</button>
        </div>
      </div>
      <div class="gx-ps-chips" role="region" aria-label="Flight path tracks" tabindex="0">${chips}</div>
    `;

    this.pathStrip.querySelector<HTMLSelectElement>("#gx-ps-hops")?.addEventListener("change", (e) => {
      this.pathTrackCount = Number((e.target as HTMLSelectElement).value);
      void this.buildGeodesicPath();
    });
    this.pathStrip.querySelector("#gx-ps-bridge")?.addEventListener("click", () => {
      const cur = store.nowPlayingId;
      const ids = this.pathTracks.map((t) => t.id).filter((id) => id !== cur);
      if (ids.length) {
        enqueueAfterCurrent(ids);
        toast(`Bridged ${ids.length} tracks into queue`);
      }
    });
    this.pathStrip.querySelector("#gx-ps-play")?.addEventListener("click", () => {
      const ids = this.pathTracks.map((t) => t.id);
      if (ids.length) void playFrom(ids, 0);
    });
    this.pathStrip.querySelector("#gx-ps-clear")?.addEventListener("click", () => {
      this.bridgeEndpoints = null;
      this.pathTracks = [];
      this.renderer?.setGeodesicPath([]);
      this.refreshVisibility();
      this.renderPathStrip();
      this.syncRadioTrail();
    });
    this.pathStrip.querySelectorAll<HTMLElement>(".gx-hop-chip").forEach((chip) => {
      chip.addEventListener("click", (e) => {
        if ((e.target as HTMLElement).closest("[data-rm]")) return;
        const tid = chip.dataset.tid;
        if (tid) this.focusTrack(tid, false);
      });
    });
    this.pathStrip.querySelectorAll<HTMLButtonElement>("[data-rm]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const idx = Number(btn.dataset.rm);
        this.pathTracks.splice(idx, 1);
        const nodes = this.pathTracks
          .map((t) =>
            this.viewMode === "tracks" ? this.dataset?.trackById.get(t.id) : this.dataset?.albumByTrackId.get(t.id),
          )
          .filter((n): n is StarNode => Boolean(n));
        this.renderer?.setGeodesicPath(nodes);
        this.refreshVisibility();
        this.renderPathStrip();
      });
    });
  }
}
