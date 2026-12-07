// Stage 5 Sample Jar & Guided Ableton Live 12 Idea Generator tab.
// All audio playback routes strictly through the Rust WASAPI engine (zero WebAudio).

import {
  api,
  type LoopSearchItem,
  type RouletteLaneName,
  type RoulettePackLane,
  type RoulettePackSummary,
  type StagedRouletteItem,
  type StemJobResponse,
} from "../api";
import { icons } from "../icons";
import { createLatestRunner } from "../dom";
import { fmtTime, store, toast } from "../store";

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);

const LANES: readonly {
  key: RouletteLaneName;
  label: string;
  short: string;
  hint: string;
  warpTip: string;
}[] = [
  {
    key: "drums",
    label: "Drums",
    short: "D",
    hint: "Groove & tempo anchor",
    warpTip: "Ableton Beats warp preserves drum transients while locking to session BPM.",
  },
  {
    key: "harmonic",
    label: "Harmonic",
    short: "H",
    hint: "Chords, synths & texture",
    warpTip: "Complex Pro warp keeps chords & melodies smooth while tuning to the vocal anchor.",
  },
  {
    key: "bass",
    label: "Bass",
    short: "B",
    hint: "Sub & low-end foundation",
    warpTip: "Re-Pitch warp keeps basslines punchy without phase artifacts.",
  },
  {
    key: "vocal",
    label: "Vocal",
    short: "V",
    hint: "Natural voice & key/BPM anchor",
    warpTip: "Anchors pack key & BPM at natural speed when Target BPM is auto; override Target BPM to stretch.",
  },
];

type Mode = "staged" | "steered" | "chaos";

export class SampleJarView {
  readonly el = document.createElement("section");

  private crateTab: "jar" | "scout" = "jar";
  private mode: Mode = "staged";
  private bars = 8;
  private targetBpm = "";
  private sceneFilter = "";
  private labelFilter = "";

  private staged: StagedRouletteItem[] = [];
  private packs: RoulettePackSummary[] = [];
  private activePack: RoulettePackSummary | null = null;
  private locked: Partial<Record<RouletteLaneName, string>> = {};
  private assigned: Partial<Record<RouletteLaneName, string>> = {};

  private scoutQuery = "";
  private scoutLane: RouletteLaneName = "drums";
  private scoutBpm = "";
  private scoutKey = "";
  private scoutScene = "";
  private scoutResults: LoopSearchItem[] = [];
  private scoutLoading = false;
  private scoutRunner = createLatestRunner();

  private spinning = false;
  private spinStatus = "";
  private pollTimer: number | null = null;
  private cratesLoaded = false;
  private knownScenes: string[] = [];
  private knownLabels: string[] = [];

  constructor() {
    this.el.className = "jar-view";
    this.el.innerHTML = `
      <aside class="jar-crate" aria-label="Sample Jar and Loop Scout">
        <div class="jar-crate-tabs" role="tablist">
          <button type="button" class="jar-ctab is-active" data-ctab="jar" role="tab" aria-selected="true">Sample Jar <span class="jar-badge" id="jar-count">0</span></button>
          <button type="button" class="jar-ctab" data-ctab="scout" role="tab" aria-selected="false">Loop Scout</button>
        </div>
        <div class="jar-crate-body" id="jar-crate-body"></div>
      </aside>

      <div class="jar-stage">
        <div class="jar-controls">
          <div class="jar-ctrl-group">
            <span class="jar-ctrl-label">Mode</span>
            <div class="jar-seg" role="group" aria-label="Roulette mode">
              <button type="button" class="jar-seg-btn is-active" data-mode="staged" title="Prioritize tracks saved in your Sample Jar">Staged</button>
              <button type="button" class="jar-seg-btn" data-mode="steered" title="Pull tracks matching a specific Scene or Label">Steered</button>
              <button type="button" class="jar-seg-btn" data-mode="chaos" title="Pure cross-era surprises across your whole library">Chaos</button>
            </div>
          </div>

          <div class="jar-ctrl-group jar-steered-only" id="jar-steered-fields" hidden>
            <input type="text" id="jar-scene" class="jar-input" list="jar-scenes-dl" placeholder="Scene / genre (e.g. Memphis)" aria-label="Scene filter" />
            <input type="text" id="jar-label" class="jar-input" list="jar-labels-dl" placeholder="Label (optional)" aria-label="Label filter" />
            <datalist id="jar-scenes-dl"></datalist>
            <datalist id="jar-labels-dl"></datalist>
          </div>

          <div class="jar-ctrl-group">
            <label class="jar-ctrl-label" for="jar-bpm">BPM</label>
            <input type="number" id="jar-bpm" class="jar-input jar-input-sm" min="60" max="180" step="1" placeholder="Auto" />
          </div>

          <div class="jar-ctrl-group">
            <label class="jar-ctrl-label" for="jar-bars">Bars</label>
            <select id="jar-bars" class="jar-select">
              <option value="4">4 bars</option>
              <option value="8" selected>8 bars</option>
              <option value="16">16 bars</option>
            </select>
          </div>

          <button type="button" class="jar-spin-btn" id="jar-spin-btn">${icons.sparkle}<span>Spin Pack</span></button>
        </div>

        <div class="jar-status-bar" id="jar-status-bar" hidden></div>

        <div class="jar-lanes" id="jar-lanes"></div>

        <div class="jar-handoff" id="jar-handoff"></div>

        <details class="jar-guide">
          <summary>Ableton Live 12 First-Steps Guide (new to sampling?)</summary>
          <ol>
            <li><strong>Audition first:</strong> Hit <em>Play Full Mix</em> or <em>Solo</em> any stem above. Like 3 lanes but not the 4th? Click <strong>Lock</strong> on the keepers and hit <strong>Re-roll</strong> on the weak lane.</li>
            <li><strong>Flip in Live 12:</strong> Click <em>Open in Live 12</em>. All 4 isolated stems are already tempo- and key-matched at Bar 1—press <kbd>Space</kbd> to play, and toggle track <kbd>S</kbd> (Solo) or yellow track numbers (Mute) to sketch an arrangement.</li>
            <li><strong>Chop on pads:</strong> Click <em>Open Pack Folder</em>, drag <code>*_16pad.adg</code> onto a MIDI track in Live, and trigger notes <strong>C1–D#2</strong> (each stem is pre-sliced into 4 quarter-loop chops).</li>
          </ol>
        </details>

        <section class="jar-recent" aria-label="Recent Roulette Packs">
          <div class="jar-recent-head">
            <h3>Recent Packs</h3>
            <button type="button" class="jar-mini-btn" id="jar-refresh-packs">Refresh</button>
          </div>
          <div class="jar-recent-list" id="jar-recent-list"></div>
        </section>
      </div>
    `;

    this.bindStaticEvents();
    store.sub("tracks", () => {
      this.renderCrate();
      this.renderLanes();
    });
  }

