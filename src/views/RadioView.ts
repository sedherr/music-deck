// Stage 4: 2-Deck Screw-to-Slush DJ Mode (Layout B × LibraryView charcoal aesthetic).

import { api, type RadioCrates, type RadioDeckSnapshot, type RadioParams, type RadioStatePayload } from "../api";
import { drawCover } from "../covers";
import { bindPointerScrub, isEditableTarget } from "../dom";
import { store, toast } from "../store";

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);

const PRESETS: { id: string; label: string; screw: number; drift: number; gravity: number; unheard: number; autoChop: boolean }[] = [
  { id: "blend", label: "Blend", screw: 0, drift: 0.35, gravity: 0.70, unheard: 0.25, autoChop: false },
  { id: "screw", label: "Screw-to-slush", screw: -18, drift: 0.35, gravity: 0.70, unheard: 0.25, autoChop: true },
  { id: "halftime", label: "140↔70 Half-time", screw: -8, drift: 0.55, gravity: 0.60, unheard: 0.30, autoChop: false },
  { id: "anchors", label: "5.0★ Anchors", screw: -6, drift: 0.20, gravity: 0.90, unheard: 0.15, autoChop: false },
  { id: "unheard", label: "Unheard crate", screw: -12, drift: 0.45, gravity: 0.65, unheard: 0.85, autoChop: false },
  { id: "seed", label: "Seed", screw: -14, drift: 0.40, gravity: 0.50, unheard: 0.40, autoChop: false },
];

/** Decoded DJ waveform peaks.
 *  `rp54`: [peak_u8, low_u8, mid_u8, high_u8] per 10 ms bin (3-band spectral);
 *  `rp53`: [min_i8, max_i8, rms_u8] per 20 ms bin; `rp50`: [min_i8, max_i8] per 20 ms bin;
 *  `cat512`: whole-track [min_i8, max_i8] pairs from the catalog (stand-in until the deck decodes). */
interface PeakEntry {
  kind: "rp54" | "rp53" | "rp50" | "cat512";
  offsetMs: number;
  binMs: number;
  stride: number;
  i8: Int8Array;
  u8: Uint8Array;
  nBins: number;
}

const DEFAULT_HALF_WINDOW_MS = 8000;
const MIN_HALF_WINDOW_MS = 4000;
const MAX_HALF_WINDOW_MS = 24000;
const SEEK_THROTTLE_MS = 40;

type DeckId = "A" | "B";

/** One waveform column/bin, all normalised 0..1: silhouette above/below the axis, mid body, sub-bass core. */
interface Col {
  top: number;
  bot: number;
  mid: number;
  low: number;
}

interface ScrubState {
  deck: DeckId;
  pointerId: number;
  startX: number;
  startPos: number;
  posMs: number;
  durMs: number;
  lastSentAt: number;
  sentMs: number;
  timer: number;
}

export class RadioView {
  readonly el = document.createElement("section");
  private params: RadioParams = {
    station: "blend",
    crate_type: "none",
    crate_value: null,
    seed_track_id: null,
    seed_query: null,
    screw_bias_pct: 0,
    arc_drift: 0.35,
    anchor_gravity: 0.70,
    unheard_ratio: 0.25,
    bumper_mode: "cuts",
    auto_chop: PRESETS.find((p) => p.id === "blend")!.autoChop,
  };
  private paramTimer = 0;
  private paramsDirty = false;
  private paramsInFlight = 0;
  private peakCache = new Map<string, PeakEntry>();
  private peakFetching = new Set<string>();
  private peakRefetch = new Set<string>();
  private peakFetchAt = new Map<string, number>();
  private lastPeaksSeq = -1;
  private lastChopSeq = -1;
  private chopVisualUntil = 0;
  private chopLabel = "1B CHOP";
  private chopDelayMs = 600;
  private lastStateAt = performance.now();
  private rafId = 0;
  private crates: RadioCrates | null = null;
  private tuningOpen = false;
  private railTab: "upcoming" | "played" = "upcoming";
  private railSig = "";
  private deckActionSig: Record<DeckId, string> = { A: "", B: "" };
  /** Visible half-window (ms either side of the playhead); eased toward `zoomTarget` on wheel. */
  private halfWindowMs = DEFAULT_HALF_WINDOW_MS;
  private zoomTarget = DEFAULT_HALF_WINDOW_MS;
  private scrub: ScrubState | null = null;
  /** Optimistic local platter position after a scrub, held until the engine state catches up. */
  private scrubHold: Partial<Record<DeckId, { posMs: number; until: number }>> = {};
  private drawPending = 0;

  constructor() {
    this.el.className = "radio-view";
    this.el.setAttribute("aria-label", "Auto DJ");
    this.render();
    this.bindDelegated();
    store.sub("radio", () => this.syncFromStore());
    void api
      .listRadioCrates()
      .then((c) => {
        this.crates = c;
        this.fillCrateSelect();
      })
      .catch(() => {
        /* crates are optional — the select keeps "All crates" */
      });
    document.addEventListener("keydown", (e) => this.onKey(e));
  }

  mount(host: HTMLElement) {
    host.append(this.el);
  }

  startFromTrack(trackId: string) {
    this.params.station = "seed";
    this.params.seed_track_id = trackId;
    this.params.seed_query = null;
    void api.radioStart(this.params).catch((e) => toast(String(e), "error"));
    this.render();
  }

  private syncFromStore() {
    const rs = store.radio;
    if (!rs) return;
    if (rs.active && !this.paramsDirty && this.paramsInFlight === 0) {
      this.params = { ...this.params, ...rs.params };
    }
    this.lastStateAt = performance.now();
    const seqChanged = rs.peaks_seq !== this.lastPeaksSeq;
    this.lastPeaksSeq = rs.peaks_seq;
    const cSeq = rs.chop_seq ?? 0;
    if ((this.lastChopSeq >= 0 && cSeq !== this.lastChopSeq) || rs.chop_active) {
      this.chopVisualUntil = Math.max(this.chopVisualUntil, performance.now() + 700);
      if (rs.chop_pattern) this.chopLabel = rs.chop_pattern;
      if (rs.chop_delay_ms) this.chopDelayMs = rs.chop_delay_ms;
    }
    this.lastChopSeq = cSeq;
    this.ensurePeaks(rs.deck_a.track_id, seqChanged);
    this.ensurePeaks(rs.deck_b.track_id, seqChanged);
    this.updateDynamic(rs);
    this.ensureRaf();
  }

  // ------------------------------------------------------------------ peaks

  private ensurePeaks(trackId: string | null, seqChanged: boolean) {
    if (!trackId) return;
    const cached = this.peakCache.get(trackId);
    // The catalog fallback is replaced by real RP53 peaks once the deck decodes; poll gently.
    const staleCat = cached?.kind === "cat512" && performance.now() - (this.peakFetchAt.get(trackId) ?? 0) > 1000;
    if (cached && !seqChanged && !staleCat) return;
    if (this.peakFetching.has(trackId)) {
      if (seqChanged) this.peakRefetch.add(trackId);
      return;
    }
    this.fetchPeaks(trackId);
  }

