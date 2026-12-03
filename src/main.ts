// App shell: header (tabs · Ctrl+K unified search · diagnostics · mini spectrum),
// view host, and the bottom player bar. All audio is owned by the Rust engine.

import { api, IS_TAURI, on, type Diagnostics, type SearchHit, type Track } from "./api";
import { drawCover } from "./covers";
import { icons } from "./icons";
import {
  codecLabel,
  dispatchMediaKey,
  fmtRate,
  fmtTime,
  initStoreEvents,
  loadLibrary,
  next,
  playFrom,
  prev,
  rate,
  revealOmakase,
  store,
  surpriseMe,
  toast,
  togglePlay,
} from "./store";
import { GalaxyView } from "./views/GalaxyView";
import { LibraryView } from "./views/LibraryView";
import { RadioView } from "./views/RadioView";

const $ = <T extends HTMLElement = HTMLElement>(sel: string, root: ParentNode = document) => root.querySelector<T>(sel)!;
const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);

// ---------------------------------------------------------------------------- markup

const app = $("#app");
app.innerHTML = `
<header class="topbar">
  <nav class="tabs" role="tablist" aria-label="Views">
    <button type="button" role="tab" class="tab" id="tab-library" aria-selected="true" aria-controls="view-library">Library</button>
    <button type="button" role="tab" class="tab" id="tab-galaxy" aria-selected="false" aria-controls="view-galaxy" tabindex="-1">3D Galaxy</button>
    <button type="button" role="tab" class="tab" id="tab-radio" aria-selected="false" aria-controls="view-radio" tabindex="-1">DJ Mode</button>
  </nav>
  <div class="search" role="search">
    <span class="search-icon">${icons.search}</span>
    <input id="search-input" type="search" autocomplete="off" spellcheck="false"
      placeholder="Search tracks, artists, albums — or describe a sound…"
      role="combobox" aria-expanded="false" aria-controls="search-results" aria-autocomplete="list" aria-label="Unified search" />
    <kbd class="search-kbd">Ctrl K</kbd>
    <div id="search-results" class="search-results" role="listbox" aria-label="Search results" hidden></div>
  </div>
  <div class="topbar-right">
    <span class="track-count" id="track-count">— tracks</span>
    <button type="button" class="diag-btn" id="diag-btn">Diagnostics (0)</button>
    <div class="mini-spectrum" id="mini-spectrum" aria-hidden="true">${"<span></span>".repeat(12)}</div>
  </div>
</header>

<main id="views">
  <div class="view" id="view-library" role="tabpanel" aria-labelledby="tab-library"></div>
  <div class="view" id="view-galaxy" role="tabpanel" aria-labelledby="tab-galaxy" hidden></div>
  <div class="view" id="view-radio" role="tabpanel" aria-labelledby="tab-radio" hidden></div>
</main>

<footer class="player" aria-label="Player">
  <div class="scrubber" id="scrubber" role="slider" tabindex="0" aria-label="Seek" aria-valuemin="0" aria-valuemax="0" aria-valuenow="0" aria-valuetext="0:00">
    <div class="scrub-track"><div class="scrub-hover"></div><div class="scrub-fill"></div><div class="scrub-knob"></div></div>
    <div class="scrub-tip" hidden>0:00</div>
  </div>

  <div class="pb-left">
    <button type="button" class="tbtn" id="btn-prev" aria-label="Previous" title="Previous (F9 / Ctrl+←)">${icons.prev}</button>
    <button type="button" class="tbtn tbtn-play" id="btn-play" aria-label="Play" title="Play / Pause (F10 / Space)">${icons.play}</button>
    <button type="button" class="tbtn" id="btn-next" aria-label="Next" title="Next (F11 / Ctrl+→)">${icons.next}</button>
    <button type="button" class="surprise" id="btn-surprise" aria-label="Surprise me" title="Surprise me — Blind Omakase">${icons.sparkle}</button>
    <span class="pb-time"><span id="t-elapsed">0:00</span><span class="pb-time-sep"> / </span><span id="t-total">0:00</span></span>
  </div>

  <div class="pb-center">
    <button type="button" class="pb-np" id="pb-np" aria-label="Now playing">
      <canvas class="pb-cover" id="pb-cover" width="36" height="36" aria-hidden="true"></canvas>
      <span class="pb-meta">
        <span class="pb-title" id="pb-title">Nothing playing</span>
        <span class="pb-sub" id="pb-sub">Double-click a track or press Surprise me</span>
      </span>
    </button>
    <div class="pb-actions">
      <button type="button" class="ibtn" id="btn-up" aria-label="Like (5.0★)" aria-pressed="false">${icons.thumbUp}</button>
      <button type="button" class="ibtn" id="btn-down" aria-label="Dislike (0.5★)" aria-pressed="false">${icons.thumbDown}</button>
      <button type="button" class="ibtn" id="btn-more" aria-label="More actions" aria-haspopup="menu">${icons.more}</button>
    </div>
  </div>

  <div class="pb-right">
    <div class="fmt-badge" id="fmt-badge" title="">
      <span id="fmt-codec">—</span><span class="sep">|</span><span id="fmt-rate">—</span><span class="sep">|</span><span id="fmt-mode">Shared</span>
    </div>
    <label class="pitch" title="Varispeed (double-click to reset)">
      <span class="pitch-label">Pitch</span>
      <input type="range" id="pitch" min="-16" max="8" step="0.1" value="0" aria-label="Pitch percent" />
      <output id="pitch-out" for="pitch">0.0%</output>
    </label>
    <button type="button" role="switch" aria-checked="false" class="dac-switch" id="dac-switch" title="Lock the DAC: WASAPI Exclusive bit-perfect output">
      <span class="dac-lock">${icons.unlock}</span><span class="dac-text">DAC</span><span class="switch-pill" aria-hidden="true"><span class="switch-knob"></span></span>
    </button>
    <div class="volume" id="volume" role="slider" tabindex="0" aria-label="Volume" aria-valuemin="0" aria-valuemax="100" aria-valuenow="80">
      <svg viewBox="0 0 64 20" width="64" height="20" aria-hidden="true">
        <polygon class="vol-bg" points="1,19 63,19 63,1"></polygon>
        <polygon class="vol-fill" id="vol-fill" points="1,19 50.6,19 50.6,4.2"></polygon>
      </svg>
    </div>
  </div>
</footer>

<dialog id="diag-dialog" class="diag-dialog" closedby="any" aria-labelledby="diag-title">
  <div class="diag-head">
    <h2 id="diag-title">Diagnostics</h2>
    <button type="button" class="ibtn" id="diag-close" aria-label="Close">✕</button>
  </div>
  <div class="diag-body" id="diag-body"></div>
</dialog>
`;

