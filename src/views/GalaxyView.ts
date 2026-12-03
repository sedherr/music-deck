// Stage 3: 3D CLAP Sonic Galaxy Tab ("Planetarium Star-Chart").

import { api, type Track } from "../api";
import { drawCover } from "../covers";
import { enqueueAfterCurrent, playFrom, store, toast } from "../store";
import { buildGalaxyDataset, type GalaxyDataset, type StarNode } from "../galaxy/data";
import { buildLandmarks, projectLandmarks, type Landmark, type LandmarkMode } from "../galaxy/landmarks";
import { GalaxyRenderer, type LensState } from "../galaxy/renderer";

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);

export class GalaxyView {
  readonly el = document.createElement("section");

  private stageEl!: HTMLElement;
  private labelsLayer!: HTMLElement;
  private labelPool: HTMLButtonElement[] = [];
  private hoverTag!: HTMLElement;
  private starCard!: HTMLElement;
  private spotlightPill!: HTMLElement;
  private pathStrip!: HTMLElement;

  private renderer: GalaxyRenderer | null = null;
  private dataset: GalaxyDataset | null = null;
  private landmarksByMode: { tracks: Landmark[]; albums: Landmark[] } = { tracks: [], albums: [] };

  private active = false;
  private viewMode: "tracks" | "albums" = "tracks";
  private labelMode: LandmarkMode = "auto";
  private lens: LensState = { beacons: false, gems: false, dimRepelled: true };
  private followPlaying = true;
  private auditionLatched = false;
  private altHeld = false;

  private spotlight: Landmark | null = null;
  private spotlightSet: Set<number> | null = null;
  private searchSet: Set<string> | null = null;

  private hoveredNode: StarNode | null = null;
  private previewTimer = 0;
  private previewingId: string | null = null;
  private lastDacToastAt = 0;

  private pathAnchors: StarNode[] = [];
  private pathHops = 8;
  private pathAvoidNeg = true;
  private pathTracks: Track[] = [];
  private pathOffline = false;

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
          <button type="button" class="gx-pill" id="gx-lens-beacons" aria-pressed="false">5.0★ beacons</button>
          <button type="button" class="gx-pill" id="gx-lens-gems" aria-pressed="false">Unheard gems</button>
          <button type="button" class="gx-pill" id="gx-lens-repel" aria-pressed="true">Dim 0.5★</button>
        </div>