  private fetchPeaks(trackId: string) {
    this.peakFetching.add(trackId);
    this.peakFetchAt.set(trackId, performance.now());
    void api
      .loadRadioPeaks(trackId)
      .then((buf) => {
        const entry = RadioView.parsePeaks(buf);
        if (entry) {
          this.peakCache.delete(trackId); // re-insert → most recently used
          this.peakCache.set(trackId, entry);
          while (this.peakCache.size > 16) {
            const first = this.peakCache.keys().next().value;
            if (first === undefined) break;
            this.peakCache.delete(first);
            this.peakFetchAt.delete(first);
          }
        }
      })
      .catch(() => {})
      .finally(() => {
        this.peakFetching.delete(trackId);
        if (this.peakRefetch.delete(trackId)) this.fetchPeaks(trackId);
      });
  }

  private static parsePeaks(buf: ArrayBuffer | null | undefined): PeakEntry | null {
    if (!buf || buf.byteLength < 2) return null;
    const u8all = new Uint8Array(buf);
    const magic = buf.byteLength >= 8 ? String.fromCharCode(u8all[0], u8all[1], u8all[2], u8all[3]) : "";
    const fmt =
      magic === "RP54" ? { kind: "rp54" as const, binMs: 10, stride: 4 }
      : magic === "RP53" ? { kind: "rp53" as const, binMs: 20, stride: 3 }
      : magic === "RP50" ? { kind: "rp50" as const, binMs: 20, stride: 2 }
      : null;
    if (fmt) {
      const offsetMs = new DataView(buf).getUint32(4, true);
      const nBins = Math.floor((buf.byteLength - 8) / fmt.stride);
      return {
        ...fmt,
        offsetMs,
        i8: new Int8Array(buf, 8, nBins * fmt.stride),
        u8: new Uint8Array(buf, 8, nBins * fmt.stride),
        nBins,
      };
    }
    const nBins = Math.floor(buf.byteLength / 2);
    return { kind: "cat512", offsetMs: 0, binMs: 0, stride: 2, i8: new Int8Array(buf, 0, nBins * 2), u8: new Uint8Array(buf, 0, nBins * 2), nBins };
  }

  /** Decode bin `b` into `out` (normalised 0..1). Legacy formats carry no band split → no gold core. */
  private static readBin(e: PeakEntry, b: number, out: Col) {
    const o = b * e.stride;
    if (e.kind === "rp54") {
      const pk = e.u8[o] / 255;
      out.top = pk;
      out.bot = pk;
      out.mid = Math.min(pk, e.u8[o + 2] / 255);
      out.low = Math.min(pk, e.u8[o + 1] / 255);
      return;
    }
    const top = Math.max(0, e.i8[o + 1]) / 127;
    const bot = Math.max(0, -e.i8[o]) / 127;
    out.top = top;
    out.bot = bot;
    out.mid = Math.min(Math.max(top, bot), e.kind === "rp53" ? e.u8[o + 2] / 127 : (top + bot) * 0.3);
    out.low = 0;
  }

  /** Redraw on the next frame even when the transport loop is idle (zoom / scrub while paused). */
  private requestDraw() {
    if (this.rafId || this.drawPending) return;
    this.drawPending = requestAnimationFrame(() => {
      this.drawPending = 0;
      this.drawWaveforms(store.radio);
      if (Math.abs(this.zoomTarget - this.halfWindowMs) > 1) this.requestDraw();
    });
  }

  private ensureRaf() {
    if (this.rafId) return;
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const tick = () => {
      this.rafId = 0;
      const rs = store.radio;
      if (!rs?.active || !rs.playing || this.el.closest("[hidden]")) {
        if (this.scrub || Math.abs(this.zoomTarget - this.halfWindowMs) > 1) this.requestDraw();
        return;
      }
      this.drawWaveforms(rs);
      this.rafId = requestAnimationFrame(tick);
    };
    this.rafId = requestAnimationFrame(tick);
  }

  // ------------------------------------------------------------------ render

  private render() {
    const rs = store.radio;
    const active = rs?.active ?? false;
    this.railSig = "";
    this.deckActionSig = { A: "", B: "" };
    if (this.scrub) {
      clearTimeout(this.scrub.timer);
      this.scrub = null; // the canvas (and its pointer capture) is about to be replaced
    }
    this.el.innerHTML = `
      <header class="radio-top">
        <div class="radio-top-row">
          <button type="button" class="radio-power ${active ? "on" : ""}" id="rd-power">${active ? "Stop Auto DJ" : "Start Auto DJ"}</button>
          <div class="pills" role="group" aria-label="Mix presets">
            ${PRESETS.map((p) => `<button type="button" class="pill rd-preset" data-station="${p.id}" aria-checked="${this.params.station === p.id}">${esc(p.label)}</button>`).join("")}
          </div>
          ${this.params.station === "seed" ? `<input type="search" id="rd-seed-input" class="rd-seed" placeholder="Seed prompt or track…" value="${esc(this.params.seed_query ?? "")}" />` : ""}
          <label class="rd-crate-wrap">
            <span class="visually-hidden">Crate</span>
            <select id="rd-crate" class="rd-crate" aria-label="Crate">${this.crateOptionsHtml()}</select>
          </label>
          <button type="button" class="pill rd-toggle" id="rd-tuning-toggle" aria-expanded="${this.tuningOpen}" aria-controls="rd-tuning-drawer" title="Show or hide Auto DJ tuning dials, auto-chop, and bumpers">Tuning ${this.tuningOpen ? "▴" : "▾"}</button>
          <div class="radio-bus-meta" id="rd-bus-meta">−14.0 LUFS · 0.0 dB GR · ${esc(rs?.planner ?? "clap_beam")}</div>
        </div>
        <div class="radio-tuning-drawer" id="rd-tuning-drawer" ${this.tuningOpen ? "" : "hidden"}>
          <div class="radio-dials">
            ${this.dialHtml("screw", "Screw bias", -33, 8, 1, this.params.screw_bias_pct, `${this.params.screw_bias_pct > 0 ? "+" : ""}${Math.round(this.params.screw_bias_pct)}%`)}
            ${this.dialHtml("drift", "Arc drift", 0, 100, 5, Math.round(this.params.arc_drift * 100), `${Math.round(this.params.arc_drift * 100)}%`)}
            ${this.dialHtml("gravity", "5.0★ gravity", 0, 100, 5, Math.round(this.params.anchor_gravity * 100), `${Math.round(this.params.anchor_gravity * 100)}%`)}
            ${this.dialHtml("unheard", "Unheard %", 0, 100, 5, Math.round(this.params.unheard_ratio * 100), `${Math.round(this.params.unheard_ratio * 100)}%`)}
          </div>
          <div class="radio-tuning-switches">
            <button type="button" class="pill rd-toggle" id="rd-autochop" role="switch" aria-checked="${this.params.auto_chop}" title="DJ Screw 1-beat twin-platter chops on the on-air deck">Auto-chop</button>
            <button type="button" class="pill rd-bumper" id="rd-bumper" title="Cycle shortwave bumper mode">Bumpers: ${esc(this.params.bumper_mode)}</button>
          </div>
        </div>
      </header>

      <div class="radio-body">
        <div class="radio-main">
          <div class="radio-waves">
            <canvas id="rd-wave-canvas" width="960" height="148" aria-label="Phase-locked Deck A and Deck B waveforms. Drag the top half to scrub Deck A, the bottom half to cue Deck B; scroll to zoom."></canvas>
            <div class="rd-wave-hud" aria-hidden="true">
              <span id="rd-wave-a"><i class="rd-hud-txt">Deck A</i><b class="rd-hud-chop" hidden>· CHOP</b></span>
              <span id="rd-wave-b"><i class="rd-hud-txt">Deck B</i><b class="rd-hud-chop" hidden>· CHOP</b></span>
            </div>
          </div>

          <div class="radio-decks">
            ${this.deckHtml("A", rs)}
            ${this.deckHtml("B", rs)}
          </div>

          <div class="radio-mixer">
            <div class="pills" role="group" aria-label="Sub-120 Hz bass owner">
              <button type="button" class="pill rd-bass" data-bass="A" aria-checked="${(rs?.bass_owner ?? "A") === "A"}">Low &lt;120 Hz: A</button>
              <button type="button" class="pill rd-bass" data-bass="B" aria-checked="${(rs?.bass_owner ?? "A") === "B"}">Low &lt;120 Hz: B</button>
            </div>
            <div class="rd-xfade-group">
              <label class="rd-xfade">
                <span>A</span>
                <input type="range" id="rd-xfade" class="rd-slider" min="0" max="100" step="1" value="${Math.round((rs?.crossfader ?? 0) * 100)}" aria-label="Crossfader" />
                <span>B</span>
              </label>
              <button type="button" class="pill rd-toggle" id="rd-auto" role="switch" aria-checked="${rs?.auto_mix ?? true}" title="Auto-mix at cue-out (moving the crossfader takes manual control)">Auto</button>
            </div>
            <button type="button" class="pill rd-drop" id="rd-drop">Drop next</button>
          </div>
        </div>

        <aside class="radio-arc" aria-label="Auto DJ queue">
          <div class="radio-arc-head">
            <div class="rd-rail-tabs" role="tablist" aria-label="Auto DJ queue">
              <button type="button" role="tab" class="rd-rail-tab" id="rd-tab-upcoming" data-rail="upcoming" aria-selected="${this.railTab === "upcoming"}" aria-controls="rd-arc-list">Upcoming</button>
              <button type="button" role="tab" class="rd-rail-tab" id="rd-tab-played" data-rail="played" aria-selected="${this.railTab === "played"}" aria-controls="rd-arc-list">Played</button>
            </div>
            <span class="muted" id="rd-arc-count">${this.railTab === "played" ? rs?.played.length ?? 0 : rs?.queue.length ?? 0}</span>
          </div>
          <div class="radio-arc-list" id="rd-arc-list" role="tabpanel" aria-labelledby="rd-tab-${this.railTab}"></div>
        </aside>
      </div>
    `;

    this.bindEvents();
    this.syncSliders();
    if (rs) this.updateDynamic(rs);
    else {
      this.selectRail(this.railTab, false);
      this.drawWaveforms(null);
    }
  }