// ---------------------------------------------------------------------------- views / tabs

const library = new LibraryView();
library.mount($("#view-library"));
const galaxy = new GalaxyView();
galaxy.mount($("#view-galaxy"));
const radio = new RadioView();
radio.mount($("#view-radio"));
store.sub("radio-seed", () => selectTab(tabs[2]));

const tabs = [...document.querySelectorAll<HTMLButtonElement>(".tab")];
function selectTab(tab: HTMLButtonElement) {
  for (const t of tabs) {
    const on = t === tab;
    t.setAttribute("aria-selected", String(on));
    t.tabIndex = on ? 0 : -1;
    $(`#${t.getAttribute("aria-controls")}`).hidden = !on;
  }
  galaxy.setActive(tab === tabs[1]);
}
tabs.forEach((t, i) => {
  t.addEventListener("click", () => selectTab(t));
  t.addEventListener("keydown", (e) => {
    if (e.key !== "ArrowRight" && e.key !== "ArrowLeft") return;
    const n = tabs[(i + (e.key === "ArrowRight" ? 1 : tabs.length - 1)) % tabs.length];
    selectTab(n);
    n.focus();
  });
});

// ---------------------------------------------------------------------------- search

const searchInput = $<HTMLInputElement>("#search-input");
const searchResults = $("#search-results");
let haystack: string[] = [];
let semanticTimer = 0;
let semanticSeq = 0;
let localHits: Track[] = [];
let semanticHits: { t: Track; score: number | null }[] = [];
let semanticState: "idle" | "loading" | "error" = "idle";
let activeIdx = -1;

const norm = (s: string) =>
  s
    .normalize("NFKD")
    .replace(/\p{M}/gu, "")
    .toLowerCase();