        <div class="galaxy-bar">
          <button type="button" class="gx-pill" id="gx-audition" aria-pressed="false" title="Hold Alt + hover a star, or toggle on">Audition (Alt)</button>
          <button type="button" class="gx-pill" id="gx-follow" aria-pressed="true">Follow playing</button>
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
    this.starCard = this.el.querySelector("#gx-star-card")!;
    this.spotlightPill = this.el.querySelector("#gx-spotlight")!;
    this.pathStrip = this.el.querySelector("#gx-path-strip")!;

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
        if (lm) this.activateSpotlight(lm);
      });
      this.labelPool.push(b);
      this.labelsLayer.append(b);
    }

    this.bindControls();
    store.sub("tracks", () => void this.rebuildDataset());
    store.sub("tracks-meta", () => this.refreshVisibility());
    store.sub("nowplaying", () => {
      this.refreshVisibility();
      if (this.active && this.followPlaying && store.nowPlayingId && !this.pathAnchors.length) {
        this.focusTrack(store.nowPlayingId, false);
      }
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
      this.bindCanvasEvents();
      if (store.tracks.length && !this.dataset) void this.rebuildDataset();
      else if (this.dataset) this.applyMode();
    }
    this.renderer?.setActive(on);
    if (!on) this.stopPreviewNow();
  }

  setSearchMatches(ids: string[], query: string) {
    this.searchSet = query.trim() && ids.length ? new Set(ids) : null;
    this.refreshVisibility();
    if (this.active && ids.length && query.trim()) {
      this.focusTrack(ids[0], false);
    }
  }

  focusTrack(trackId: string, openCard = true) {
    if (!this.dataset || !this.renderer) return;
    const node =
      this.viewMode === "tracks"
        ? this.dataset.trackById.get(trackId)
        : this.dataset.albumByTrackId.get(trackId);
    if (!node) return;
    this.renderer.flyTo(node.x, node.y, node.z, 24);
    if (openCard) {
      this.renderStarCard(node, this.stageEl.clientWidth * 0.5, this.stageEl.clientHeight * 0.45);
    }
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
  }

  private applyMode() {
    if (!this.dataset || !this.renderer) return;
    const nodes = this.viewMode === "tracks" ? this.dataset.tracks : this.dataset.albums;
    this.renderer.setNodes(nodes);
    this.clearSpotlight(false);
    this.refreshVisibility();
  }

  private refreshVisibility() {
    if (!this.renderer) return;
    const pathIds = this.pathTracks.length ? new Set(this.pathTracks.map((t) => t.id)) : null;
    this.renderer.updateVisibility(this.lens, this.spotlightSet, this.searchSet, store.nowPlayingId, pathIds);
  }

  private onFrame(cam: any, dist: number) {
    const list = this.viewMode === "tracks" ? this.landmarksByMode.tracks : this.landmarksByMode.albums;
    const visible = projectLandmarks(list, this.labelMode, cam, dist, this.stageEl.clientWidth, this.stageEl.clientHeight);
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

  private activateSpotlight(lm: Landmark) {
    if (!this.dataset || !this.renderer) return;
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
      <button type="button" class="gx-sp-btn" id="gx-sp-clear" aria-label="Clear spotlight">Clear</button>
    `;
    this.spotlightPill.querySelector("#gx-sp-play")?.addEventListener("click", () => {
      const ids = members.flatMap((m) => m.trackIds);
      if (ids.length) void playFrom(ids, 0);
    });
    this.spotlightPill.querySelector("#gx-sp-clear")?.addEventListener("click", () => this.clearSpotlight(true));
  }

  private clearSpotlight(refocus: boolean) {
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
    };
    btnTracks.addEventListener("click", () => setGranularity("tracks"));
    btnAlbums.addEventListener("click", () => setGranularity("albums"));

    const labelSel = this.el.querySelector<HTMLSelectElement>("#gx-label-mode")!;
    labelSel.addEventListener("change", () => {
      this.labelMode = labelSel.value as LandmarkMode;
    });

    const bindLens = (sel: string, key: keyof LensState) => {
      const b = this.el.querySelector<HTMLButtonElement>(sel)!;
      b.addEventListener("click", () => {
        this.lens[key] = !this.lens[key];
        b.setAttribute("aria-pressed", String(this.lens[key]));
        this.refreshVisibility();
      });
    };
    bindLens("#gx-lens-beacons", "beacons");
    bindLens("#gx-lens-gems", "gems");
    bindLens("#gx-lens-repel", "dimRepelled");

    const btnAudition = this.el.querySelector<HTMLButtonElement>("#gx-audition")!;
    btnAudition.addEventListener("click", () => {
      this.auditionLatched = !this.auditionLatched;
      btnAudition.setAttribute("aria-pressed", String(this.auditionLatched));
      if (!this.auditionLatched && !this.altHeld) this.stopPreviewNow();
    });

    const btnFollow = this.el.querySelector<HTMLButtonElement>("#gx-follow")!;
    btnFollow.addEventListener("click", () => {
      this.followPlaying = !this.followPlaying;
      btnFollow.setAttribute("aria-pressed", String(this.followPlaying));
    });

    this.el.querySelector("#gx-reset")?.addEventListener("click", () => {
      this.clearSpotlight(false);
      this.renderer?.resetCamera();
    });

    window.addEventListener("keydown", (e) => {
      if (e.key === "Alt" && !this.altHeld) {
        this.altHeld = true;
        if (this.active && this.hoveredNode) this.schedulePreview(this.hoveredNode);
      } else if (e.key === "Escape" && this.active) {
        this.closeStarCard();
      }
    });
    window.addEventListener("keyup", (e) => {
      if (e.key === "Alt") {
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
      const node = this.renderer.pickStar(e.clientX, e.clientY);
      this.hoveredNode = node;
      canvas.style.cursor = node ? "pointer" : "grab";

      if (!node) {
        this.hoverTag.hidden = true;
        if (this.previewingId) this.stopPreviewNow();
        clearTimeout(this.previewTimer);
        return;
      }

      const rect = this.stageEl.getBoundingClientRect();
      this.hoverTag.hidden = false;
      this.hoverTag.textContent = `${node.track.title} · ${node.track.artist}`;
      this.hoverTag.style.left = `${Math.min(rect.width - 220, Math.max(12, e.clientX - rect.left + 14))}px`;
      this.hoverTag.style.top = `${Math.min(rect.height - 36, Math.max(54, e.clientY - rect.top - 12))}px`;

      if (this.altHeld || this.auditionLatched) {
        this.schedulePreview(node);
      }
    });

    canvas.addEventListener("pointerleave", () => {
      this.hoveredNode = null;
      this.hoverTag.hidden = true;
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
        const msg = String(err);
        if (msg.includes("DAC_LOCKED")) {
          const now = performance.now();
          if (now - this.lastDacToastAt > 3000) {
            this.lastDacToastAt = now;
            toast("Unlock DAC to audition stars");
          }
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
    const t = node.track;
    const canBridgeNow = store.nowPlayingId != null && store.nowPlayingId !== t.id;
    const hasStart = this.pathAnchors.length > 0;
    const rect = this.stageEl.getBoundingClientRect();
    const left = Math.min(Math.max(12, px + 14), Math.max(12, rect.width - 310));
    const top = Math.min(Math.max(56, py - 20), Math.max(56, rect.height - 230));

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
        <button type="button" class="gx-sc-btn" id="gx-sc-path">${hasStart ? "Add stop" : "Start path here"}</button>
        <button type="button" class="gx-sc-btn" id="gx-sc-next">Queue next</button>
        <button type="button" class="gx-sc-btn" id="gx-sc-jar">Sample Jar</button>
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
    this.starCard.querySelector("#gx-sc-jar")?.addEventListener("click", () => {
      void api.stageRoulette(t.id, "track").then(() => toast(`Saved to Sample Jar: ${t.title}`)).catch((e) => toast(String(e), "error"));
    });
    this.starCard.querySelector("#gx-sc-bridge")?.addEventListener("click", () => {
      const curId = store.nowPlayingId;
      if (!curId || !this.dataset) return;
      const curNode =
        (this.viewMode === "tracks" ? this.dataset.trackById.get(curId) : this.dataset.albumByTrackId.get(curId)) ??
        this.dataset.trackById.get(curId);
      if (!curNode) return;
      this.pathAnchors = [curNode, node];
      void this.buildGeodesicPath();
    });
    this.starCard.querySelector("#gx-sc-path")?.addEventListener("click", () => {
      this.pathAnchors.push(node);
      if (this.pathAnchors.length >= 2) {
        void this.buildGeodesicPath();
      } else {
        this.renderPathStrip();
        toast(`Path start: ${t.title}. Click another star to connect.`);
      }
    });
  }

  private closeStarCard() {
    this.starCard.hidden = true;
  }

  private async buildGeodesicPath() {
    if (this.pathAnchors.length < 2 || !this.dataset) return;
    const legs = this.pathAnchors.length - 1;
    const perLeg = Math.max(3, Math.round(this.pathHops / legs));
    const combined: string[] = [];
    this.pathOffline = false;

    for (let i = 0; i < legs; i++) {
      const a = this.pathAnchors[i];
      const b = this.pathAnchors[i + 1];
      try {
        const seg = await api.geodesic(a.id, b.id, perLeg, this.pathAvoidNeg);
        for (const id of seg) {
          if (combined[combined.length - 1] !== id) combined.push(id);
        }
      } catch {
        this.pathOffline = true;
        const seg = this.offlineBridge(a, b, perLeg);
        for (const id of seg) {
          if (combined[combined.length - 1] !== id) combined.push(id);
        }
      }
    }

    this.pathTracks = combined.map((id) => store.byId.get(id)).filter((t): t is Track => Boolean(t));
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
        if (used.has(n.id)) continue;
        if (this.pathAvoidNeg && n.isRepelled) continue;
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
    if (!this.pathAnchors.length) {
      this.pathStrip.hidden = true;
      return;
    }
    this.pathStrip.hidden = false;
    const hopsOpts = [4, 6, 8, 12, 16]
      .map((n) => `<option value="${n}" ${this.pathHops === n ? "selected" : ""}>${n} hops</option>`)
      .join("");

    const chips = this.pathTracks.length
      ? this.pathTracks
          .map(
            (t, i) => `
          <div class="gx-hop-chip" data-i="${i}">
            <span class="gx-hop-num">${i + 1}</span>
            <span class="gx-hop-txt">${esc(t.title)}</span>
            <button type="button" class="gx-hop-rm" data-rm="${i}" aria-label="Remove ${esc(t.title)}">×</button>
          </div>`,
          )
          .join("")
      : `<span class="muted">Select a destination star to draw the flight path.</span>`;

    this.pathStrip.innerHTML = `
      <div class="gx-ps-head">
        <span class="gx-ps-title">Flight path${this.pathOffline ? " (Offline bridge)" : ""}</span>
        <select id="gx-ps-hops" class="gx-select">${hopsOpts}</select>
        <button type="button" class="gx-pill" id="gx-ps-avoid" aria-pressed="${this.pathAvoidNeg}">Avoid 0.5★</button>
        <div class="gx-ps-actions">
          <button type="button" class="gx-sc-btn" id="gx-ps-bridge" ${this.pathTracks.length ? "" : "disabled"}>Bridge after current</button>
          <button type="button" class="gx-sc-btn primary" id="gx-ps-play" ${this.pathTracks.length ? "" : "disabled"}>Play journey</button>
          <button type="button" class="gx-sc-btn" id="gx-ps-clear">Close</button>
        </div>
      </div>
      <div class="gx-ps-chips" role="region" aria-label="Flight path tracks" tabindex="0">${chips}</div>
    `;

    this.pathStrip.querySelector<HTMLSelectElement>("#gx-ps-hops")?.addEventListener("change", (e) => {
      this.pathHops = Number((e.target as HTMLSelectElement).value);
      void this.buildGeodesicPath();
    });
    this.pathStrip.querySelector("#gx-ps-avoid")?.addEventListener("click", () => {
      this.pathAvoidNeg = !this.pathAvoidNeg;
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
      this.pathAnchors = [];
      this.pathTracks = [];
      this.renderer?.setGeodesicPath([]);
      this.refreshVisibility();
      this.renderPathStrip();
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