  private crateOptionsHtml(): string {
    const cur = this.crateKey();
    const opt = (value: string, label: string) =>
      `<option value="${esc(value)}"${value === cur ? " selected" : ""}>${esc(label)}</option>`;
    const c = this.crates;
    const known = new Set<string>(["none"]);
    const groups: string[] = [];
    if (c) {
      const grp = (label: string, type: string, items: { id: string; label: string; count: number; unheard_count?: number }[]) => {
        if (!items.length) return;
        groups.push(
          `<optgroup label="${esc(label)}">${items
            .map((it) => {
              const v = `${type}:${it.id}`;
              known.add(v);
              const extra = it.unheard_count != null ? ` · ${it.unheard_count} unheard` : "";
              return opt(v, `${it.label} (${it.count}${extra})`);
            })
            .join("")}</optgroup>`,
        );
      };
      grp("Scenes", "scene", c.scenes);
      grp("Labels", "label", c.labels);
      grp("Binge cohorts", "cohort", c.cohorts);
    }
    // A crate tuned from elsewhere (e.g. a Galaxy landmark) that the list does not carry.
    const custom = !known.has(cur) && this.params.crate_value ? opt(cur, `${this.params.crate_type}: ${this.params.crate_value}`) : "";
    return opt("none", "All crates") + custom + groups.join("");
  }

  private crateKey(): string {
    const t = this.params.crate_type;
    return t && t !== "none" && this.params.crate_value ? `${t}:${this.params.crate_value}` : "none";
  }

  private fillCrateSelect() {
    const sel = this.el.querySelector<HTMLSelectElement>("#rd-crate");
    if (!sel || document.activeElement === sel) return;
    sel.innerHTML = this.crateOptionsHtml();
    sel.value = this.crateKey();
  }

  private dialHtml(id: string, label: string, min: number, max: number, step: number, val: number, out: string) {
    return `
      <label class="rd-dial">
        <span class="rd-dial-top"><span>${esc(label)}</span><output id="rd-out-${id}">${esc(out)}</output></span>
        <input type="range" class="rd-slider rd-dial-inp" data-dial="${id}" min="${min}" max="${max}" step="${step}" value="${val}" aria-label="${esc(label)}" aria-valuetext="${esc(out)}" />
      </label>
    `;
  }

  private deckHtml(which: DeckId, rs: RadioStatePayload | null) {
    const d = rs ? (which === "A" ? rs.deck_a : rs.deck_b) : undefined;
    const pitch = d?.pitch_pct ?? this.params.screw_bias_pct;
    return `
      <section class="radio-deck" data-deck="${which}" aria-label="Deck ${which}">
        <div class="rd-deck-top">
          <canvas class="rd-cover" id="rd-cover-${which}" width="44" height="44" aria-hidden="true"></canvas>
          <div class="rd-deck-meta">
            <div class="rd-deck-title"><span class="rd-onair" id="rd-onair-${which}" hidden>On air</span><span id="rd-title-${which}">${esc(d?.title || `Deck ${which} idle`)}</span></div>
            <div class="rd-deck-sub" id="rd-sub-${which}">${esc(d?.artist ? `${d.artist} · ${d.album}` : "Press Start Auto DJ")}</div>
          </div>
          <div class="rd-deck-readout">
            <div class="rd-bpm" id="rd-bpm-${which}">${d?.effective_bpm ? d.effective_bpm.toFixed(1) : "—"} BPM</div>
            <div class="rd-key" id="rd-key-${which}">${esc(d?.shifted_key || "—")}</div>
          </div>
        </div>
        <div class="rd-deck-pitch">
          <label class="rd-pitch-lbl">
            <span>Ultra-pitch</span>
            <input type="range" class="rd-slider rd-pitch-inp" data-pitch="${which}" min="-33" max="16" step="0.1" value="${pitch}" aria-label="Deck ${which} ultra-pitch" />
            <output id="rd-pitch-out-${which}">${pitch > 0 ? "+" : ""}${pitch.toFixed(1)}%</output>
          </label>
        </div>
        <div class="rd-deck-actions" id="rd-actions-${which}">${this.deckActionsHtml(which, rs)}</div>
      </section>
    `;
  }