function flattenStrings(v: unknown, out: string[]) {
  if (typeof v === "string") out.push(v);
  else if (Array.isArray(v)) v.forEach((x) => flattenStrings(x, out));
  else if (v && typeof v === "object") Object.values(v).forEach((x) => flattenStrings(x, out));
}

function buildHaystack() {
  haystack = store.tracks.map((t) => {
    const parts = [t.title, t.artist, t.album, t.album_artist ?? "", t.moniker ?? "", t.creator ?? "", t.label ?? "", t.genre ?? "", t.scene ?? ""];
    if (t.script_variants_json) {
      try {
        flattenStrings(JSON.parse(t.script_variants_json), parts);
      } catch {
        parts.push(t.script_variants_json);
      }
    }
    return norm(parts.join("\u0001"));
  });
}

function localSearch(q: string): Track[] {
  const tokens = norm(q).split(/\s+/).filter(Boolean);
  if (!tokens.length) return [];
  const exact: Track[] = [];
  const rest: Track[] = [];
  const first = tokens[0];
  for (let i = 0; i < haystack.length && exact.length + rest.length < 400; i++) {
    const hs = haystack[i];
    if (tokens.every((tk) => hs.includes(tk))) {
      const t = store.tracks[i];
      (norm(t.title).startsWith(first) || norm(t.artist).startsWith(first) ? exact : rest).push(t);
    }
  }
  return [...exact, ...rest].slice(0, 40);
}

function resultItems(): Track[] {
  return [...localHits, ...semanticHits.map((s) => s.t)];
}

function renderResults() {
  const q = searchInput.value.trim();
  if (!q) {
    searchResults.hidden = true;
    searchInput.setAttribute("aria-expanded", "false");
    return;
  }
  let i = 0;
  const row = (t: Track, extra = "") => {
    const blind = t.id === store.nowPlayingId && store.blind;
    const id = `sr-${i}`;
    const html = `<div class="sr-item${i === activeIdx ? " active" : ""}" role="option" id="${id}" data-i="${i}" aria-selected="${i === activeIdx}">
      <span class="sr-title">${blind ? "▒▒▒▒▒▒" : esc(t.title)}</span>
      <span class="sr-sub">${blind ? "Blind Omakase" : esc([t.artist, t.album, t.year].filter(Boolean).join(" · "))}</span>
      <span class="sr-extra">${extra}</span></div>`;
    i++;
    return html;
  };
  let html = `<div class="sr-section">Library matches <span class="sr-count">${localHits.length}</span></div>`;
  html += localHits.length ? localHits.map((t) => row(t, fmtTime(t.duration_ms))).join("") : `<div class="sr-empty">No exact matches</div>`;
  html += `<div class="sr-section">Sounds like · CLAP semantic ${
    semanticState === "loading" ? '<span class="sr-count">searching…</span>' : `<span class="sr-count">${semanticHits.length}</span>`
  }</div>`;
  if (semanticState === "error") html += `<div class="sr-empty">music-core semantic search unavailable</div>`;
  else if (semanticHits.length) html += semanticHits.map((s) => row(s.t, s.score != null ? s.score.toFixed(3) : "")).join("");
  else if (semanticState !== "loading") html += `<div class="sr-empty">Type 3+ characters for semantic matches</div>`;
  html += `<div class="sr-foot"><kbd>Enter</kbd> play · <kbd>Shift</kbd>+<kbd>Enter</kbd> reveal in library · <kbd>Esc</kbd> close</div>`;
  searchResults.innerHTML = html;
  searchResults.hidden = false;
  searchInput.setAttribute("aria-expanded", "true");
  if (activeIdx >= 0) searchInput.setAttribute("aria-activedescendant", `sr-${activeIdx}`);
  else searchInput.removeAttribute("aria-activedescendant");
}