  mount(host: HTMLElement) {
    host.append(this.el);
    this.renderAll();
  }

  onShow() {
    void this.refreshData();
  }

  private async refreshData() {
    try {
      const [staged, packs] = await Promise.all([api.listStagedRoulette(), api.listRoulettePacks()]);
      this.staged = staged;
      this.packs = packs;
      if (!this.activePack && packs.length > 0) {
        this.activePack = packs[0];
      }
      if (!this.cratesLoaded) {
        api
          .listRadioCrates()
          .then((c) => {
            this.cratesLoaded = true;
            this.knownScenes = c.scenes.map((s) => s.label);
            this.knownLabels = c.labels.map((l) => l.label);
            this.populateDatalists();
          })
          .catch((e) => {
            console.warn("Sample Jar crates unavailable:", e);
          });
      }
      this.renderAll();
    } catch (e) {
      toast(`Sample Jar load failed: ${e}`, "error");
    }
  }

  private populateDatalists() {
    const sc = this.el.querySelector("#jar-scenes-dl");
    const lb = this.el.querySelector("#jar-labels-dl");
    if (sc) sc.innerHTML = this.knownScenes.map((s) => `<option value="${esc(s)}"></option>`).join("");
    if (lb) lb.innerHTML = this.knownLabels.map((l) => `<option value="${esc(l)}"></option>`).join("");
  }