  /** Action row depends on whether the deck is on air (Hold / 0.5★ Cut) or cued (Reroll). */
  private deckActionsHtml(which: DeckId, rs: RadioStatePayload | null): string {
    const d = rs ? (which === "A" ? rs.deck_a : rs.deck_b) : undefined;
    const onAir = (rs?.active_deck ?? "A") === which;
    const has = Boolean(rs?.active && d?.track_id);
    const dis = has ? "" : " disabled";
    const chopOn = onAir && Boolean(rs?.chop_active);
    return `
      <button type="button" class="pill" data-act="reset" data-deck="${which}"${dis}>0%</button>
      <button type="button" class="pill" data-act="ht" data-deck="${which}" aria-pressed="${Boolean(d?.half_time)}"${dis}>÷2 Half-time</button>
      <button type="button" class="pill rd-chop" data-act="chop" data-deck="${which}" aria-pressed="${chopOn}" aria-keyshortcuts="C"
        title="${onAir ? "Stutter-chop the on-air deck (C)" : "Chop acts on the on-air deck"}"${onAir && has ? "" : " disabled"}>Chop</button>
      <button type="button" class="pill" data-act="jar" data-deck="${which}" aria-keyshortcuts="${onAir ? "J" : ""}"
        title="Stage 8 bars at the playhead to the Ableton Sample Jar${onAir ? " (J)" : ""}"${dis}>Jar 8 bars</button>
      <span class="rd-actions-spacer"></span>
      ${onAir
        ? `<button type="button" class="pill" data-act="hold" data-deck="${which}" aria-pressed="${Boolean(d?.hold)}" title="Loop the last 4 bars before cue-out"${dis}>Hold</button>
           <button type="button" class="pill rd-cut" data-act="cut" data-deck="${which}" title="Mark 0.5★ and cut immediately"${dis}>0.5★ Cut</button>`
        : `<button type="button" class="pill rd-reroll" data-act="reroll" data-deck="${which}" title="Swap the cued track for the next arc pick"${dis}>Reroll</button>`}
    `;
  }

  private updateDynamic(rs: RadioStatePayload) {
    const pwr = this.el.querySelector<HTMLButtonElement>("#rd-power");
    if (pwr) {
      pwr.textContent = rs.active ? "Stop Auto DJ" : "Start Auto DJ";
      pwr.classList.toggle("on", rs.active);
    }
    const meta = this.el.querySelector("#rd-bus-meta");
    if (meta) {
      meta.textContent = `${rs.lufs_out.toFixed(1)} LUFS · ${rs.limiter_gr_db.toFixed(1)} dB GR · ${rs.planner}`;
    }
    (["A", "B"] as const).forEach((which) => {
      const d = which === "A" ? rs.deck_a : rs.deck_b;
      const onAir = rs.active && rs.active_deck === which;
      const tEl = this.el.querySelector(`#rd-title-${which}`);
      const sEl = this.el.querySelector(`#rd-sub-${which}`);
      const bEl = this.el.querySelector(`#rd-bpm-${which}`);
      const kEl = this.el.querySelector(`#rd-key-${which}`);
      const pOut = this.el.querySelector(`#rd-pitch-out-${which}`);
      const pInp = this.el.querySelector<HTMLInputElement>(`input[data-pitch="${which}"]`);
      const air = this.el.querySelector<HTMLElement>(`#rd-onair-${which}`);
      this.el.querySelector(`.radio-deck[data-deck="${which}"]`)?.classList.toggle("on-air", onAir);
      if (air) air.hidden = !onAir;
      if (tEl) tEl.textContent = d.title || `Deck ${which} idle`;
      if (sEl) sEl.textContent = d.artist ? `${d.artist} · ${d.album}` : "Waiting for arc";
      if (bEl) bEl.textContent = d.effective_bpm ? `${d.effective_bpm.toFixed(1)} BPM` : "— BPM";
      if (kEl) kEl.textContent = d.shifted_key ? `${d.shifted_key} (${d.semitones >= 0 ? "+" : ""}${d.semitones} st)` : "—";
      if (pOut) pOut.textContent = `${d.pitch_pct > 0 ? "+" : ""}${d.pitch_pct.toFixed(1)}%`;
      if (pInp && document.activeElement !== pInp) {
        pInp.value = String(d.pitch_pct);
        this.syncSliderCss(pInp);
      }
      const sig = `${rs.active}|${rs.active_deck}|${d.track_id}|${d.hold}|${d.half_time}|${onAir && rs.chop_active}`;
      if (sig !== this.deckActionSig[which]) {
        const row = this.el.querySelector(`#rd-actions-${which}`);
        // Keep keyboard focus on the same action across a re-render.
        const focusedAct = row?.contains(document.activeElement) ? (document.activeElement as HTMLElement).dataset.act : null;
        if (row) row.innerHTML = this.deckActionsHtml(which, rs);
        if (focusedAct) row?.querySelector<HTMLElement>(`[data-act="${focusedAct}"]`)?.focus();
        this.deckActionSig[which] = sig;
      }
      const cv = this.el.querySelector<HTMLCanvasElement>(`#rd-cover-${which}`);
      const tr = d.track_id ? store.byId.get(d.track_id) : null;
      if (cv && tr && cv.dataset.tid !== tr.id) {
        cv.dataset.tid = tr.id;
        void drawCover(cv, tr);
      }
    });

    const xf = this.el.querySelector<HTMLInputElement>("#rd-xfade");
    if (xf && document.activeElement !== xf) {
      xf.value = String(Math.round(rs.crossfader * 100));
      this.syncSliderCss(xf);
    }
    this.el.querySelector("#rd-auto")?.setAttribute("aria-checked", String(rs.auto_mix ?? true));
    const chopFlash = rs?.chop_active ? 1 : Math.max(0, Math.min(1, (this.chopVisualUntil - performance.now()) / 700));
    const ac = this.el.querySelector("#rd-autochop");
    ac?.setAttribute("aria-checked", String(this.params.auto_chop));
    ac?.classList.toggle("chopping", rs.active && chopFlash > 0.05);
    const activeChopBtn = this.el.querySelector<HTMLButtonElement>(`button[data-act="chop"][data-deck="${rs.active_deck}"]`);
    activeChopBtn?.classList.toggle("chopping", rs.active && chopFlash > 0.05);
    this.el.querySelectorAll<HTMLButtonElement>(".rd-bass").forEach((b) => b.setAttribute("aria-checked", String(b.dataset.bass === rs.bass_owner)));
    const sel = this.el.querySelector<HTMLSelectElement>("#rd-crate");
    if (sel && document.activeElement !== sel && sel.value !== this.crateKey()) this.fillCrateSelect();

    this.renderRail(rs);
    this.drawWaveforms(rs);
  }

  private renderRail(rs: RadioStatePayload) {
    const played = rs.played ?? [];
    const sig =
      this.railTab === "played"
        ? `p|${played.map((p) => `${p.track_id}:${p.pitch_pct}`).join(",")}`
        : `u|${rs.queue.map((q) => `${q.track_id}:${q.effective_bpm}:${q.shifted_key}`).join(",")}`;
    if (sig === this.railSig) return;
    this.railSig = sig;
    const list = this.el.querySelector("#rd-arc-list");
    const cnt = this.el.querySelector("#rd-arc-count");
    if (cnt) cnt.textContent = String(this.railTab === "played" ? played.length : rs.queue.length);
    if (!list) return;
    if (this.railTab === "played") {
      list.innerHTML = played.length
        ? played
            .map(
              (it, i) => `
          <button type="button" class="rd-arc-row rd-played-row ${i % 2 === 1 ? "odd" : ""}" data-seed="${esc(it.track_id)}" title="Re-seed Auto DJ from this track">
            <span class="rd-arc-num">${i + 1}</span>
            <span class="rd-arc-meta">
              <span class="rd-arc-title">${it.is_5star ? `<span class="rd-star">★ </span>` : ""}${esc(it.title)}</span>
              <span class="rd-arc-sub">${esc(it.artist)} · ${it.pitch_pct > 0 ? "+" : ""}${it.pitch_pct.toFixed(1)}% · ${it.effective_bpm.toFixed(1)} BPM · ${esc(it.shifted_key)}</span>
            </span>
            <span class="rd-arc-go" aria-hidden="true">↺</span>
          </button>`,
            )
            .join("")
        : `<div class="rd-arc-empty">Nothing has aired yet</div>`;
      return;
    }
    list.innerHTML = rs.queue.length
      ? rs.queue
          .map(
            (it, i) => `
          <div class="rd-arc-row ${i % 2 === 1 ? "odd" : ""}" data-idx="${i}">
            <span class="rd-arc-num">${i + 1}</span>
            <div class="rd-arc-meta">
              <div class="rd-arc-title">${it.is_5star ? `<span class="rd-star">★ </span>` : ""}${esc(it.title)}</div>
              <div class="rd-arc-sub">${it.transition_style === "bumper" ? `<span class="rd-tag" title="Shortwave bumper transition">SSB</span> ` : ""}${esc(it.artist)} · ${it.effective_bpm.toFixed(1)} BPM · ${esc(it.shifted_key)}</div>
            </div>
            <button type="button" class="rd-eject" data-eject="${i}" aria-label="Remove ${esc(it.title)} from arc">✕</button>
          </div>`,
          )
          .join("")
      : `<div class="rd-arc-empty">${rs.active ? "Planning arc…" : "Start Auto DJ to plan an arc"}</div>`;
  }