function runSearch() {
  const q = searchInput.value.trim();
  localHits = localSearch(q);
  activeIdx = resultItems().length ? 0 : -1;
  clearTimeout(semanticTimer);
  semanticHits = [];
  semanticState = "idle";
  if (q.length >= 3) {
    semanticState = "loading";
    const seq = ++semanticSeq;
    semanticTimer = window.setTimeout(async () => {
      try {
        const hits: SearchHit[] = await api.semanticSearch(q, 40);
        if (seq !== semanticSeq) return;
        const seen = new Set(localHits.map((t) => t.id));
        semanticHits = hits
          .map((h) => ({ t: store.byId.get(h.track_id)!, score: h.score }))
          .filter((h) => h.t && !seen.has(h.t.id))
          .slice(0, 25);
        semanticState = "idle";
      } catch {
        if (seq !== semanticSeq) return;
        semanticState = "error";
      }
      if (activeIdx < 0 && resultItems().length) activeIdx = 0;
      renderResults();
    }, 220);
  }
  renderResults();
  if (tabs[1].getAttribute("aria-selected") === "true") {
    galaxy.setSearchMatches(resultItems().map((t) => t.id), q);
  }
}

function activate(i: number, reveal: boolean) {
  const items = resultItems();
  const t = items[i];
  if (!t) return;
  closeSearch();
  if (reveal) {
    if (tabs[1].getAttribute("aria-selected") === "true") {
      galaxy.focusTrack(t.id, true);
    } else {
      selectTab(tabs[0]);
      library.revealTrack(t.id);
    }
  } else void playFrom(items.map((x) => x.id), i);
}

function closeSearch() {
  searchResults.hidden = true;
  searchInput.setAttribute("aria-expanded", "false");
  searchInput.blur();
}

searchInput.addEventListener("input", runSearch);
searchInput.addEventListener("focus", () => {
  if (searchInput.value.trim()) renderResults();
});
searchInput.addEventListener("keydown", (e) => {
  const n = resultItems().length;
  if (e.key === "ArrowDown" && n) activeIdx = (activeIdx + 1) % n;
  else if (e.key === "ArrowUp" && n) activeIdx = (activeIdx - 1 + n) % n;
  else if (e.key === "Enter") return activate(activeIdx, e.shiftKey);
  else if (e.key === "Escape") {
    if (searchInput.value) searchInput.value = "";
    return closeSearch();
  } else return;
  e.preventDefault();
  renderResults();
  document.getElementById(`sr-${activeIdx}`)?.scrollIntoView({ block: "nearest" });
});
searchResults.addEventListener("pointerdown", (e) => e.preventDefault()); // keep focus in the input
searchResults.addEventListener("click", (e) => {
  const el = (e.target as HTMLElement).closest<HTMLElement>(".sr-item");
  if (el) activate(Number(el.dataset.i), e.shiftKey);
});
document.addEventListener("pointerdown", (e) => {
  if (!searchResults.hidden && !(e.target as HTMLElement).closest(".search")) {
    searchResults.hidden = true;
    searchInput.setAttribute("aria-expanded", "false");
  }
});

// ---------------------------------------------------------------------------- diagnostics

const diagDialog = $<HTMLDialogElement>("#diag-dialog");
const diagBtn = $<HTMLButtonElement>("#diag-btn");
let lastDiag: Diagnostics | null = null;

async function refreshDiagnostics(): Promise<Diagnostics | null> {
  try {
    lastDiag = await api.diagnostics();
  } catch (e) {
    toast(`Diagnostics failed: ${e}`, "error");
    return null;
  }
  const n = lastDiag.anomalies.length + lastDiag.log.length;
  diagBtn.textContent = `Diagnostics (${n})`;
  diagBtn.classList.toggle("has-issues", n > 0);
  return lastDiag;
}