  private bindStaticEvents() {
    this.el.querySelectorAll<HTMLButtonElement>(".jar-ctab").forEach((btn) => {
      btn.addEventListener("click", () => {
        this.crateTab = btn.dataset.ctab === "scout" ? "scout" : "jar";
        this.el.querySelectorAll<HTMLButtonElement>(".jar-ctab").forEach((b) => {
          const on = b === btn;
          b.classList.toggle("is-active", on);
          b.setAttribute("aria-selected", String(on));
        });
        this.renderCrate();
      });
    });

    this.el.querySelectorAll<HTMLButtonElement>(".jar-seg-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        this.mode = (btn.dataset.mode as Mode) || "staged";
        this.el.querySelectorAll<HTMLButtonElement>(".jar-seg-btn").forEach((b) => b.classList.toggle("is-active", b === btn));
        const sf = this.el.querySelector<HTMLElement>("#jar-steered-fields");
        if (sf) sf.hidden = this.mode !== "steered";
      });
    });

    const bpmEl = this.el.querySelector<HTMLInputElement>("#jar-bpm")!;
    bpmEl.addEventListener("input", () => {
      this.targetBpm = bpmEl.value.trim();
    });
    const barsEl = this.el.querySelector<HTMLSelectElement>("#jar-bars")!;
    barsEl.addEventListener("change", () => {
      this.bars = Number(barsEl.value) || 8;
    });
    const scEl = this.el.querySelector<HTMLInputElement>("#jar-scene")!;
    scEl.addEventListener("input", () => {
      this.sceneFilter = scEl.value.trim();
    });
    const lbEl = this.el.querySelector<HTMLInputElement>("#jar-label")!;
    lbEl.addEventListener("input", () => {
      this.labelFilter = lbEl.value.trim();
    });

    this.el.querySelector<HTMLButtonElement>("#jar-spin-btn")!.addEventListener("click", () => {
      void this.spinPack();
    });
    this.el.querySelector<HTMLButtonElement>("#jar-refresh-packs")!.addEventListener("click", () => {
      void this.refreshData();
    });
  }

  private renderAll() {
    const cnt = this.el.querySelector("#jar-count");
    if (cnt) cnt.textContent = String(this.staged.length);
    this.renderStatusBar();
    this.renderCrate();
    this.renderLanes();
    this.renderHandoff();
    this.renderRecentPacks();
  }

  private renderStatusBar() {
    const bar = this.el.querySelector<HTMLElement>("#jar-status-bar")!;
    const spinBtn = this.el.querySelector<HTMLButtonElement>("#jar-spin-btn")!;
    spinBtn.disabled = this.spinning;
    if (!this.spinStatus) {
      bar.hidden = true;
      bar.textContent = "";
    } else {
      bar.hidden = false;
      bar.textContent = this.spinStatus;
    }
  }

  private renderCrate() {
    const body = this.el.querySelector<HTMLElement>("#jar-crate-body")!;
    if (this.crateTab === "jar") {
      if (!this.staged.length) {
        body.innerHTML = `<div class="jar-empty">
          <p><strong>Your Sample Jar is empty.</strong></p>
          <p class="muted">Right-click any track in <em>Library</em> → <strong>Save to Sample Jar</strong>, press <kbd>J</kbd> in <em>DJ Mode</em>, or use <strong>Loop Scout</strong> above to find compatible breaks.</p>
          <p class="muted">You can still hit <strong>Spin Pack</strong> right now to auto-pick from your 5★ favorites.</p>
        </div>`;
        return;
      }
      body.innerHTML = `<ul class="jar-list">${this.staged
        .map((item) => {
          const t = store.byId.get(item.track_id);
          const title = t?.title || item.track_id;
          const artist = t?.artist || "Unknown Artist";
          const meta = [t?.bpm ? `${Math.round(t.bpm)} BPM` : null, t?.musical_key || null].filter(Boolean).join(" · ");
          const spanBars = Math.max(1, item.end_bar - item.start_bar);
          const clipLabel =
            item.start_ms != null && item.end_ms != null && item.end_ms > item.start_ms
              ? `${fmtTime(item.start_ms)}–${fmtTime(item.end_ms)} · ${spanBars}b`
              : item.start_bar > 0
                ? `Bars ${item.start_bar}–${item.end_bar}`
                : "";
          const activeLane = item.lane_hint.toLowerCase();
          return `<li class="jar-item" data-item="${esc(item.item_id)}" data-tid="${esc(item.track_id)}"${item.start_ms != null ? ` data-start-ms="${item.start_ms}"` : ""}>
            <div class="jar-item-top">
              <button type="button" class="jar-play-mini" data-act="play" title="${clipLabel ? `Play clipped loop (${clipLabel})` : "Play track"}">${icons.play}</button>
              <div class="jar-item-meta">
                <div class="jar-item-title" title="${esc(title)}">${esc(title)}${clipLabel ? ` <span class="jar-clip-badge num-tabular">${esc(clipLabel)}</span>` : ""}</div>
                <div class="jar-item-sub">${esc(artist)}${meta ? ` · ${esc(meta)}` : ""}</div>
              </div>
              <button type="button" class="jar-rm-btn" data-act="rm" title="Remove from Sample Jar">✕</button>
            </div>
            <div class="jar-item-lanes">
              <span class="jar-assign-lbl">Lane:</span>
              ${LANES.map(
                (ln) =>
                  `<button type="button" class="jar-lane-pill${activeLane === ln.key || this.assigned[ln.key] === item.track_id ? " is-on" : ""}" data-act="assign" data-lane="${ln.key}" title="Assign to ${ln.label} lane">${ln.short}</button>`,
              ).join("")}
            </div>
          </li>`;
        })
        .join("")}</ul>`;

      body.querySelectorAll<HTMLElement>(".jar-item").forEach((li) => {
        const itemId = li.dataset.item!;
        const tid = li.dataset.tid!;
        li.querySelector<HTMLButtonElement>("[data-act=play]")?.addEventListener("click", () => {
          const startMsRaw = li.dataset.startMs;
          const startMs = startMsRaw != null ? Number(startMsRaw) : null;
          void api
            .playTrack(tid)
            .then(() => {
              if (startMs != null && Number.isFinite(startMs) && startMs > 0) {
                return api.seek(startMs);
              }
            })
            .catch((e) => toast(String(e), "error"));
        });
        li.querySelector<HTMLButtonElement>("[data-act=rm]")?.addEventListener("click", () => {
          void api
            .removeStagedRoulette(itemId)
            .then(() => {
              this.staged = this.staged.filter((x) => x.item_id !== itemId);
              this.renderAll();
            })
            .catch((e) => toast(String(e), "error"));
        });
        li.querySelectorAll<HTMLButtonElement>("[data-act=assign]").forEach((btn) => {
          btn.addEventListener("click", () => {
            const lane = btn.dataset.lane as RouletteLaneName;
            this.assigned[lane] = tid;
            this.locked[lane] = tid;
            void api.updateStagedLane(itemId, lane).catch((e) => toast(`Failed to save lane hint: ${e}`, "error"));
            const found = this.staged.find((x) => x.item_id === itemId);
            if (found) found.lane_hint = lane;
            toast(
              this.activePack
                ? `Pinned to ${lane.toUpperCase()} — click Rebuild Pack to update the mix & stems`
                : `Pinned to ${lane.toUpperCase()} lane`,
            );
            this.renderAll();
          });
        });
      });
    } else {
      body.innerHTML = `
        <form class="jar-scout-form" id="jar-scout-form">
          <input type="search" id="sc-q" class="jar-input" value="${esc(this.scoutQuery)}" placeholder="Describe a sound (e.g. dusty 90s break)…" />
          <div class="jar-scout-row">
            <select id="sc-lane" class="jar-select">
              ${LANES.map((l) => `<option value="${l.key}"${this.scoutLane === l.key ? " selected" : ""}>${l.label}</option>`).join("")}
            </select>
            <input type="number" id="sc-bpm" class="jar-input jar-input-sm" value="${esc(this.scoutBpm)}" placeholder="BPM" min="50" max="190" />
            <input type="text" id="sc-key" class="jar-input jar-input-xs" value="${esc(this.scoutKey)}" placeholder="Key (8A)" />
          </div>
          <div class="jar-scout-row">
            <input type="text" id="sc-scene" class="jar-input" list="jar-scenes-dl" value="${esc(this.scoutScene)}" placeholder="Scene / genre (optional)" />
            <button type="submit" class="jar-mini-btn jar-mini-primary">${this.scoutLoading ? "…" : "Search"}</button>
          </div>
        </form>
        <div class="jar-scout-results">
          ${
            !this.scoutResults.length
              ? `<p class="muted jar-empty-sm">${this.scoutLoading ? "Searching compatible loops…" : "Search by vibe, BPM (2:1 half/double-time aware), or Camelot key."}</p>`
              : `<ul class="jar-list">${this.scoutResults
                  .map(
                    (hit) => `<li class="jar-item" data-tid="${esc(hit.track_id)}">
                      <div class="jar-item-top">
                        <button type="button" class="jar-play-mini" data-act="play" title="Play track">${icons.play}</button>
                        <div class="jar-item-meta">
                          <div class="jar-item-title" title="${esc(hit.title)}">${esc(hit.title)}${hit.is_5star ? ' <span class="jar-star">★</span>' : ""}</div>
                          <div class="jar-item-sub">${esc(hit.artist)} · ${Math.round(hit.folded_bpm)} BPM · ${esc(hit.camelot_key)}</div>
                        </div>
                        <button type="button" class="jar-mini-btn" data-act="jar" title="Save to Sample Jar">+ Jar</button>
                      </div>
                      <div class="jar-item-lanes">
                        <span class="jar-assign-lbl">Pin:</span>
                        ${LANES.map(
                          (ln) =>
                            `<button type="button" class="jar-lane-pill${this.assigned[ln.key] === hit.track_id ? " is-on" : ""}" data-act="pin" data-lane="${ln.key}" title="Pin to ${ln.label} lane">${ln.short}</button>`,
                        ).join("")}
                      </div>
                    </li>`,
                  )
                  .join("")}</ul>`
          }
        </div>
      `;

      const form = body.querySelector<HTMLFormElement>("#jar-scout-form")!;
      form.addEventListener("submit", (e) => {
        e.preventDefault();
        this.scoutQuery = body.querySelector<HTMLInputElement>("#sc-q")!.value.trim();
        this.scoutLane = (body.querySelector<HTMLSelectElement>("#sc-lane")!.value as RouletteLaneName) || "drums";
        this.scoutBpm = body.querySelector<HTMLInputElement>("#sc-bpm")!.value.trim();
        this.scoutKey = body.querySelector<HTMLInputElement>("#sc-key")!.value.trim();
        this.scoutScene = body.querySelector<HTMLInputElement>("#sc-scene")!.value.trim();
        void this.runScout();
      });

      body.querySelectorAll<HTMLElement>(".jar-scout-results .jar-item").forEach((li) => {
        const tid = li.dataset.tid!;
        li.querySelector<HTMLButtonElement>("[data-act=play]")?.addEventListener("click", () => {
          void api.playTrack(tid).catch((e) => toast(String(e), "error"));
        });
        li.querySelector<HTMLButtonElement>("[data-act=jar]")?.addEventListener("click", () => {
          void api
            .stageRoulette(tid, "track")
            .then(() => {
              toast("Added to Sample Jar");
              return api.listStagedRoulette();
            })
            .then((rows) => {
              this.staged = rows;
              const cnt = this.el.querySelector("#jar-count");
              if (cnt) cnt.textContent = String(this.staged.length);
            })
            .catch((e) => toast(String(e), "error"));
        });
        li.querySelectorAll<HTMLButtonElement>("[data-act=pin]").forEach((btn) => {
          btn.addEventListener("click", () => {
            const lane = btn.dataset.lane as RouletteLaneName;
            this.assigned[lane] = tid;
            this.locked[lane] = tid;
            toast(
              this.activePack
                ? `Pinned to ${lane.toUpperCase()} — click Rebuild Pack to update the mix & stems`
                : `Pinned to ${lane.toUpperCase()} lane`,
            );
            this.renderAll();
          });
        });
      });
    }
  }

  private async runScout() {
    const run = this.scoutRunner.next();
    this.scoutLoading = true;
    this.renderCrate();
    try {
      const parsedBpm = this.scoutBpm ? Number(this.scoutBpm) : NaN;
      const res = await api.searchLoops({
        q: this.scoutQuery || undefined,
        lane: this.scoutLane,
        bpm: Number.isFinite(parsedBpm) && parsedBpm > 0 ? parsedBpm : undefined,
        key: this.scoutKey || undefined,
        scene: this.scoutScene || undefined,
        bars: this.bars,
        limit: 25,
      });
      if (!run.isCurrent()) return;
      this.scoutResults = res.loops ?? [];
    } catch (e) {
      if (!run.isCurrent()) return;
      toast(`Loop Scout failed: ${e}`, "error");
    } finally {
      if (run.isCurrent()) {
        this.scoutLoading = false;
        this.renderCrate();
      }
    }
  }

  private packLaneFor(lane: RouletteLaneName): RoulettePackLane | null {
    const lanes = this.activePack?.provenance?.lanes;
    if (!Array.isArray(lanes)) return null;
    return lanes.find((l) => l.lane === lane) ?? null;
  }

  /** Returns lane names where the user pinned a different track than what's rendered in `activePack`. */
  private pendingSwappedLanes(): RouletteLaneName[] {
    if (!this.activePack) return [];
    const out: RouletteLaneName[] = [];
    for (const ln of LANES) {
      const pinnedId = this.locked[ln.key] || this.assigned[ln.key] || null;
      const packLane = this.packLaneFor(ln.key);
      if (pinnedId && packLane?.track_id !== pinnedId) out.push(ln.key);
    }
    return out;
  }

  /** Rebuilds the active pack keeping unchanged lanes locked and swapping in newly pinned tracks. */
  private async rebuildPackWithSwaps() {
    const swapped = this.pendingSwappedLanes();
    const locks: Record<string, string> = {};
    for (const ln of LANES) {
      const packLane = this.packLaneFor(ln.key);
      const tid = this.locked[ln.key] || this.assigned[ln.key] || packLane?.track_id || null;
      if (tid) {
        locks[ln.key] = tid;
        this.locked[ln.key] = tid;
        this.assigned[ln.key] = tid;
      }
    }
    const label = swapped.map((l) => l.toUpperCase()).join(", ");
    await this.spinPack(
      locks,
      [],
      label
        ? `Rebuilding pack with new ${label} stem (keeping other lanes cached)…`
        : "Rebuilding pack with pinned lanes…",
    );
  }

  private renderLanes() {
    const host = this.el.querySelector<HTMLElement>("#jar-lanes")!;
    host.innerHTML = LANES.map((meta) => {
      const packLane = this.packLaneFor(meta.key);
      const pinnedId = this.locked[meta.key] || this.assigned[meta.key] || null;
      const pinnedTrack = pinnedId ? store.byId.get(pinnedId) : null;
      const isLocked = Boolean(this.locked[meta.key]);

      const title = pinnedTrack?.title ?? packLane?.title ?? "Auto-pick on Spin";
      const artist = pinnedTrack?.artist ?? packLane?.artist ?? meta.hint;
      const year = pinnedTrack?.year ?? packLane?.release_year ?? null;
      const srcBpm = pinnedTrack?.bpm ?? packLane?.source_bpm ?? null;
      const srcKey = pinnedTrack?.musical_key ?? packLane?.source_key ?? null;
      const matchesPack = Boolean(packLane && (!pinnedId || packLane.track_id === pinnedId));
      const needsRebuild = Boolean(this.activePack && pinnedId && packLane?.track_id !== pinnedId);
      const tuneTxt = matchesPack && packLane
        ? `${packLane.transpose_semitones >= 0 ? "+" : ""}${packLane.transpose_semitones} st · ${packLane.detune_cents >= 0 ? "+" : ""}${Math.round(packLane.detune_cents)}¢`
        : null;
      const canSolo = matchesPack && Boolean(this.activePack && packLane?.relative_sample_path);
      const trackIdForLock = pinnedId || packLane?.track_id || null;

      return `<article class="jar-lane-card${isLocked ? " is-locked" : ""}${matchesPack ? " has-stem" : ""}${needsRebuild ? " is-pending" : ""}" data-lane="${meta.key}">
        <header class="jar-lane-head">
          <div>
            <span class="jar-lane-tag">${meta.label}</span>
            <span class="jar-lane-hint" title="${esc(meta.warpTip)}">${esc(meta.hint)}</span>
          </div>
          <button type="button" class="jar-lock-btn${isLocked ? " is-on" : ""}" data-act="lock" ${trackIdForLock ? "" : "disabled"} title="${isLocked ? "Unlock lane" : "Lock this track for the next spin"}">
            ${isLocked ? icons.lock : icons.unlock}<span>${isLocked ? "Locked" : "Lock"}</span>
          </button>
        </header>
        <div class="jar-lane-body">
          <div class="jar-lane-title" title="${esc(title)}">${esc(title)}</div>
          <div class="jar-lane-artist">${esc(artist)}${year ? ` (${year})` : ""}</div>
          <div class="jar-lane-chips">
            ${needsRebuild ? `<span class="jar-chip jar-chip-warn" title="Audio mix still uses previous stem — click Rebuild Pack to separate & remix">Pending rebuild</span>` : ""}
            ${srcBpm ? `<span class="jar-chip">${Math.round(srcBpm)} BPM</span>` : ""}
            ${srcKey ? `<span class="jar-chip">${esc(srcKey)}</span>` : ""}
            ${tuneTxt ? `<span class="jar-chip jar-chip-accent" title="Auto pitch & micro-tuning applied to lock all 4 stems to A=440 Hz">${esc(tuneTxt)}</span>` : ""}
            ${matchesPack && packLane ? `<span class="jar-chip" title="${esc(meta.warpTip)}">${esc(packLane.warp_mode)}</span>` : ""}
          </div>
        </div>
        <footer class="jar-lane-foot">
          ${
            needsRebuild
              ? `<button type="button" class="jar-mini-btn jar-mini-accent" data-act="rebuild" ${this.spinning ? "disabled" : ""} title="Separate this stem and rebuild the pack keeping the other 3 lanes">Rebuild Pack</button>`
              : ""
          }
          <button type="button" class="jar-mini-btn" data-act="solo" ${canSolo || trackIdForLock ? "" : "disabled"} title="${canSolo ? "Solo isolated stem FLAC via Rust WASAPI" : "Play raw source track"}">
            ${canSolo ? "Solo Stem" : "Preview"}
          </button>
          <button type="button" class="jar-mini-btn" data-act="reroll" ${this.spinning ? "disabled" : ""} title="Keep the other 3 lanes locked and re-roll only ${meta.label}">
            Re-roll
          </button>
          ${pinnedId ? `<button type="button" class="jar-mini-btn" data-act="clear" title="Clear manual assignment">Clear</button>` : ""}
        </footer>
      </article>`;
    }).join("");

    host.querySelectorAll<HTMLElement>(".jar-lane-card").forEach((card) => {
      const lane = card.dataset.lane as RouletteLaneName;
      const packLane = this.packLaneFor(lane);
      const pinnedId = this.locked[lane] || this.assigned[lane] || null;
      const tid = pinnedId || packLane?.track_id || null;

      card.querySelector<HTMLButtonElement>("[data-act=lock]")?.addEventListener("click", () => {
        if (this.locked[lane]) {
          delete this.locked[lane];
        } else if (tid) {
          this.locked[lane] = tid;
          this.assigned[lane] = tid;
        }
        this.renderLanes();
      });

      card.querySelector<HTMLButtonElement>("[data-act=clear]")?.addEventListener("click", () => {
        delete this.locked[lane];
        delete this.assigned[lane];
        this.renderAll();
      });

      card.querySelector<HTMLButtonElement>("[data-act=solo]")?.addEventListener("click", () => {
        const matchesPack = Boolean(packLane && (!pinnedId || packLane.track_id === pinnedId));
        if (matchesPack && this.activePack && packLane?.relative_sample_path) {
          const full = `${this.activePack.pack_dir}\\${packLane.relative_sample_path.replace(/\//g, "\\")}`;
          void api
            .playLocalPackAudio(full, `${lane.toUpperCase()} Stem — ${packLane.title}`, packLane.artist)
            .catch((e) => toast(`Solo failed: ${e}`, "error"));
        } else if (tid) {
          void api.playTrack(tid).catch((e) => toast(String(e), "error"));
        }
      });

      card.querySelector<HTMLButtonElement>("[data-act=reroll]")?.addEventListener("click", () => {
        void this.rerollSingleLane(lane);
      });
      card.querySelector<HTMLButtonElement>("[data-act=rebuild]")?.addEventListener("click", () => {
        void this.rebuildPackWithSwaps();
      });
    });
  }

  private renderHandoff() {
    const host = this.el.querySelector<HTMLElement>("#jar-handoff")!;
    const p = this.activePack;
    if (!p) {
      host.innerHTML = `<div class="jar-handoff-empty muted">Spin a pack (or pick a Recent Pack below) to audition the 4-stem mix and open it in Ableton Live 12.</div>`;
      return;
    }
    const bpm = p.provenance?.target_bpm ? `${Math.round(p.provenance.target_bpm)} BPM` : "";
    const bars = p.provenance?.bars ? `${p.provenance.bars} bars` : "";
    const swapped = this.pendingSwappedLanes();
    const swappedSub = swapped.length
      ? `${swapped.map((l) => l.toUpperCase()).join(", ")} changed — rebuild pack to update mix & stems`
      : [bpm, bars, p.adg_path ? "16-pad .adg ready" : null].filter(Boolean).join(" · ");
    host.innerHTML = `
      <div class="jar-handoff-meta">
        <div class="jar-handoff-name">${esc(p.pack_name)}</div>
        <div class="jar-handoff-sub${swapped.length ? " jar-handoff-warn" : ""}">${esc(swappedSub)}</div>
      </div>
      <div class="jar-handoff-actions">
        ${
          swapped.length
            ? `<button type="button" class="jar-btn-accent" id="jar-rebuild-pack" ${this.spinning ? "disabled" : ""}>${icons.sparkle}<span>Rebuild Pack</span></button>`
            : ""
        }
        <button type="button" class="jar-btn-primary" id="jar-play-mix" ${p.preview_path ? "" : "disabled"}>${icons.play}<span>Play Full Mix</span></button>
        <button type="button" class="jar-btn-accent" id="jar-open-als" ${p.als_path ? "" : "disabled"}>Open in Live 12</button>
        <button type="button" class="jar-mini-btn" id="jar-open-dir">Open Pack Folder</button>
      </div>
    `;

    host.querySelector<HTMLButtonElement>("#jar-rebuild-pack")?.addEventListener("click", () => {
      void this.rebuildPackWithSwaps();
    });

    host.querySelector<HTMLButtonElement>("#jar-play-mix")?.addEventListener("click", () => {
      if (!p.preview_path) return;
      void api
        .playLocalPackAudio(p.preview_path, `Full Mix — ${p.pack_name}`, `${bpm} · ${bars}`)
        .catch((e) => toast(`Preview failed: ${e}`, "error"));
    });
    host.querySelector<HTMLButtonElement>("#jar-open-als")?.addEventListener("click", () => {
      if (!p.als_path) return;
      void api
        .openPackInShell(p.als_path)
        .then(() => toast("Launching Ableton Live 12…"))
        .catch((e) => toast(`Open failed: ${e}`, "error"));
    });
    host.querySelector<HTMLButtonElement>("#jar-open-dir")?.addEventListener("click", () => {
      void api.openPackInShell(p.pack_dir).catch((e) => toast(`Open folder failed: ${e}`, "error"));
    });
  }

  private renderRecentPacks() {
    const list = this.el.querySelector<HTMLElement>("#jar-recent-list")!;
    if (!this.packs.length) {
      list.innerHTML = `<p class="muted jar-empty-sm">No packs spun yet in D:\\Ableton_Roulette_Packs.</p>`;
      return;
    }
    list.innerHTML = this.packs
      .map((p, idx) => {
        const active = this.activePack?.pack_dir === p.pack_dir;
        const artists = (p.provenance?.lanes ?? []).map((l) => l.artist).slice(0, 4).join(" × ");
        const bpm = p.provenance?.target_bpm ? `${Math.round(p.provenance.target_bpm)} BPM` : "";
        return `<div class="jar-pack-row${active ? " is-active" : ""}" data-idx="${idx}">
          <div class="jar-pack-info">
            <div class="jar-pack-title">${esc(p.pack_name)} ${bpm ? `<span class="jar-chip">${esc(bpm)}</span>` : ""}</div>
            <div class="jar-pack-sub">${esc(artists)}</div>
          </div>
          <div class="jar-pack-btns">
            <button type="button" class="jar-mini-btn" data-act="load">Load</button>
            <button type="button" class="jar-mini-btn" data-act="play" ${p.preview_path ? "" : "disabled"}>Play</button>
            <button type="button" class="jar-mini-btn" data-act="open" ${p.als_path ? "" : "disabled"}>Live 12</button>
          </div>
        </div>`;
      })
      .join("");

    list.querySelectorAll<HTMLElement>(".jar-pack-row").forEach((row) => {
      const p = this.packs[Number(row.dataset.idx)];
      if (!p) return;
      row.querySelector<HTMLButtonElement>("[data-act=load]")?.addEventListener("click", () => {
        this.activePack = p;
        this.assigned = {};
        this.locked = {};
        this.renderAll();
      });
      row.querySelector<HTMLButtonElement>("[data-act=play]")?.addEventListener("click", () => {
        if (!p.preview_path) return;
        this.activePack = p;
        this.renderAll();
        void api.playLocalPackAudio(p.preview_path, `Full Mix — ${p.pack_name}`, "Ableton Roulette").catch((e) => toast(String(e), "error"));
      });
      row.querySelector<HTMLButtonElement>("[data-act=open]")?.addEventListener("click", () => {
        if (!p.als_path) return;
        void api.openPackInShell(p.als_path).catch((e) => toast(String(e), "error"));
      });
    });
  }

  private async rerollSingleLane(targetLane: RouletteLaneName) {
    const locks: Record<string, string> = {};
    const exclude: string[] = [];
    for (const ln of LANES) {
      const packLane = this.packLaneFor(ln.key);
      const curId = this.locked[ln.key] || this.assigned[ln.key] || packLane?.track_id || null;
      if (ln.key === targetLane) {
        if (curId) exclude.push(curId);
        delete this.locked[ln.key];
        delete this.assigned[ln.key];
      } else if (curId) {
        locks[ln.key] = curId;
        this.locked[ln.key] = curId;
        this.assigned[ln.key] = curId;
      }
    }
    await this.spinPack(locks, exclude, `Re-rolling ${targetLane.toUpperCase()} lane (keeping other 3 cached)…`);
  }

  private async spinPack(
    overrideLocks?: Record<string, string>,
    excludeIds?: string[],
    customStatus?: string,
  ) {
    if (this.spinning) return;
    this.spinning = true;
    this.spinStatus = customStatus || "Separating stems on RTX 4090 & building Ableton Live 12 pack…";
    this.renderAll();

    const lockedLanes: Record<string, string> = overrideLocks ?? {};
    if (!overrideLocks) {
      for (const ln of LANES) {
        const tid = this.locked[ln.key] || this.assigned[ln.key];
        if (tid) lockedLanes[ln.key] = tid;
      }
    }

    const body: Record<string, unknown> = {
      mode: this.mode,
      bars: this.bars,
      wait: false,
      locked_lanes: lockedLanes,
    };
    if (excludeIds && excludeIds.length) body.exclude_track_ids = excludeIds;
    if (this.targetBpm) {
      const bpmNum = Number(this.targetBpm);
      if (Number.isFinite(bpmNum) && bpmNum >= 40 && bpmNum <= 240) {
        body.bpm = bpmNum;
      }
    }
    if (this.mode === "steered") {
      if (this.sceneFilter) body.scene = this.sceneFilter;
      if (this.labelFilter) body.label = this.labelFilter;
    }

    try {
      const job = await api.requestStems(body);
      this.pollJob(job.job_id);
    } catch (e) {
      this.spinning = false;
      this.spinStatus = "";
      this.renderAll();
      toast(`Spin failed: ${e}`, "error");
    }
  }

  private pollJob(jobId: string) {
    if (this.pollTimer != null) window.clearTimeout(this.pollTimer);
    const tick = async () => {
      try {
        const st: StemJobResponse = await api.getStemJob(jobId);
        if (st.status === "queued") {
          this.spinStatus = "Queued stem separation — waiting for GPU worker…";
          this.renderStatusBar();
          this.pollTimer = window.setTimeout(() => void tick(), 1200);
          return;
        }
        if (st.status === "running") {
          this.spinStatus = "Separating stems on GPU & assembling Ableton Live 12 pack…";
          this.renderStatusBar();
          this.pollTimer = window.setTimeout(() => void tick(), 1200);
          return;
        }
        this.spinning = false;
        this.spinStatus = "";
        if (st.status === "completed") {
          toast("Ableton pack ready! Playing preview mix…");
          const packs = await api.listRoulettePacks();
          this.packs = packs;
          const packDir = typeof st.result?.pack_dir === "string" ? st.result.pack_dir : null;
          this.activePack = (packDir && packs.find((p) => p.pack_dir.toLowerCase() === packDir.toLowerCase())) || packs[0] || null;
          // Keep user's explicit locks, clear non-locked manual assignments so new pack lanes display cleanly
          for (const ln of LANES) {
            if (!this.locked[ln.key]) delete this.assigned[ln.key];
          }
          this.renderAll();
          if (this.activePack?.preview_path) {
            const bpm = this.activePack.provenance?.target_bpm ? `${Math.round(this.activePack.provenance.target_bpm)} BPM` : "";
            void api
              .playLocalPackAudio(this.activePack.preview_path, `Full Mix — ${this.activePack.pack_name}`, bpm)
              .catch((e) => toast(`Preview playback failed: ${e}`, "error"));
          }
        } else {
          this.renderAll();
          toast(`Spin failed: ${st.error || "unknown error"}`, "error");
        }
      } catch (e) {
        this.spinning = false;
        this.spinStatus = "";
        this.renderAll();
        toast(`Job poll error: ${e}`, "error");
      }
    };
    this.pollTimer = window.setTimeout(() => void tick(), 900);
  }
}