  // ------------------------------------------------------------------ waveforms

  private drawWaveforms(rs: RadioStatePayload | null) {
    const cv = this.el.querySelector<HTMLCanvasElement>("#rd-wave-canvas");
    if (!cv) return;
    const dpr = window.devicePixelRatio || 1;
    const rect = cv.getBoundingClientRect();
    const cw = Math.max(320, Math.round(rect.width * dpr));
    const ch = Math.max(120, Math.round(rect.height * dpr));
    if (cv.width !== cw || cv.height !== ch) {
      cv.width = cw;
      cv.height = ch;
    }
    const ctx = cv.getContext("2d");
    if (!ctx) return;
    const w = cv.width;
    const h = cv.height;
    ctx.clearRect(0, 0, w, h);

    // Ease the wheel zoom (~120 ms time constant at 60 fps).
    if (Math.abs(this.zoomTarget - this.halfWindowMs) > 1) this.halfWindowMs += (this.zoomTarget - this.halfWindowMs) * 0.22;
    else this.halfWindowMs = this.zoomTarget;
    const halfWin = this.halfWindowMs;

    const live = Boolean(rs?.active && rs.playing);
    const elapsed = live ? Math.min(2000, performance.now() - this.lastStateAt) : 0;
    const ratio = (d: RadioDeckSnapshot) => (1 + d.pitch_pct / 100) * (d.half_time ? 0.5 : 1);
    const runA = rs ? rs.active_deck === "A" || rs.crossfader < 0.999 : false;
    const runB = rs ? rs.active_deck === "B" || rs.crossfader > 0.001 : false;
    const livePosA = this.localPos("A", (rs?.deck_a.position_ms ?? 0) + (rs && runA ? elapsed * ratio(rs.deck_a) : 0));
    const livePosB = this.localPos("B", (rs?.deck_b.position_ms ?? 0) + (rs && runB ? elapsed * ratio(rs.deck_b) : 0));

    const px = Math.max(1, Math.floor(dpr)); // one CSS pixel, snapped to device pixels
    const stepPx = Math.max(1, Math.round(dpr));
    const barW = stepPx; // contiguous columns — no gaps
    const pxPerMs = w / (halfWin * 2);
    const centerX = Math.floor(w / 2);
    const col: Col = { top: 0, bot: 0, mid: 0, low: 0 };
    const tmpA: Col = { top: 0, bot: 0, mid: 0, low: 0 };
    const tmpB: Col = { top: 0, bot: 0, mid: 0, low: 0 };

    const drawLane = (y0: number, hh: number, deck: RadioDeckSnapshot | undefined, posMs: number, hasBass: boolean, onAir: boolean) => {
      const mid = Math.round(y0 + hh / 2);
      const maxAmp = hh * 0.46;
      const tStart = posMs - halfWin;
      const tEnd = posMs + halfWin;
      const cached = deck?.track_id ? this.peakCache.get(deck.track_id) : undefined;

      // Batched geometry: [played, upcoming] × [silhouette, mid body, sub-bass core, transient edge].
      const sil = [new Path2D(), new Path2D()];
      const body = [new Path2D(), new Path2D()];
      const core = [new Path2D(), new Path2D()];
      const edge = [new Path2D(), new Path2D()];

      if (cached && deck?.track_id && cached.nBins > 0) {
        const { kind, nBins, offsetMs, binMs } = cached;
        // cat512 spans the whole track; rp5x bins are a fixed grid from offsetMs.
        const binOf = (t: number) =>
          kind === "cat512" ? (deck.duration_ms ? (t / deck.duration_ms) * nBins : -1) : (t - offsetMs) / binMs;
        const binsPerCol = Math.abs(binOf(posMs + stepPx / pxPerMs) - binOf(posMs));
        const smooth = binsPerCol < 1;
        for (let x = 0; x < w; x += stepPx) {
          const t0 = posMs + (x - centerX) / pxPerMs;
          const t1 = posMs + (x + stepPx - centerX) / pxPerMs;
          if (t1 < 0) continue;
          if (smooth) {
            // < 1 bin per column: linearly interpolate between adjacent bin centres so
            // zoomed-in lanes stay continuous instead of stair-stepping into flat blocks.
            const bf = binOf((t0 + t1) / 2) - 0.5;
            if (bf < -0.5 || bf > nBins - 0.5) continue;
            const i0 = Math.max(0, Math.min(nBins - 1, Math.floor(bf)));
            const i1 = Math.min(nBins - 1, i0 + 1);
            const f = Math.max(0, Math.min(1, bf - i0));
            RadioView.readBin(cached, i0, tmpA);
            RadioView.readBin(cached, i1, tmpB);
            col.top = tmpA.top + (tmpB.top - tmpA.top) * f;
            col.bot = tmpA.bot + (tmpB.bot - tmpA.bot) * f;
            col.mid = tmpA.mid + (tmpB.mid - tmpA.mid) * f;
            col.low = tmpA.low + (tmpB.low - tmpA.low) * f;
          } else {
            const b0 = Math.max(0, Math.floor(binOf(t0)));
            const b1 = Math.min(nBins - 1, Math.max(b0, Math.ceil(binOf(t1)) - 1));
            if (b1 < 0 || b0 > nBins - 1) continue;
            col.top = col.bot = col.mid = col.low = 0;
            for (let b = b0; b <= b1; b++) {
              RadioView.readBin(cached, b, tmpA);
              if (tmpA.top > col.top) col.top = tmpA.top;
              if (tmpA.bot > col.bot) col.bot = tmpA.bot;
              if (tmpA.mid > col.mid) col.mid = tmpA.mid;
              if (tmpA.low > col.low) col.low = tmpA.low;
            }
          }
          if (col.top <= 0 && col.bot <= 0) continue;
          const k = x < centerX ? 0 : 1;
          const top = Math.round(mid - col.top * maxAmp);
          const bot = Math.round(mid + col.bot * maxAmp);
          sil[k].rect(x, top, barW, Math.max(px, bot - top));
          edge[k].rect(x, top, barW, px);
          edge[k].rect(x, Math.max(top, bot - px), barW, px);
          const mh = Math.round(col.mid * maxAmp);
          if (mh > 0) {
            const mt = Math.max(top, mid - mh);
            body[k].rect(x, mt, barW, Math.max(px, Math.min(bot, mid + mh) - mt));
          }
          const lh = Math.round(col.low * maxAmp);
          if (lh > 0) {
            const lt = Math.max(top, mid - lh);
            core[k].rect(x, lt, barW, Math.max(px, Math.min(bot, mid + lh) - lt));
          }
        }
      }

      // Palette A — 3-band spectral studio: cool silhouette, slate mids, warm amber sub-bass.
      // The lane owning the sub-120 Hz band reads brightest; played history is dimmed.
      for (const k of [0, 1]) {
        const a = k === 0 ? 0.46 : hasBass ? 0.96 : onAir ? 0.78 : 0.58;
        ctx.fillStyle = `rgba(216, 224, 235, ${a * 0.55})`;
        ctx.fill(sil[k]);
        ctx.fillStyle = `rgba(125, 136, 150, ${a * 0.8})`;
        ctx.fill(body[k]);
        ctx.fillStyle = `rgba(224, 174, 88, ${a * 0.92})`;
        ctx.fill(core[k]);
        ctx.fillStyle = `rgba(240, 244, 248, ${a * 0.85})`;
        ctx.fill(edge[k]);
      }

      // 1px zero axis.
      ctx.fillStyle = "rgba(255,255,255,0.10)";
      ctx.fillRect(0, mid, w, px);

      // Subtle beat ticks along the lane edges; downbeats a touch longer.
      // Positions are source-time ms, so the grid uses the deck's un-varispeeded BPM.
      const bpm = deck?.base_bpm || 0;
      if (deck?.track_id && bpm > 0) {
        const beatMs = 60000 / Math.max(40, bpm);
        const anchor = deck.cue_in_ms;
        let n = Math.ceil((tStart - anchor) / beatMs);
        for (let bt = anchor + n * beatMs; bt <= tEnd; bt += beatMs, n++) {
          const bx = Math.round(centerX + (bt - posMs) * pxPerMs);
          if (bx < 0 || bx >= w) continue;
          const down = ((n % 4) + 4) % 4 === 0;
          const len = Math.round((down ? 7 : 4) * dpr);
          ctx.fillStyle = down ? "rgba(255,255,255,0.28)" : "rgba(255,255,255,0.14)";
          ctx.fillRect(bx, y0, px, len);
          ctx.fillRect(bx, y0 + hh - len, px, len);
        }
      }

      // Approaching auto-chop turnaround tick (dashed gold + diamond cap).
      if (rs?.params.auto_chop && onAir && deck?.next_chop_ms && deck.next_chop_ms > posMs && deck.next_chop_ms <= tEnd) {
        const nx = Math.round(centerX + (deck.next_chop_ms - posMs) * pxPerMs);
        ctx.save();
        ctx.strokeStyle = "rgba(232, 198, 106, 0.58)";
        ctx.lineWidth = px;
        ctx.setLineDash([Math.round(4 * dpr), Math.round(3 * dpr)]);
        ctx.beginPath();
        ctx.moveTo(nx + 0.5, y0);
        ctx.lineTo(nx + 0.5, y0 + hh);
        ctx.stroke();
        ctx.restore();
        ctx.fillStyle = "#e8c66a";
        ctx.fillRect(nx - Math.round(2 * dpr), y0, Math.round(5 * dpr), Math.round(4 * dpr));
      }

      // Twin-platter ghost-slip window highlight while a chop is firing.
      const chopFlash = rs?.chop_active ? 1 : Math.max(0, Math.min(1, (this.chopVisualUntil - performance.now()) / 700));
      if (onAir && chopFlash > 0.02) {
        const slipW = Math.max(Math.round(8 * dpr), Math.min(centerX, Math.round(this.chopDelayMs * pxPerMs)));
        ctx.fillStyle = `rgba(232, 198, 106, ${(0.18 * chopFlash).toFixed(3)})`;
        ctx.fillRect(centerX - slipW, y0, slipW, hh);
        ctx.fillStyle = `rgba(232, 198, 106, ${(0.88 * chopFlash).toFixed(3)})`;
        ctx.fillRect(centerX - slipW, y0, px, hh);
      }

      // Gold cue-out marker with a small flag.
      if (deck?.track_id && deck.cue_out_ms >= tStart && deck.cue_out_ms <= tEnd) {
        const cx = Math.round(centerX + (deck.cue_out_ms - posMs) * pxPerMs);
        ctx.fillStyle = "#e8c66a";
        ctx.fillRect(cx, y0, px, hh);
        ctx.fillRect(cx, y0, Math.round(6 * dpr), Math.round(4 * dpr));
      }
    };

    const laneH = Math.floor(h / 2);
    const bass = rs?.bass_owner ?? "A";
    drawLane(0, laneH - px, rs?.deck_a, livePosA, bass === "A", rs?.active_deck === "A");
    ctx.fillStyle = "#323232";
    ctx.fillRect(0, laneH - px, w, px);
    drawLane(laneH, h - laneH, rs?.deck_b, livePosB, bass === "B", rs?.active_deck === "B");

    // Centre playhead hairline (--red-a).
    ctx.fillStyle = "#ff0033";
    ctx.fillRect(centerX, 0, px, h);

    const fmt = (ms: number) => {
      const s = Math.max(0, Math.floor(ms / 1000));
      return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
    };
    const label = (which: DeckId, d: RadioDeckSnapshot | undefined, pos: number) => {
      if (!d?.track_id) return `Deck ${which}`;
      return rs?.active_deck === which
        ? `Deck ${which} · on air ${fmt(pos)} / mix ${fmt(d.cue_out_ms)}`
        : `Deck ${which} · cued ${fmt(pos)}`;
    };
    const hud = (which: DeckId, d: RadioDeckSnapshot | undefined, pos: number) => {
      const el = this.el.querySelector(`#rd-wave-${which.toLowerCase()}`);
      if (!el) return;
      const txt = el.querySelector(".rd-hud-txt");
      const chop = el.querySelector<HTMLElement>(".rd-hud-chop");
      const t = label(which, d, pos);
      if (txt && txt.textContent !== t) txt.textContent = t;
      const onAir = Boolean(rs?.active && rs.active_deck === which && d?.track_id);
      const chopFlash = rs?.chop_active ? 1 : Math.max(0, Math.min(1, (this.chopVisualUntil - performance.now()) / 700));
      if (chop) {
        chop.textContent = `· ${this.chopLabel}`;
        chop.hidden = !(onAir && chopFlash > 0.05);
      }
    };
    hud("A", rs?.deck_a, livePosA);
    hud("B", rs?.deck_b, livePosB);
  }