const kv = (obj: Record<string, unknown>) =>
  `<dl class="kv">${Object.entries(obj)
    .map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(typeof v === "object" && v !== null ? JSON.stringify(v) : v)}</dd>`)
    .join("")}</dl>`;

function renderDiagnostics(d: Diagnostics) {
  const cols = d.anomalies.length ? Object.keys(d.anomalies[0]) : [];
  const anomalies = d.anomalies.length
    ? `<div class="diag-table-wrap"><table class="diag-table"><thead><tr>${cols.map((c) => `<th scope="col">${esc(c)}</th>`).join("")}</tr></thead><tbody>${d.anomalies
        .map((a) => `<tr>${cols.map((c) => `<td>${esc(a[c])}</td>`).join("")}</tr>`)
        .join("")}</tbody></table></div>`
    : `<p class="muted">No quarantine anomalies.</p>`;
  const log = d.log.length
    ? `<ul class="diag-log">${d.log
        .slice()
        .reverse()
        .map((l) => `<li><time>${esc(l.at.slice(11, 19))}</time> <b>${esc(l.source)}</b> ${esc(l.message)}</li>`)
        .join("")}</ul>`
    : `<p class="muted">No runtime errors.</p>`;
  const e = d.engine;
  $("#diag-body").innerHTML = `
    <section><h3>Audio engine</h3>${kv({
      mode: e.mode,
      device: e.device,
      container: e.container,
      source: e.sample_rate ? `${codecLabel(e.codec)} ${e.bit_depth}-bit / ${fmtRate(e.sample_rate)}` : "—",
      dac_locked: e.dac_locked,
      note: e.note ?? "—",
    })}</section>
    <section><h3>music-core</h3>${kv({
      reachable: d.core.reachable,
      events_ws: d.core.ws_connected,
      last_sync_at: d.core.last_sync_at ?? "—",
      last_error: d.core.last_error ?? "—",
    })}</section>
    <section><h3>Catalog</h3>${kv(d.catalog)}</section>
    <section><h3>Telemetry</h3>${kv(d.telemetry)}</section>
    <section><h3>Quarantine anomalies <span class="muted">(${d.anomalies.length})</span></h3>${anomalies}</section>
    <section><h3>Runtime log <span class="muted">(${d.log.length})</span></h3>${log}</section>
    ${IS_TAURI ? "" : `<p class="muted">Browser preview — data is synthetic and transport is simulated.</p>`}`;
}

diagBtn.addEventListener("click", async () => {
  if (lastDiag) renderDiagnostics(lastDiag);
  diagDialog.showModal();
  const d = await refreshDiagnostics();
  if (d) renderDiagnostics(d);
});
$("#diag-close").addEventListener("click", () => diagDialog.close());
// Fallback light-dismiss for engines without `closedby` support.
diagDialog.addEventListener("click", (e) => {
  if (e.target === diagDialog) diagDialog.close();
});

// ---------------------------------------------------------------------------- mini spectrum

const bars = [...document.querySelectorAll<HTMLElement>("#mini-spectrum span")];
let lastBands = "";
function spectrumFrame() {
  const b = store.spectrum;
  const key = b.map((v) => (v * 64) | 0).join(",");
  if (key !== lastBands) {
    lastBands = key;
    for (let i = 0; i < bars.length; i++) bars[i].style.transform = `scaleY(${Math.max(0.06, b[i] ?? 0)})`;
  }
  requestAnimationFrame(spectrumFrame);
}
requestAnimationFrame(spectrumFrame);

// ---------------------------------------------------------------------------- player bar

const btnPlay = $<HTMLButtonElement>("#btn-play");
const scrubber = $("#scrubber");
const scrubFill = $(".scrub-fill", scrubber);
const scrubKnob = $(".scrub-knob", scrubber);
const scrubHover = $(".scrub-hover", scrubber);
const scrubTip = $(".scrub-tip", scrubber);
const pitch = $<HTMLInputElement>("#pitch");
const pitchOut = $<HTMLOutputElement>("#pitch-out");
const dacSwitch = $<HTMLButtonElement>("#dac-switch");
const volume = $("#volume");
const volFill = $("#vol-fill");
const npCover = $<HTMLCanvasElement>("#pb-cover");

let dragging = false;
let dragMs = 0;
let currentVolume = 0.8;

$("#btn-prev").addEventListener("click", () => void prev());
$("#btn-next").addEventListener("click", () => void next());
btnPlay.addEventListener("click", () => void togglePlay());
$("#btn-surprise").addEventListener("click", () => void surpriseMe());
$("#btn-up").addEventListener("click", () => void rate("up"));
$("#btn-down").addEventListener("click", () => void rate("down"));
$("#btn-more").addEventListener("click", (e) => library.openMenuForNowPlaying(e.currentTarget as HTMLElement));
$("#pb-np").addEventListener("click", () => {
  if (store.blind) void revealOmakase();
  else if (store.nowPlayingId != null) {
    selectTab(tabs[0]);
    library.revealTrack(store.nowPlayingId);
  }
});

function renderTransport() {
  const playing = !!store.status?.playing;
  btnPlay.innerHTML = playing ? icons.pause : icons.play;
  btnPlay.setAttribute("aria-label", playing ? "Pause" : "Play");
}

function renderPosition() {
  const dur = store.durationMs ?? 0;
  const pos = dragging ? dragMs : store.positionMs;
  const f = dur > 0 ? Math.min(1, pos / dur) : 0;
  scrubFill.style.transform = `scaleX(${f})`;
  scrubKnob.style.left = `${f * 100}%`;
  $("#t-elapsed").textContent = fmtTime(pos);
  $("#t-total").textContent = fmtTime(dur || null);
  scrubber.setAttribute("aria-valuemax", String(Math.round(dur / 1000)));
  scrubber.setAttribute("aria-valuenow", String(Math.round(pos / 1000)));
  scrubber.setAttribute("aria-valuetext", `${fmtTime(pos)} of ${fmtTime(dur)}`);
}

function renderNowPlaying() {
  const t = store.nowPlaying;
  const title = $("#pb-title");
  const sub = $("#pb-sub");
  const up = $("#btn-up");
  const down = $("#btn-down");
  const blind = store.blind;
  void drawCover(npCover, t, blind);
  if (!t) {
    title.textContent = "Nothing playing";
    sub.textContent = "Double-click a track or press Surprise me";
  } else if (blind) {
    title.textContent = "Blind Omakase";
    sub.textContent = "Listen first — click to reveal, then rate";
  } else {
    title.textContent = t.title;
    sub.textContent = [t.artist, t.album, t.year].filter(Boolean).join(" · ");
  }
  const rs = store.radio;
  if (store.status?.mode === "32f DJ" && rs?.active) {
    if (rs.crossfader > 0.15 && rs.crossfader < 0.85 && rs.deck_a.track_id && rs.deck_b.track_id) {
      title.textContent = `${rs.deck_a.title} → ${rs.deck_b.title}`;
      const pctB = Math.round(rs.crossfader * 100);
      sub.textContent = `Blending ${100 - pctB}% A / ${pctB}% B · ${rs.deck_b.effective_bpm.toFixed(1)} BPM · DJ Mode`;
    }
  }
  $("#pb-np").setAttribute("aria-label", blind ? "Reveal Omakase track" : t ? `Now playing: ${t.title} by ${t.artist}` : "Nothing playing");
  const isUp = t?.rating === 5;
  const isDown = t?.rating === 0.5;
  up.setAttribute("aria-pressed", String(isUp));
  down.setAttribute("aria-pressed", String(isDown));
  up.innerHTML = isUp ? icons.thumbUp : icons.thumbUpOutline;
  down.innerHTML = isDown ? icons.thumbDown : icons.thumbDownOutline;
  (up as HTMLButtonElement).disabled = !t || blind;
  (down as HTMLButtonElement).disabled = !t || blind;
  ($("#btn-more") as HTMLButtonElement).disabled = !t || blind;
  document.title = t && !blind ? `${t.title} — ${t.artist} · music-deck` : "music-deck";
}

function renderFormat() {
  const s = store.status;
  const t = store.nowPlaying;
  $("#fmt-codec").textContent = s?.codec ? codecLabel(s.codec) : t ? codecLabel(t.codec, t.path) : "—";
  $("#fmt-rate").textContent = fmtRate(s?.sample_rate ?? t?.sample_rate);
  const mode = s?.mode ?? "Shared";
  const modeEl = $("#fmt-mode");
  modeEl.textContent = mode;
  modeEl.dataset.mode = mode;
  $("#fmt-badge").title = s
    ? [`Device: ${s.device ?? "—"}`, `Source: ${s.bit_depth ?? "?"}-bit / ${fmtRate(s.sample_rate)}`, `Container: ${s.container ?? "—"}`, s.note ?? ""]
        .filter(Boolean)
        .join("\n")
    : "";
  const locked = !!s?.dac_locked;
  dacSwitch.setAttribute("aria-checked", String(locked));
  $(".dac-lock", dacSwitch).innerHTML = locked ? icons.lock : icons.unlock;
  pitch.disabled = locked;
  if (s && document.activeElement !== pitch) {
    pitch.value = String(s.pitch);
    pitchOut.value = `${s.pitch > 0 ? "+" : ""}${s.pitch.toFixed(1)}%`;
  }
  if (s && document.activeElement !== volume) setVolumeUi(s.volume);
  volume.classList.toggle("bypassed", locked);
  volume.title = locked ? "Bit-perfect: volume is bypassed (set it on the DAC/amp)" : "Volume";
}

store.sub("status", () => {
  renderTransport();
  renderFormat();
});
store.sub("position", renderPosition);
store.sub("nowplaying", () => {
  renderNowPlaying();
  renderFormat();
  renderPosition();
});
store.sub("tracks-meta", renderNowPlaying);
// DJ Mode: radio://state arrives ~10 Hz; only repaint the now-playing block when the
// blend readout (or the deck pair) actually changes.
let lastBlendKey = "";
store.sub("radio", () => {
  const rs = store.radio;
  const blending = !!rs?.active && rs.crossfader > 0.15 && rs.crossfader < 0.85 && !!rs.deck_a.track_id && !!rs.deck_b.track_id;
  const key = blending ? `${rs!.deck_a.track_id}|${rs!.deck_b.track_id}|${Math.round(rs!.crossfader * 100)}|${rs!.deck_b.effective_bpm}` : "solo";
  if (key === lastBlendKey) return;
  lastBlendKey = key;
  renderNowPlaying();
});

// Scrubber: hover timestamp, click / drag to seek, arrow keys ±5 s.
const msAt = (clientX: number) => {
  const r = scrubber.getBoundingClientRect();
  const f = Math.min(1, Math.max(0, (clientX - r.left) / r.width));
  return { f, ms: f * (store.durationMs ?? 0) };
};
scrubber.addEventListener("pointermove", (e) => {
  const { f, ms } = msAt(e.clientX);
  scrubHover.style.transform = `scaleX(${f})`;
  scrubTip.hidden = !(store.durationMs && store.durationMs > 0);
  scrubTip.textContent = fmtTime(ms);
  const w = scrubber.clientWidth;
  scrubTip.style.left = `${Math.min(w - 28, Math.max(28, f * w))}px`;
  if (dragging) {
    dragMs = ms;
    renderPosition();
  }
});
scrubber.addEventListener("pointerleave", () => {
  if (!dragging) {
    scrubTip.hidden = true;
    scrubHover.style.transform = "scaleX(0)";
  }
});
scrubber.addEventListener("pointerdown", (e) => {
  if (!store.durationMs) return;
  dragging = true;
  scrubber.setPointerCapture(e.pointerId);
  scrubber.classList.add("dragging");
  dragMs = msAt(e.clientX).ms;
  renderPosition();
});
const endDrag = (e: PointerEvent) => {
  if (!dragging) return;
  dragging = false;
  scrubber.classList.remove("dragging");
  dragMs = msAt(e.clientX).ms;
  store.positionMs = dragMs;
  void api.seek(dragMs);
  renderPosition();
};
scrubber.addEventListener("pointerup", endDrag);
scrubber.addEventListener("pointercancel", () => {
  dragging = false;
  scrubber.classList.remove("dragging");
});
scrubber.addEventListener("keydown", (e) => {
  if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
  e.preventDefault();
  void api.seek(store.positionMs + (e.key === "ArrowRight" ? 5000 : -5000));
});

// Pitch (varispeed, DSP mode only).
let pitchRaf = 0;
pitch.addEventListener("input", () => {
  const v = Number(pitch.value);
  pitchOut.value = `${v > 0 ? "+" : ""}${v.toFixed(1)}%`;
  cancelAnimationFrame(pitchRaf);
  pitchRaf = requestAnimationFrame(() => void api.setPitch(v));
});
pitch.addEventListener("dblclick", () => {
  pitch.value = "0";
  pitchOut.value = "0.0%";
  void api.setPitch(0);
});

// DAC lock switch.
dacSwitch.addEventListener("click", () => {
  const locked = dacSwitch.getAttribute("aria-checked") !== "true";
  dacSwitch.setAttribute("aria-checked", String(locked));
  void api.setDacLock(locked).catch((e) => toast(String(e), "error"));
});

// Volume wedge.
function setVolumeUi(v: number) {
  currentVolume = Math.min(1, Math.max(0, v));
  const x = 1 + currentVolume * 62;
  const y = 19 - currentVolume * 18;
  volFill.setAttribute("points", `1,19 ${x.toFixed(1)},19 ${x.toFixed(1)},${y.toFixed(1)}`);
  volume.setAttribute("aria-valuenow", String(Math.round(currentVolume * 100)));
  volume.setAttribute("aria-valuetext", `${Math.round(currentVolume * 100)}%`);
}
function commitVolume(v: number) {
  setVolumeUi(v);
  void api.setVolume(currentVolume);
}
let volDrag = false;
const volAt = (x: number) => {
  const r = volume.getBoundingClientRect();
  return (x - r.left) / r.width;
};
volume.addEventListener("pointerdown", (e) => {
  volDrag = true;
  volume.setPointerCapture(e.pointerId);
  commitVolume(volAt(e.clientX));
});
volume.addEventListener("pointermove", (e) => volDrag && commitVolume(volAt(e.clientX)));
volume.addEventListener("pointerup", () => (volDrag = false));
volume.addEventListener("wheel", (e) => {
  e.preventDefault();
  commitVolume(currentVolume + (e.deltaY < 0 ? 0.05 : -0.05));
}, { passive: false });
volume.addEventListener("keydown", (e) => {
  const d = e.key === "ArrowRight" || e.key === "ArrowUp" ? 0.05 : e.key === "ArrowLeft" || e.key === "ArrowDown" ? -0.05 : 0;
  if (!d) return;
  e.preventDefault();
  commitVolume(currentVolume + d);
});

// ---------------------------------------------------------------------------- keyboard

document.addEventListener("keydown", (e) => {
  if (!e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey) {
    if (e.key === "F9") {
      e.preventDefault();
      dispatchMediaKey("previous");
      return;
    }
    if (e.key === "F10") {
      e.preventDefault();
      dispatchMediaKey("toggle");
      return;
    }
    if (e.key === "F11") {
      e.preventDefault();
      dispatchMediaKey("next");
      return;
    }
  }
  const target = e.target as HTMLElement;
  const typing = target.matches("input:not([type=range]), textarea, [contenteditable]");
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
    e.preventDefault();
    searchInput.focus();
    searchInput.select();
    if (searchInput.value.trim()) renderResults();
    return;
  }
  if (e.ctrlKey && (e.key === "1" || e.key === "2" || e.key === "3")) {
    e.preventDefault();
    selectTab(tabs[Number(e.key) - 1]);
    return;
  }
  if (typing) return;
  if (e.key === " " && !target.matches("button, [role=switch], [role=slider]")) {
    e.preventDefault();
    void togglePlay();
  } else if (e.ctrlKey && e.key === "ArrowRight") {
    e.preventDefault();
    void next();
  } else if (e.ctrlKey && e.key === "ArrowLeft") {
    e.preventDefault();
    void prev();
  }
});

// ---------------------------------------------------------------------------- boot

let reloadTimer = 0;
function scheduleLibraryReload(reason: string) {
  clearTimeout(reloadTimer);
  reloadTimer = window.setTimeout(async () => {
    try {
      await loadLibrary();
      toast(`Library refreshed (${reason})`);
    } catch (e) {
      toast(`Library reload failed: ${e}`, "error");
    }
  }, 1000);
}

store.sub("tracks", () => {
  $("#track-count").textContent = `${store.tracks.length.toLocaleString()} tracks`;
  buildHaystack();
});

async function boot() {
  initStoreEvents();
  on("core://sync", () => scheduleLibraryReload("music-core sync"));
  on("core://error", (e) => console.warn("music-core:", e));
  on("core://event", (ev) => {
    const kind = String((ev as { type?: string; event?: string })?.type ?? (ev as { event?: string })?.event ?? "");
    if (/catalog|sync|ingest|tracks?_(added|updated|removed)/i.test(kind)) scheduleLibraryReload(kind);
  });

  renderTransport();
  renderNowPlaying();
  renderFormat();
  renderPosition();
  try {
    await loadLibrary();
  } catch (e) {
    toast(`Catalog unavailable: ${e}`, "error");
  }
  try {
    store.status = await api.engineStatus();
    store.emit("status");
  } catch {
    /* engine status arrives via events */
  }
  void refreshDiagnostics();
  setInterval(() => void refreshDiagnostics(), 30_000);
}

void boot();