  /** Engine position, overridden by an in-flight scrub or a just-released optimistic seek. */
  private localPos(which: DeckId, enginePos: number): number {
    if (this.scrub?.deck === which) return this.scrub.posMs;
    const hold = this.scrubHold[which];
    if (hold) {
      // Release once the engine has caught up (or after a grace period on a slow round-trip).
      if (performance.now() < hold.until && Math.abs(enginePos - hold.posMs) > 120) return hold.posMs;
      delete this.scrubHold[which];
    }
    return enginePos;
  }

  // ------------------------------------------------------------------ platter scrub / zoom

  private sendSeek(st: ScrubState) {
    const ms = Math.round(st.posMs);
    st.lastSentAt = performance.now();
    if (ms === st.sentMs) return;
    st.sentMs = ms;
    void api.radioDeckControl({ action: "seek_deck", deck: st.deck, position_ms: ms }).catch((e) => toast(String(e), "error"));
  }

  private bindPlatter(cv: HTMLCanvasElement) {
    const pickDeck = (clientY: number): { deck: DeckId; rs: RadioStatePayload } | null => {
      const rs = store.radio;
      if (!rs?.active) return null;
      const r = cv.getBoundingClientRect();
      const deck: DeckId = clientY - r.top < r.height / 2 ? "A" : "B";
      const d = deck === "A" ? rs.deck_a : rs.deck_b;
      return d.track_id ? { deck, rs } : null;
    };

    bindPointerScrub(cv, {
      canStart: (e) => pickDeck(e.clientY) !== null,
      onStart: (clientX, clientY, e) => {
        const hit = pickDeck(clientY);
        if (!hit) return;
        const { deck, rs } = hit;
        const d = deck === "A" ? rs.deck_a : rs.deck_b;
        cv.classList.add("scrubbing");
        const elapsed = rs.playing ? Math.min(2000, performance.now() - this.lastStateAt) : 0;
        const running = deck === rs.active_deck || (deck === "B" ? rs.crossfader > 0.001 : rs.crossfader < 0.999);
        const ratio = (1 + d.pitch_pct / 100) * (d.half_time ? 0.5 : 1);
        const startPos = this.localPos(deck, d.position_ms + (running ? elapsed * ratio : 0));
        this.scrub = {
          deck,
          pointerId: e.pointerId,
          startX: clientX,
          startPos,
          posMs: startPos,
          durMs: d.duration_ms,
          lastSentAt: 0,
          sentMs: Math.round(startPos),
          timer: 0,
        };
        this.requestDraw();
      },
      onMove: (clientX) => {
        const st = this.scrub;
        if (!st) return;
        const r = cv.getBoundingClientRect();
        const msPerCssPx = (this.halfWindowMs * 2) / Math.max(1, r.width);
        // Platter feel: dragging right pulls earlier audio under the playhead.
        st.posMs = Math.max(0, Math.min(st.durMs || Infinity, st.startPos - (clientX - st.startX) * msPerCssPx));
        this.requestDraw();
        const since = performance.now() - st.lastSentAt;
        if (since >= SEEK_THROTTLE_MS) {
          clearTimeout(st.timer);
          st.timer = 0;
          this.sendSeek(st);
        } else if (!st.timer) {
          st.timer = window.setTimeout(() => {
            st.timer = 0;
            if (this.scrub === st) this.sendSeek(st);
          }, SEEK_THROTTLE_MS - since);
        }
      },
      onCommit: () => {
        const st = this.scrub;
        if (!st) return;
        clearTimeout(st.timer);
        this.scrub = null;
        cv.classList.remove("scrubbing");
        st.sentMs = -1; // always send the final position
        this.sendSeek(st);
        this.scrubHold[st.deck] = { posMs: st.posMs, until: performance.now() + 600 };
        this.requestDraw();
      },
      onCancel: () => {
        const st = this.scrub;
        if (!st) return;
        clearTimeout(st.timer);
        this.scrub = null;
        cv.classList.remove("scrubbing");
        // Roll back any optimistic seek sent mid-drag.
        if (st.sentMs !== Math.round(st.startPos)) {
          st.posMs = st.startPos;
          st.sentMs = -1;
          this.sendSeek(st);
        }
        this.requestDraw();
      },
    });
    cv.addEventListener(
      "wheel",
      (e) => {
        e.preventDefault();
        const dy = e.deltaMode === 1 ? e.deltaY * 16 : e.deltaMode === 2 ? e.deltaY * 400 : e.deltaY;
        this.zoomTarget = Math.max(MIN_HALF_WINDOW_MS, Math.min(MAX_HALF_WINDOW_MS, this.zoomTarget * Math.exp(dy * 0.0015)));
        this.requestDraw();
      },
      { passive: false },
    );
    cv.addEventListener("dblclick", () => {
      this.zoomTarget = DEFAULT_HALF_WINDOW_MS;
      this.requestDraw();
    });
  }

  // ------------------------------------------------------------------ events

  private syncSliderCss(inp: HTMLInputElement) {
    inp.style.setProperty("--attr-min", inp.min || "0");
    inp.style.setProperty("--attr-max", inp.max || "100");
    inp.style.setProperty("--control-value", inp.value);
  }

  private syncSliders() {
    this.el.querySelectorAll<HTMLInputElement>("input[type='range']").forEach((inp) => this.syncSliderCss(inp));
  }

  private sendParamsUpdate() {
    if (!store.radio?.active) return;
    this.paramsInFlight += 1;
    const snap = { ...this.params };
    void api
      .radioUpdateParams(snap)
      .catch((e) => toast(String(e), "error"))
      .finally(() => {
        this.paramsInFlight = Math.max(0, this.paramsInFlight - 1);
      });
  }

  private pushParamsDebounced() {
    clearTimeout(this.paramTimer);
    this.paramsDirty = true;
    this.paramTimer = window.setTimeout(() => {
      this.paramsDirty = false;
      this.sendParamsUpdate();
    }, 180);
  }

  private deckSnap(which: DeckId): RadioDeckSnapshot | null {
    const rs = store.radio;
    if (!rs?.active) return null;
    return which === "A" ? rs.deck_a : rs.deck_b;
  }

  private chop() {
    if (!store.radio?.active) return;
    void api.radioDeckControl({ action: "trigger_chop", beats: 1 }).catch((e) => toast(String(e), "error"));
  }

  private jar(which: DeckId) {
    const d = this.deckSnap(which);
    if (!d?.track_id) return;
    void api
      .stageRoulette(d.track_id, `radio_${this.params.station}`, Math.round(d.position_ms), null)
      .then(() => toast("Saved 8 bars to Sample Jar"))
      .catch((e) => toast(String(e), "error"));
  }

  private onKey(e: KeyboardEvent) {
    if (e.ctrlKey || e.metaKey || e.altKey || e.repeat) return;
    if (this.el.closest("[hidden]") || !store.radio?.active) return;
    if (isEditableTarget(e.target)) return;
    const k = e.key.toLowerCase();
    if (k === "c") {
      e.preventDefault();
      this.chop();
    } else if (k === "j") {
      e.preventDefault();
      this.jar(store.radio.active_deck);
    }
  }

  /** Bound once on the persistent root: covers deck action rows and the broadcast log. */
  private bindDelegated() {
    this.el.addEventListener("click", (e) => {
      const t = e.target as HTMLElement;
      const act = t.closest<HTMLButtonElement>("button[data-act]");
      if (act && !act.disabled) {
        const deck = act.dataset.deck as DeckId;
        const d = this.deckSnap(deck);
        const ctl = (a: Parameters<typeof api.radioDeckControl>[0]) =>
          void api.radioDeckControl(a).catch((err) => toast(String(err), "error"));
        switch (act.dataset.act) {
          case "reset":
            ctl({ action: "set_pitch", deck, pitch_pct: 0 });
            break;
          case "ht":
            ctl({ action: "toggle_half_time", deck });
            break;
          case "hold":
            ctl({ action: "toggle_hold", deck });
            break;
          case "cut":
            ctl({ action: "dislike_cut", track_id: d?.track_id ?? null });
            break;
          case "reroll":
            ctl({ action: "reroll_cued" });
            break;
          case "chop":
            this.chop();
            break;
          case "jar":
            this.jar(deck);
            break;
        }
        return;
      }
      const eject = t.closest<HTMLButtonElement>(".rd-eject");
      if (eject) {
        void api.radioDeckControl({ action: "eject_queue", index: Number(eject.dataset.eject) }).catch((err) => toast(String(err), "error"));
        return;
      }
      const seed = t.closest<HTMLElement>("[data-seed]");
      if (seed?.dataset.seed) {
        this.startFromTrack(seed.dataset.seed);
        return;
      }
      const tab = t.closest<HTMLButtonElement>(".rd-rail-tab");
      if (tab) this.selectRail(tab.dataset.rail === "played" ? "played" : "upcoming", false);
    });
    this.el.addEventListener("keydown", (e) => {
      const tab = (e.target as HTMLElement).closest<HTMLButtonElement>(".rd-rail-tab");
      if (!tab || (e.key !== "ArrowLeft" && e.key !== "ArrowRight")) return;
      e.preventDefault();
      this.selectRail(this.railTab === "played" ? "upcoming" : "played", true);
    });
  }

  private selectRail(tab: "upcoming" | "played", focus: boolean) {
    this.railTab = tab;
    this.railSig = "";
    this.el.querySelectorAll<HTMLButtonElement>(".rd-rail-tab").forEach((b) => {
      const on = b.dataset.rail === tab;
      b.setAttribute("aria-selected", String(on));
      b.tabIndex = on ? 0 : -1;
      if (on && focus) b.focus();
    });
    this.el.querySelector("#rd-arc-list")?.setAttribute("aria-labelledby", `rd-tab-${tab}`);
    const rs = store.radio;
    if (rs) this.renderRail(rs);
    else {
      const list = this.el.querySelector("#rd-arc-list");
      if (list) list.innerHTML = `<div class="rd-arc-empty">${tab === "played" ? "Nothing has played yet" : "Start Auto DJ to plan an arc"}</div>`;
    }
  }

  private bindEvents() {
    this.el.querySelector("#rd-power")?.addEventListener("click", () => {
      if (store.radio?.active) void api.radioStop().catch((e) => toast(String(e), "error"));
      else void api.radioStart(this.params).catch((e) => toast(String(e), "error"));
    });

    const seedInp = this.el.querySelector<HTMLInputElement>("#rd-seed-input");
    if (seedInp) {
      const applySeed = () => {
        this.params.seed_query = seedInp.value.trim() || null;
        this.params.seed_track_id = null;
        this.pushParamsDebounced();
      };
      seedInp.addEventListener("change", applySeed);
      seedInp.addEventListener("keydown", (e) => {
        if (e.key === "Enter") applySeed();
      });
    }

    this.el.querySelector<HTMLSelectElement>("#rd-crate")?.addEventListener("change", (e) => {
      const v = (e.target as HTMLSelectElement).value;
      const i = v.indexOf(":");
      if (v === "none" || i < 0) {
        this.params.crate_type = "none";
        this.params.crate_value = null;
      } else {
        this.params.crate_type = v.slice(0, i);
        this.params.crate_value = v.slice(i + 1);
        this.params.seed_track_id = null;
      }
      clearTimeout(this.paramTimer);
      this.paramsDirty = false;
      this.sendParamsUpdate();
    });

    this.el.querySelector("#rd-tuning-toggle")?.addEventListener("click", (e) => {
      this.tuningOpen = !this.tuningOpen;
      const btn = e.currentTarget as HTMLButtonElement;
      btn.setAttribute("aria-expanded", String(this.tuningOpen));
      btn.textContent = `Tuning ${this.tuningOpen ? "▴" : "▾"}`;
      const drawer = this.el.querySelector<HTMLElement>("#rd-tuning-drawer");
      if (drawer) drawer.hidden = !this.tuningOpen;
    });

    this.el.querySelector("#rd-autochop")?.addEventListener("click", (e) => {
      this.params.auto_chop = !this.params.auto_chop;
      (e.currentTarget as HTMLElement).setAttribute("aria-checked", String(this.params.auto_chop));
      // Live deck control, not a params update — the planned arc queue is left intact.
      if (store.radio?.active) {
        void api.radioDeckControl({ action: "set_auto_chop", enabled: this.params.auto_chop }).catch((err) => toast(String(err), "error"));
      }
    });

    this.el.querySelector("#rd-auto")?.addEventListener("click", (e) => {
      const next = !(store.radio?.auto_mix ?? true);
      (e.currentTarget as HTMLElement).setAttribute("aria-checked", String(next));
      void api.radioDeckControl({ action: "set_auto_mix", enabled: next }).catch((err) => toast(String(err), "error"));
    });

    this.el.querySelectorAll<HTMLButtonElement>(".rd-preset").forEach((b) => {
      b.addEventListener("click", () => {
        const p = PRESETS.find((x) => x.id === b.dataset.station);
        if (!p) return;
        this.params.station = p.id;
        this.params.screw_bias_pct = p.screw;
        this.params.arc_drift = p.drift;
        this.params.anchor_gravity = p.gravity;
        this.params.unheard_ratio = p.unheard;
        this.params.auto_chop = p.autoChop;
        this.render();
        this.sendParamsUpdate();
      });
    });

    this.el.querySelector("#rd-bumper")?.addEventListener("click", () => {
      const modes = ["cuts", "occasional", "off"];
      this.params.bumper_mode = modes[(modes.indexOf(this.params.bumper_mode) + 1) % modes.length];
      this.render();
      this.pushParamsDebounced();
    });

    this.el.querySelectorAll<HTMLInputElement>(".rd-dial-inp").forEach((inp) => {
      inp.addEventListener("input", () => {
        this.syncSliderCss(inp);
        const v = Number(inp.value);
        const id = inp.dataset.dial!;
        if (id === "screw") this.params.screw_bias_pct = v;
        else if (id === "drift") this.params.arc_drift = v / 100;
        else if (id === "gravity") this.params.anchor_gravity = v / 100;
        else if (id === "unheard") this.params.unheard_ratio = v / 100;
        const out = this.el.querySelector(`#rd-out-${id}`);
        const txt = id === "screw" ? `${v > 0 ? "+" : ""}${v}%` : `${v}%`;
        if (out) out.textContent = txt;
        inp.setAttribute("aria-valuetext", txt);
        this.pushParamsDebounced();
      });
    });

    this.el.querySelectorAll<HTMLInputElement>(".rd-pitch-inp").forEach((inp) => {
      inp.addEventListener("input", () => {
        this.syncSliderCss(inp);
        const deck = inp.dataset.pitch as DeckId;
        void api.radioDeckControl({ action: "set_pitch", deck, pitch_pct: Number(inp.value) }).catch((err) => toast(String(err), "error"));
      });
    });

    this.el.querySelector("#rd-drop")?.addEventListener("click", () => void api.radioDeckControl({ action: "drop_next" }).catch((err) => toast(String(err), "error")));

    this.el.querySelectorAll<HTMLButtonElement>(".rd-bass").forEach((b) => {
      b.addEventListener("click", () => void api.radioDeckControl({ action: "set_bass_owner", deck: b.dataset.bass as DeckId }).catch((err) => toast(String(err), "error")));
    });

    this.el.querySelector<HTMLInputElement>("#rd-xfade")?.addEventListener("input", (e) => {
      const inp = e.target as HTMLInputElement;
      this.syncSliderCss(inp);
      void api.radioDeckControl({ action: "set_crossfader", value: Number(inp.value) / 100 }).catch((err) => toast(String(err), "error"));
    });

    const wave = this.el.querySelector<HTMLCanvasElement>("#rd-wave-canvas");
    if (wave) this.bindPlatter(wave);

    // Initial tab-stop state for the rail tablist.
    this.el.querySelectorAll<HTMLButtonElement>(".rd-rail-tab").forEach((b) => {
      b.tabIndex = b.dataset.rail === this.railTab ? 0 : -1;
    });
  }
}
