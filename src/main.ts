// App shell: header (tabs · Ctrl+K unified search · diagnostics · mini spectrum),
// view host, and the bottom player bar. All audio is owned by the Rust engine.

import { api, on, type ResolvedShellOpen, type SearchHit, type Track } from "./api";
import { buildSearchIndex, prefersSoundSearch, searchLibrary, type AlbumHit, type ArtistHit, type SearchIndex } from "./browse";
import { explorerOrder } from "./playlistOps";
import { drawCover } from "./covers";
import { bindPointerScrub, escapeStack, isEditableTarget, uiPrefs } from "./dom";
import { icons } from "./icons";
import { formatChord, keymap } from "./keymap";
import {
  dispatchMediaKey,
  enqueueAfterCurrent,
  initStoreEvents,
  initSessionPersistence,
  loadSavedSession,
  installAvailableUpdate,
  loadAppConfig,
  loadLibrary,
  next,
  playFrom,
  prev,
  rate,
  reconnectDaemon,
  revealOmakase,
  seekAndPlay,
  seekTo,
  store,
  surpriseMe,
  togglePlay,
  refreshCoreHealth,
} from "./store";
import { toast, toastAction, triggerLastUndo } from "./toast";
import { codecLabel, fmtRate, fmtTime } from "./format";
import { GalaxyView } from "./views/GalaxyView";
import { LibraryView } from "./views/LibraryView";
import { OnboardingModal } from "./views/OnboardingModal";
import { RadioView } from "./views/RadioView";
import { SampleJarView } from "./views/SampleJarView";
import { ScoutView } from "./views/ScoutView";
import { SettingsController } from "./views/SettingsDialog";
import { mountTier2Gate } from "./views/Tier2Gate";
import { esc } from "./html";
import { isModeMismatch, mountModeMismatchNotice } from "./modeMismatch";

const $ = <T extends HTMLElement = HTMLElement>(sel: string, root: ParentNode = document) => root.querySelector<T>(sel)!;

// ---------------------------------------------------------------------------- markup

const app = $("#app");
app.innerHTML = `
<header class="topbar">
  <nav class="tabs" role="tablist" aria-label="Views">
    <button type="button" role="tab" class="tab" id="tab-library" aria-selected="true" aria-controls="view-library">Library</button>
    <button type="button" role="tab" class="tab" id="tab-galaxy" aria-selected="false" aria-controls="view-galaxy" tabindex="-1">3D Galaxy</button>
    <button type="button" role="tab" class="tab" id="tab-radio" aria-selected="false" aria-controls="view-radio" tabindex="-1">Auto DJ</button>
    <button type="button" role="tab" class="tab" id="tab-jar" aria-selected="false" aria-controls="view-jar" tabindex="-1">Sample Jar</button>
    <button type="button" role="tab" class="tab" id="tab-scout" aria-selected="false" aria-controls="view-scout" tabindex="-1">Scout</button>
  </nav>
  <div class="search" role="search">
    <span class="search-icon">${icons.search}</span>
    <input id="search-input" type="search" autocomplete="off" spellcheck="false"
      placeholder="Find an artist, album or track — or describe a sound…"
      role="combobox" aria-expanded="false" aria-controls="search-results" aria-autocomplete="list" aria-label="Unified search" />
    <kbd class="search-kbd">Ctrl K</kbd>
    <div id="search-results" class="search-results" role="listbox" aria-label="Search results" hidden></div>
  </div>
  <div class="topbar-right">
    <span class="track-count" id="track-count">— tracks</span>
    <button type="button" class="update-pill" id="update-pill" hidden title="Click to install update and relaunch"></button>
    <button type="button" class="daemon-pill" id="daemon-pill" data-state="connecting" title="music-core local engine status">
      <span class="daemon-dot" aria-hidden="true"></span><span id="daemon-label">Core…</span>
    </button>
    <button type="button" class="topbar-icon-btn" id="settings-btn" aria-label="Settings" title="Settings &amp; Diagnostics (Ctrl+,)">${icons.settings}<span class="settings-dot" id="settings-dot" hidden></span></button>
    <div class="mini-spectrum" id="mini-spectrum" aria-hidden="true">${"<span></span>".repeat(12)}</div>
  </div>
</header>

<main id="views">
  <div class="view" id="view-library" role="tabpanel" aria-labelledby="tab-library"></div>
  <div class="view" id="view-galaxy" role="tabpanel" aria-labelledby="tab-galaxy" hidden></div>
  <div class="view" id="view-radio" role="tabpanel" aria-labelledby="tab-radio" hidden></div>
  <div class="view" id="view-jar" role="tabpanel" aria-labelledby="tab-jar" hidden></div>
  <div class="view" id="view-scout" role="tabpanel" aria-labelledby="tab-scout" hidden></div>
</main>

<div class="stem-strip" id="stem-strip" hidden role="region" aria-label="4-Stem Micro-Mixer">
  <span class="stem-strip-tag">STEMS</span>
  <span class="stem-status-pill" id="stem-status-pill" hidden>Warming…</span>
  <div class="stem-faders" id="stem-faders">
    <div class="stem-ch" data-stem="0">
      <span class="stem-lbl">Vocals</span>
      <div class="stem-slider" role="slider" tabindex="0" aria-label="Vocals gain dB" aria-valuemin="-60" aria-valuemax="0" aria-valuenow="0" aria-valuetext="0.0 dB" title="Drag to attenuate · Double-click to reset to 0.0 dB">
        <div class="stem-track"><div class="stem-fill" style="width:100%"></div><div class="stem-thumb" style="left:100%"></div></div>
      </div>
      <span class="stem-val num-tabular">0.0 dB</span>
    </div>
    <div class="stem-ch" data-stem="1">
      <span class="stem-lbl">Drums</span>
      <div class="stem-slider" role="slider" tabindex="0" aria-label="Drums gain dB" aria-valuemin="-60" aria-valuemax="0" aria-valuenow="0" aria-valuetext="0.0 dB" title="Drag to attenuate · Double-click to reset to 0.0 dB">
        <div class="stem-track"><div class="stem-fill" style="width:100%"></div><div class="stem-thumb" style="left:100%"></div></div>
      </div>
      <span class="stem-val num-tabular">0.0 dB</span>
    </div>
    <div class="stem-ch" data-stem="2">
      <span class="stem-lbl">Bass</span>
      <div class="stem-slider" role="slider" tabindex="0" aria-label="Bass gain dB" aria-valuemin="-60" aria-valuemax="0" aria-valuenow="0" aria-valuetext="0.0 dB" title="Drag to attenuate · Double-click to reset to 0.0 dB">
        <div class="stem-track"><div class="stem-fill" style="width:100%"></div><div class="stem-thumb" style="left:100%"></div></div>
      </div>
      <span class="stem-val num-tabular">0.0 dB</span>
    </div>
    <div class="stem-ch" data-stem="3">
      <span class="stem-lbl">Other</span>
      <div class="stem-slider" role="slider" tabindex="0" aria-label="Other gain dB" aria-valuemin="-60" aria-valuemax="0" aria-valuenow="0" aria-valuetext="0.0 dB" title="Drag to attenuate · Double-click to reset to 0.0 dB">
        <div class="stem-track"><div class="stem-fill" style="width:100%"></div><div class="stem-thumb" style="left:100%"></div></div>
      </div>
      <span class="stem-val num-tabular">0.0 dB</span>
    </div>
  </div>
  <span class="stem-note" id="stem-note" hidden>Stems: Stereo Only</span>
  <div class="stem-strip-actions">
    <button type="button" class="stem-reset-btn" id="stem-reset" title="Reset all stems to 0.0 dB unity (Bit-Perfect)">0.0 dB</button>
    <button type="button" class="stem-close-btn" id="stem-close" aria-label="Close stem strip" title="Close stem strip (S / Esc)">×</button>
  </div>
</div>

<footer class="player" aria-label="Player">
  <div class="scrubber" id="scrubber" role="slider" tabindex="0" aria-label="Seek (Shift+drag to clip loop)" aria-valuemin="0" aria-valuemax="0" aria-valuenow="0" aria-valuetext="0:00">
    <canvas class="scrub-wave" id="scrub-wave" aria-hidden="true"></canvas>
    <div class="scrub-track"><div class="scrub-hover"></div><div class="scrub-fill"></div><div class="scrub-knob"></div></div>
    <div class="scrub-tip" hidden>0:00</div>
    <div class="scrub-clip-bar" id="scrub-clip-bar" hidden>
      <span class="scrub-clip-readout num-tabular" id="scrub-clip-readout">0:00–0:00 · 8b</span>
      <button type="button" class="scrub-clip-snap" id="clip-4b" data-bars="4" aria-pressed="false" title="Snap loop length to 4 bars">4b</button>
      <button type="button" class="scrub-clip-snap" id="clip-8b" data-bars="8" aria-pressed="true" title="Snap loop length to 8 bars">8b</button>
      <button type="button" class="scrub-clip-btn" id="clip-audition" title="Play from loop start">Play</button>
      <button type="button" class="scrub-clip-btn scrub-clip-send" id="clip-send" title="Send clipped loop to Sample Jar">Send to Sample Jar</button>
      <button type="button" class="scrub-clip-clear" id="clip-clear" aria-label="Clear loop selection" title="Clear (Esc)">×</button>
    </div>
  </div>

  <div class="pb-left">
    <button type="button" class="tbtn" id="btn-prev" aria-label="Previous" title="Previous (F9 / Ctrl+←)">${icons.prev}</button>
    <button type="button" class="tbtn tbtn-play" id="btn-play" aria-label="Play" title="Play / Pause (F10 / Space)">${icons.play}</button>
    <button type="button" class="tbtn" id="btn-next" aria-label="Next" title="Next (F11 / Ctrl+→)">${icons.next}</button>
    <button type="button" class="surprise" id="btn-surprise" aria-label="Surprise Me" title="Surprise Me (O)">${icons.sparkle}</button>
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
      <button type="button" class="ibtn" id="btn-up" aria-label="Like" title="Like" aria-pressed="false">${icons.thumbUp}</button>
      <button type="button" class="ibtn" id="btn-down" aria-label="Dislike" title="Dislike" aria-pressed="false">${icons.thumbDown}</button>
      <button type="button" class="ibtn" id="btn-clip-mode" aria-label="Loop Clip mode" title="Loop Clip mode (or Shift+drag waveform to clip 4/8 bars to Sample Jar)" aria-pressed="false"><svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 5V3h2M13 5V3h-2M3 11v2h2M13 11v2h-2M5.5 8h5"/></svg></button>
      <button type="button" class="ibtn" id="btn-more" aria-label="More actions" aria-haspopup="menu">${icons.more}</button>
    </div>
  </div>

  <div class="pb-right">
    <button type="button" class="topbar-icon-btn stem-toggle-btn" id="stem-btn" aria-label="Toggle 4-Stem Micro-Mixer" aria-pressed="false" title="Stems (S)"><svg class="icon" viewBox="0 0 16 16" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true"><path d="M4 2.5v11M8 2.5v11M12 2.5v11"/><circle cx="4" cy="5.5" r="1.4" fill="currentColor"/><circle cx="8" cy="10.5" r="1.4" fill="currentColor"/><circle cx="12" cy="6.5" r="1.4" fill="currentColor"/></svg><span class="stem-active-dot" id="stem-active-dot" hidden></span></button>
    <div class="fmt-badge" id="fmt-badge" title="">
      <span id="fmt-codec">—</span><span class="sep">|</span><span id="fmt-rate">—</span><span class="fmt-cue" id="fmt-cue" hidden>CUE</span><span class="sep">|</span><span id="fmt-mode">Shared</span>
    </div>
    <label class="pitch" title="Varispeed (double-click to reset)">
      <span class="pitch-label">Pitch</span>
      <input type="range" id="pitch" min="-16" max="8" step="0.1" value="0" aria-label="Pitch percent" />
      <output id="pitch-out" for="pitch">0.0%</output>
    </label>
    <div class="volume" id="volume" role="slider" tabindex="0" aria-label="Volume" aria-valuemin="0" aria-valuemax="100" aria-valuenow="80">
      <svg viewBox="0 0 64 20" width="64" height="20" aria-hidden="true">
        <polygon class="vol-bg" points="1,19 63,19 63,1"></polygon>
        <polygon class="vol-fill" id="vol-fill" points="1,19 50.6,19 50.6,4.2"></polygon>
      </svg>
    </div>
    <button type="button" class="topbar-icon-btn" id="drawer-btn" aria-label="Toggle Queue and Inspector drawer" aria-pressed="false" title="Queue &amp; Inspector (Ctrl+])">${icons.drawer}</button>
  </div>
</footer>
`;

// ---------------------------------------------------------------------------- views / tabs

const drawerBtn = $<HTMLButtonElement>("#drawer-btn");
const settingsBtn = $<HTMLButtonElement>("#settings-btn");
const settingsDot = $("#settings-dot");
const updatePill = $<HTMLButtonElement>("#update-pill");

function syncUpdatePill() {
  const u = store.updateInfo;
  if (!u?.update_available || !u.latest_version) {
    updatePill.hidden = true;
    return;
  }
  updatePill.hidden = false;
  updatePill.disabled = store.updateInstalling;
  if (store.updateInstalling) {
    const p = store.updateProgress;
    const pct = p?.total && p.total > 0 ? Math.min(100, Math.round((p.downloaded / p.total) * 100)) : null;
    updatePill.textContent = p?.stage === "installing" ? "Installing…" : pct != null ? `Updating ${pct}%…` : "Updating…";
  } else {
    updatePill.textContent = u.can_auto_install ? `Update v${u.latest_version}` : `v${u.latest_version} available`;
    updatePill.title = u.can_auto_install
      ? `Click to download & relaunch music-deck v${u.latest_version}`
      : `Open Settings → Diagnostics to view music-deck v${u.latest_version}`;
  }
}

updatePill.addEventListener("click", () => {
  const u = store.updateInfo;
  if (u?.update_available && u.can_auto_install) {
    void installAvailableUpdate();
  } else {
    void settings.open("diag", updatePill);
  }
});
store.sub("update", syncUpdatePill);

const syncDrawerBtn = (open: boolean) => {
  drawerBtn.setAttribute("aria-pressed", String(open));
  drawerBtn.classList.toggle("is-active", open);
};

const library = new LibraryView({
  onDrawerOpenChange: syncDrawerBtn,
  onShowInGalaxy: (trackId) => {
    selectTab(tabs[1]);
    galaxy.focusTrack(trackId);
  },
  onMoveToLibrary: (sources) => {
    void settings.openMoveWithSources(sources);
  },
});
library.mount($("#view-library"));
syncDrawerBtn(library.isDrawerOpen());

const galaxy = new GalaxyView();
galaxy.mount($("#view-galaxy"));
const radio = new RadioView();
radio.mount($("#view-radio"));
const sampleJar = new SampleJarView();
sampleJar.mount($("#view-jar"));
const scout = new ScoutView({
  onJumpToLibrary: (q) => {
    selectTab(tabs[0]);
    const inp = $<HTMLInputElement>("#search-input");
    inp.value = q;
    inp.focus();
    inp.dispatchEvent(new Event("input", { bubbles: true }));
  },
});
scout.mount($("#view-scout"));
store.sub("radio-seed", () => selectTab(tabs[2]));

const settings = new SettingsController(
  (issueCount) => {
    const hasUpdate = Boolean(store.updateInfo?.update_available);
    settingsDot.hidden = issueCount === 0 && !hasUpdate;
    settingsBtn.title =
      issueCount > 0
        ? `Settings & Diagnostics (${issueCount} notices) · ${formatChord(keymap.get("open_settings"))}`
        : hasUpdate
          ? `Update available (${store.updateInfo?.latest_version}) · Settings`
          : `Settings & Diagnostics (${formatChord(keymap.get("open_settings"))})`;
  },
  async (tracks) => {
    const ids = tracks.map((t) => t.id);
    try {
      const res = await library.appendToCurrentPlaylist(ids);
      return res && res.inserted > 0 ? `"${res.name}"` : null;
    } catch (e) {
      toast(`Failed to append moved tracks to playlist: ${e}`, "error");
      return null;
    }
  },
);

const onboarding = new OnboardingModal();

mountTier2Gate($("#view-galaxy"), {
  id: "galaxy",
  badge: "Optional AI Feature",
  title: "3D Sonic Galaxy",
  description:
    "Explore your entire library as a 120 FPS interactive 3D constellation clustered by sound, mood, and texture using local CLAP AI embeddings.",
  bullets: [
    "Hover any star to audition tracks instantly through your hardware DAC.",
    "Trace smooth sonic paths between any two songs across genres.",
    "Runs 100% locally via the optional music-core companion engine (CUDA, Apple Silicon, or CPU).",
  ],
  ctaLabel: "Enable AI Library Mapping…",
  onEnable: () => void settings.open("core", settingsBtn),
  onBackToLibrary: () => selectTab(tabs[0]),
});

mountTier2Gate($("#view-radio"), {
  id: "radio",
  badge: "Optional AI Feature",
  title: "DJ Mode (Autonomous 2-Deck Mix)",
  description:
    "Continuous tempo-matched, harmonic 2-deck mixing with automatic bass swaps, half-time tempo folding, and vocal-clash avoidance.",
  bullets: [
    "Uses local beatgrids, Camelot key analysis, and LUFS loudness from music-core.",
    "Zero cloud streaming — mixes directly from your own local audio files.",
  ],
  ctaLabel: "Enable AI Library Mapping…",
  onEnable: () => void settings.open("core", settingsBtn),
  onBackToLibrary: () => selectTab(tabs[0]),
});

mountTier2Gate($("#view-jar"), {
  id: "jar",
  badge: "Optional Studio Feature",
  title: "Sample Jar & Ableton Live Packs",
  description:
    "Scout 4- and 8-bar loops from your library, split them into clean stems locally, and export ready-to-drop Ableton Live 12 projects.",
  bullets: [
    "Requires the optional music-core AI engine for loop scouting and stem separation.",
    "Automatically detects Ableton Live 12 on Windows or macOS when installed.",
  ],
  ctaLabel: "Configure AI & Ableton…",
  onEnable: () => void settings.open("core", settingsBtn),
  onBackToLibrary: () => selectTab(tabs[0]),
});

drawerBtn.addEventListener("click", () => library.toggleDrawer());
settingsBtn.addEventListener("click", () => void settings.open(undefined, settingsBtn));

const tabs = [...document.querySelectorAll<HTMLButtonElement>(".tab")];
function selectTab(tab: HTMLButtonElement, persist = true) {
  for (const t of tabs) {
    const on = t === tab;
    t.setAttribute("aria-selected", String(on));
    t.tabIndex = on ? 0 : -1;
    $(`#${t.getAttribute("aria-controls")}`).hidden = !on;
  }
  drawerBtn.hidden = tab !== tabs[0];
  galaxy.setActive(tab === tabs[1]);
  if (tab === tabs[3]) sampleJar.onShow();
  if (tab === tabs[4]) scout.onShow();
  if (persist) {
    const idx = tabs.indexOf(tab);
    if (idx >= 0) uiPrefs.save({ activeTab: idx });
  }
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
let searchIndex: SearchIndex | null = null;
let semanticTimer = 0;
let semanticSeq = 0;
let artistHits: ArtistHit[] = [];
let albumHits: AlbumHit[] = [];
let localHits: Track[] = [];
/** The query reads as a description ("dusty jazz loops"): Sounds Similar is listed first. */
let soundFirst = false;
/** The user moved the highlight with the arrows; late semantic results must not move it. */
let userMovedHighlight = false;
let semanticHits: { t: Track; score: number | null }[] = [];
let semanticState: "idle" | "loading" | "retrying" | "error" = "idle";
let activeIdx = -1;
let searchReturnFocus: HTMLElement | null = null;

/** One row of the dropdown, in display order: artists, albums, tracks, then sounds-similar tracks. */
type SearchEntry = { kind: "artist"; hit: ArtistHit } | { kind: "album"; hit: AlbumHit } | { kind: "track"; t: Track };

function rebuildSearchIndex() {
  searchIndex = buildSearchIndex(store.tracks);
}

function resultEntries(): SearchEntry[] {
  const names: SearchEntry[] = [
    ...artistHits.map((hit) => ({ kind: "artist" as const, hit })),
    ...albumHits.map((hit) => ({ kind: "album" as const, hit })),
  ];
  const local = localHits.map((t) => ({ kind: "track" as const, t }));
  const similar = semanticHits.map((s) => ({ kind: "track" as const, t: s.t }));
  return soundFirst ? [...similar, ...names, ...local] : [...names, ...local, ...similar];
}

/** Track rows in the order they are shown (and queued on Enter). */
function resultTracks(): Track[] {
  const similar = semanticHits.map((s) => s.t);
  return soundFirst ? [...similar, ...localHits] : [...localHits, ...similar];
}

function renderResults() {
  const q = searchInput.value.trim();
  if (!q) {
    searchResults.hidden = true;
    searchInput.setAttribute("aria-expanded", "false");
    escapeStack.remove("search-results");
    return;
  }
  let i = 0;
  const item = (title: string, sub: string, extra: string, cls = "") => {
    const id = `sr-${i}`;
    const html = `<div class="sr-item${cls}${i === activeIdx ? " active" : ""}" role="option" id="${id}" data-i="${i}" aria-selected="${i === activeIdx}">
      <span class="sr-title">${esc(title)}</span>
      <span class="sr-sub">${esc(sub)}</span>
      <span class="sr-extra">${extra}</span></div>`;
    i++;
    return html;
  };
  const row = (t: Track, extra = "") => {
    const blind = t.id === store.nowPlayingId && store.blind;
    return item(
      blind ? "▒▒▒▒▒▒" : t.title,
      blind ? "Surprise Me" : [t.artist, t.album, t.year].filter(Boolean).join(" · "),
      extra,
    );
  };
  const plural = (n: number, w: string) => `${n.toLocaleString()} ${w}${n === 1 ? "" : "s"}`;
  // Render order must match resultEntries(): row ids (sr-N) are handed out as sections render.
  const sections: (() => string)[] = [];
  const names = () => {
    let html = "";
    if (artistHits.length) {
      html += `<div class="sr-section">Artists <span class="sr-count">${artistHits.length}</span></div>`;
      html += artistHits.map((a) => item(a.label, `${plural(a.albums, "album")} · ${plural(a.tracks, "track")}`, "browse", " sr-artist")).join("");
    }
    if (albumHits.length) {
      html += `<div class="sr-section">Albums <span class="sr-count">${albumHits.length}</span></div>`;
      html += albumHits
        .map((a) => item(a.label, [a.artist, a.year].filter(Boolean).join(" · "), plural(a.tracks, "track"), " sr-album"))
        .join("");
    }
    html += `<div class="sr-section">Tracks <span class="sr-count">${localHits.length}</span></div>`;
    html += localHits.length ? localHits.map((t) => row(t, fmtTime(t.duration_ms))).join("") : `<div class="sr-empty">No matching tracks</div>`;
    return html;
  };
  const similar = () => {
    let html = "";
    html += `<div class="sr-section">${soundFirst ? "Sounds Like Your Description" : "Sounds Similar"} ${
      semanticState === "loading"
        ? '<span class="sr-count">searching…</span>'
        : semanticState === "retrying"
          ? '<span class="sr-count">reconnecting…</span>'
          : `<span class="sr-count">${semanticHits.length}</span>`
    }</div>`;
    if (semanticState === "error") html += `<div class="sr-empty">music-core semantic search unavailable</div>`;
    else if (semanticHits.length) html += semanticHits.map((s) => row(s.t, s.score != null ? s.score.toFixed(3) : "")).join("");
    else if (semanticState !== "loading" && semanticState !== "retrying") html += `<div class="sr-empty">Type 3+ characters for semantic matches</div>`;
    return html;
  };
  if (soundFirst) sections.push(similar, names);
  else sections.push(names, similar);
  let html = sections.map((f) => f()).join("");
  html += `<div class="sr-foot"><kbd>Enter</kbd> play track · show artist/album in browser · <kbd>Shift</kbd>+<kbd>Enter</kbd> reveal track · <kbd>Esc</kbd> close</div>`;
  searchResults.innerHTML = html;
  searchResults.hidden = false;
  searchInput.setAttribute("aria-expanded", "true");
  escapeStack.push("search-results", () => closeSearch(), searchReturnFocus ?? searchInput);
  if (activeIdx >= 0) searchInput.setAttribute("aria-activedescendant", `sr-${activeIdx}`);
  else searchInput.removeAttribute("aria-activedescendant");
}

function applySemanticHits(hits: SearchHit[]) {
  const seen = new Set(localHits.map((t) => t.id));
  semanticHits = hits
    .map((h) => ({ t: store.byId.get(h.track_id)!, score: h.score }))
    .filter((h) => h.t && !seen.has(h.t.id))
    .slice(0, 25);
  semanticState = "idle";
}

function runSearch() {
  const q = searchInput.value.trim();
  if (!searchIndex) rebuildSearchIndex();
  const res = searchLibrary(searchIndex!, q);
  artistHits = res.artists;
  albumHits = res.albums;
  localHits = res.tracks;
  soundFirst = prefersSoundSearch(q, res);
  userMovedHighlight = false;
  activeIdx = resultEntries().length ? 0 : -1;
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
        applySemanticHits(hits);
      } catch {
        if (seq !== semanticSeq) return;
        // Auto-retry once via daemon reconnect when music-core is cold-starting or disconnected.
        semanticState = "retrying";
        renderResults();
        const recovered = await reconnectDaemon();
        if (seq !== semanticSeq) return;
        if (recovered) {
          try {
            const hits: SearchHit[] = await api.semanticSearch(q, 40);
            if (seq !== semanticSeq) return;
            applySemanticHits(hits);
          } catch {
            if (seq !== semanticSeq) return;
            semanticState = "error";
          }
        } else {
          semanticState = "error";
        }
      }
      // Sound-first: semantic rows were just prepended, so point the highlight at the best one.
      if (soundFirst && !userMovedHighlight) {
        // Semantic rows were prepended above everything: highlight the best one.
        activeIdx = resultEntries().length ? 0 : -1;
      } else if (soundFirst && activeIdx >= 0) {
        activeIdx += semanticHits.length; // keep the row the user chose under the highlight
      } else if (activeIdx < 0 && resultEntries().length) {
        activeIdx = 0;
      }
      renderResults();
    }, 220);
  }
  renderResults();
  if (tabs[1].getAttribute("aria-selected") === "true") {
    galaxy.setSearchMatches(resultTracks().map((t) => t.id), q);
  }
}

function activate(i: number, reveal: boolean) {
  const entry = resultEntries()[i];
  if (!entry) return;
  closeSearch();
  if (entry.kind !== "track") {
    // Artist / album: show it in the Library browser; an open playlist stays on screen.
    selectTab(tabs[0]);
    if (entry.kind === "artist") library.browseTo("artist", entry.hit.key);
    else library.browseTo("album", entry.hit.artistKey, entry.hit.key);
    return;
  }
  const t = entry.t;
  if (reveal) {
    if (tabs[1].getAttribute("aria-selected") === "true") {
      galaxy.focusTrack(t.id, true);
    } else {
      selectTab(tabs[0]);
      library.revealTrack(t.id);
    }
  } else {
    const tracks = resultTracks();
    void playFrom(tracks.map((x) => x.id), Math.max(0, tracks.findIndex((x) => x.id === t.id)));
  }
}

function focusSearch(trigger?: HTMLElement | null) {
  const prevFocus = trigger ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
  if (prevFocus && prevFocus !== searchInput) searchReturnFocus = prevFocus;
  searchInput.focus();
  searchInput.select();
  if (searchInput.value.trim()) renderResults();
}

function closeSearch() {
  escapeStack.remove("search-results");
  searchResults.hidden = true;
  searchInput.setAttribute("aria-expanded", "false");
  searchInput.blur();
}

searchInput.addEventListener("input", runSearch);
searchInput.addEventListener("focus", (e) => {
  if (e.relatedTarget instanceof HTMLElement && e.relatedTarget !== searchInput) {
    searchReturnFocus = e.relatedTarget;
  }
  if (searchInput.value.trim()) renderResults();
});
searchInput.addEventListener("keydown", (e) => {
  const n = resultEntries().length;
  if (e.key === "ArrowDown" && n) {
    activeIdx = (activeIdx + 1) % n;
    userMovedHighlight = true;
  } else if (e.key === "ArrowUp" && n) {
    activeIdx = (activeIdx - 1 + n) % n;
    userMovedHighlight = true;
  }
  else if (e.key === "Enter") return activate(activeIdx, e.shiftKey);
  else if (e.key === "Escape") {
    // Only reached when search-results is already hidden (otherwise escapeStack handles it).
    if (searchInput.value) searchInput.value = "";
    const restore = searchReturnFocus;
    closeSearch();
    if (restore && restore.isConnected) restore.focus({ preventScroll: true });
    return;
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
    escapeStack.remove("search-results");
    searchResults.hidden = true;
    searchInput.setAttribute("aria-expanded", "false");
  }
});

// ---------------------------------------------------------------------------- daemon status pill

const daemonPill = $<HTMLButtonElement>("#daemon-pill");
const daemonLabel = $("#daemon-label");

function isMoveActive(mp: typeof store.moveProgress): boolean {
  return Boolean(
    mp && (mp.phase === "planning" || mp.phase === "moving" || mp.phase === "pruning" || mp.phase === "undoing"),
  );
}

function renderDaemonPill() {
  const mp = store.moveProgress;
  if (isMoveActive(mp) && mp) {
    const pct =
      mp.bytes_total > 0
        ? Math.min(100, Math.round((mp.bytes_done / mp.bytes_total) * 100))
        : mp.total > 0
          ? Math.min(100, Math.round((mp.current / mp.total) * 100))
          : 0;
    daemonPill.dataset.state = "connecting";
    daemonPill.disabled = false;
    if (mp.phase === "planning") {
      daemonLabel.textContent = "Planning move…";
    } else if (mp.phase === "pruning") {
      daemonLabel.textContent = "Cleaning folders…";
    } else if (mp.phase === "undoing") {
      daemonLabel.textContent = mp.total > 0 ? `Undoing ${mp.current}/${mp.total} · ${pct}%` : "Undoing…";
    } else {
      daemonLabel.textContent = mp.total > 0 ? `Moving ${mp.current}/${mp.total} · ${pct}%` : "Moving…";
    }
    daemonPill.title = `${mp.message} — click to view progress`;
    return;
  }

  if (store.isStandalone) {
    const sp = store.scanProgress;
    if (sp && (sp.phase === "scanning" || sp.phase === "covers")) {
      daemonPill.dataset.state = "connecting";
      daemonPill.disabled = false;
      daemonLabel.textContent =
        sp.phase === "covers"
          ? `Covers ${sp.scanned}/${sp.total}`
          : sp.total > 0
            ? `Scanning ${sp.scanned}/${sp.total}`
            : "Scanning…";
      daemonPill.title = `${sp.message} — click to open Library settings`;
      return;
    }
    daemonPill.dataset.state = "local";
    daemonPill.disabled = false;
    daemonLabel.textContent = "Local Library";
    daemonPill.title = "Standalone mode (read-only music folders) — click to manage folders or enable AI";
    return;
  }

  const d = store.daemon;
  const sync = store.coreSync;
  if (d.status === "online" && sync && (sync.state === "scanning" || sync.state === "projecting")) {
    daemonPill.dataset.state = "connecting";
    daemonPill.disabled = false;
    if (sync.state === "projecting") {
      daemonLabel.textContent =
        sync.delta_files > 0 ? `Indexing ${sync.delta_files.toLocaleString()} new…` : "Indexing…";
    } else {
      daemonLabel.textContent =
        sync.files_scanned > 0 ? `Scanning ${sync.files_scanned.toLocaleString()}…` : "Scanning…";
    }
    daemonPill.title = `music-core ${sync.state} (${sync.files_scanned.toLocaleString()} scanned, ${sync.delta_files.toLocaleString()} new/changed)`;
    return;
  }
  daemonPill.dataset.state = d.status;
  if (d.status === "online") {
    daemonPill.disabled = false;
    daemonLabel.textContent = d.wsConnected ? "Core" : "Core (HTTP)";
    daemonPill.title = `music-core online${d.lastSyncAt ? ` · synced ${d.lastSyncAt.slice(11, 19)}` : ""} — click to sync`;
    if (semanticState === "error" && !searchResults.hidden && searchInput.value.trim().length >= 3) {
      runSearch();
    }
  } else if (d.status === "connecting") {
    daemonPill.disabled = true;
    daemonLabel.textContent = d.attempt > 1 ? `Core… (${d.attempt})` : "Core…";
    daemonPill.title = "Connecting to music-core…";
  } else {
    daemonPill.disabled = false;
    daemonLabel.textContent = "Core offline";
    daemonPill.title = `${d.lastError ?? "music-core unreachable"} — click to reconnect`;
  }
}

daemonPill.addEventListener("click", () => {
  if (isMoveActive(store.moveProgress) || store.isStandalone) {
    void settings.open("library", daemonPill);
  } else {
    void reconnectDaemon();
  }
});
store.sub("daemon", renderDaemonPill);
store.sub("core-health", renderDaemonPill);
store.sub("config", renderDaemonPill);
store.sub("scan", renderDaemonPill);
store.sub("move-progress", renderDaemonPill);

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
const scrubWave = $<HTMLCanvasElement>("#scrub-wave");
const scrubFill = $(".scrub-fill", scrubber);
const scrubKnob = $(".scrub-knob", scrubber);
const scrubHover = $(".scrub-hover", scrubber);
const scrubTip = $(".scrub-tip", scrubber);
const scrubClipBar = $("#scrub-clip-bar");
const scrubClipReadout = $("#scrub-clip-readout");
const btnClipMode = $<HTMLButtonElement>("#btn-clip-mode");
const clip4bBtn = $<HTMLButtonElement>("#clip-4b");
const clip8bBtn = $<HTMLButtonElement>("#clip-8b");
const clipAuditionBtn = $<HTMLButtonElement>("#clip-audition");
const clipSendBtn = $<HTMLButtonElement>("#clip-send");
const clipClearBtn = $<HTMLButtonElement>("#clip-clear");
const pitch = $<HTMLInputElement>("#pitch");
const pitchOut = $<HTMLOutputElement>("#pitch-out");
const volume = $("#volume");
const volFill = $("#vol-fill");
const npCover = $<HTMLCanvasElement>("#pb-cover");

let dragging = false;
let dragMs = 0;
let hoverFrac = -1;
let currentVolume = 0.8;

// GPU-composited waveform scrubber backed by `tracks.waveform_peaks` (512 interleaved (min_i8, max_i8) pairs).
const waveCache = new Map<string, Int8Array | null>();
let activeWaveTrackId: string | null = null;
let activeWavePeaks: Int8Array | null = null;
let waveSeq = 0;
let waveRaf = 0;

function drawWaveform() {
  waveRaf = 0;
  const peaks = activeWavePeaks;
  const hasWave = !!peaks && peaks.length >= 4;
  scrubber.classList.toggle("has-wave", hasWave);
  if (!hasWave || !peaks) return;

  const dpr = window.devicePixelRatio || 1;
  const cssW = scrubWave.clientWidth;
  const cssH = scrubWave.clientHeight;
  if (cssW <= 0 || cssH <= 0) return;
  const w = Math.max(1, Math.round(cssW * dpr));
  const h = Math.max(1, Math.round(cssH * dpr));
  if (scrubWave.width !== w || scrubWave.height !== h) {
    scrubWave.width = w;
    scrubWave.height = h;
  }
  const ctx = scrubWave.getContext("2d");
  if (!ctx) return;

  ctx.clearRect(0, 0, w, h);
  const dur = store.durationMs ?? 0;
  const pos = dragging ? dragMs : store.positionMs;
  const playF = dur > 0 ? Math.min(1, Math.max(0, pos / dur)) : 0;
  const playX = playF * w;
  const hoverX = hoverFrac >= 0 ? hoverFrac * w : -1;

  const nBins = peaks.length >> 1;
  const midY = h * 0.5;
  const halfH = Math.max(1, (h - 2 * dpr) * 0.5);
  const barW = w / nBins;
  const drawW = Math.max(dpr, barW - (barW >= 2.5 * dpr ? 0.6 * dpr : 0));

  const grad = ctx.createLinearGradient(0, 0, w, 0);
  grad.addColorStop(0, "#ff0033");
  grad.addColorStop(1, "#ff2a6d");

  // Subtle center baseline so quiet passages remain scannable.
  ctx.fillStyle = "rgba(255, 255, 255, 0.10)";
  ctx.fillRect(0, Math.round(midY - 0.5 * dpr), w, Math.max(1, Math.round(dpr)));

  for (let i = 0; i < nBins; i++) {
    const mn = peaks[i * 2] / 127;
    const mx = peaks[i * 2 + 1] / 127;
    const top = midY - Math.max(0.04, mx) * halfH;
    const bot = midY - Math.min(-0.04, mn) * halfH;
    const barH = Math.max(dpr, bot - top);
    const x = i * barW;
    const cx = x + barW * 0.5;
    if (cx <= playX) {
      ctx.fillStyle = grad;
    } else if (hoverX >= 0 && cx <= hoverX) {
      ctx.fillStyle = "rgba(255, 255, 255, 0.34)";
    } else {
      ctx.fillStyle = "rgba(255, 255, 255, 0.16)";
    }
    ctx.fillRect(x, top, drawW, barH);
  }

  // Highlight active or in-progress waveform loop-clip region.
  const activeRegion = clipDragging ? clipDraft : clipSelection;
  if (activeRegion && activeRegion.trackId === store.nowPlayingId && dur > 0) {
    const x0 = Math.max(0, Math.min(w, (activeRegion.startMs / dur) * w));
    const x1 = Math.max(x0 + 2 * dpr, Math.min(w, (activeRegion.endMs / dur) * w));
    ctx.fillStyle = "rgba(255, 42, 109, 0.24)";
    ctx.fillRect(x0, 0, x1 - x0, h);
    ctx.fillStyle = "#ff2a6d";
    ctx.fillRect(Math.round(x0), 0, Math.max(1, Math.round(1.5 * dpr)), h);
    ctx.fillRect(Math.round(x1 - 1.5 * dpr), 0, Math.max(1, Math.round(1.5 * dpr)), h);
  }
}

function scheduleWaveformDraw() {
  if (!waveRaf) waveRaf = requestAnimationFrame(drawWaveform);
}

async function loadActiveWaveform(trackId: string | null) {
  if (trackId === activeWaveTrackId) return;
  activeWaveTrackId = trackId;
  const seq = ++waveSeq;
  if (!trackId) {
    activeWavePeaks = null;
    scheduleWaveformDraw();
    return;
  }
  if (waveCache.has(trackId)) {
    activeWavePeaks = waveCache.get(trackId) ?? null;
    scheduleWaveformDraw();
    return;
  }
  activeWavePeaks = null;
  scheduleWaveformDraw();
  try {
    const buf = await api.loadWaveformPeaks(trackId);
    if (seq !== waveSeq) return;
    const arr = buf.byteLength >= 4 ? new Int8Array(buf) : null;
    if (waveCache.size >= 64) {
      const oldest = waveCache.keys().next().value;
      if (oldest !== undefined) waveCache.delete(oldest);
    }
    waveCache.set(trackId, arr);
    activeWavePeaks = arr;
  } catch {
    if (seq !== waveSeq) return;
    activeWavePeaks = null;
  }
  scheduleWaveformDraw();
}

new ResizeObserver(() => scheduleWaveformDraw()).observe(scrubWave);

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
  scheduleWaveformDraw();
}

function renderNowPlaying() {
  const t = store.nowPlaying;
  const title = $("#pb-title");
  const sub = $("#pb-sub");
  const up = $("#btn-up");
  const down = $("#btn-down");
  const blind = store.blind;
  void drawCover(npCover, t, blind);
  const eph = !t && store.ephemeralTrack && store.ephemeralTrack.id === store.nowPlayingId ? store.ephemeralTrack : null;
  if (!t && !eph) {
    title.textContent = "Nothing playing";
    sub.textContent = "Double-click a track or press Surprise me";
  } else if (eph) {
    title.textContent = eph.title;
    sub.textContent = [eph.artist, eph.album].filter(Boolean).join(" · ");
  } else if (blind) {
    title.textContent = "Surprise Me";
    sub.textContent = "Listen first — click to reveal, then rate";
  } else if (t) {
    title.textContent = t.title;
    sub.textContent = [t.artist, t.album, t.year].filter(Boolean).join(" · ");
  }
  const rs = store.radio;
  if (store.status?.mode === "32f DJ" && rs?.active) {
    if (rs.crossfader > 0.15 && rs.crossfader < 0.85 && rs.deck_a.track_id && rs.deck_b.track_id) {
      title.textContent = `${rs.deck_a.title} → ${rs.deck_b.title}`;
      const pctB = Math.round(rs.crossfader * 100);
      sub.textContent = `Blending ${100 - pctB}% A / ${pctB}% B · ${rs.deck_b.effective_bpm.toFixed(1)} BPM · Auto DJ`;
    }
  }
  $("#pb-np").setAttribute("aria-label", blind ? "Reveal Surprise Me track" : t ? `Now playing: ${t.title} by ${t.artist}` : "Nothing playing");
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
  const bits = s?.bit_depth ?? t?.bit_depth;
  const hz = s?.sample_rate ?? t?.sample_rate;
  const rateKhz = hz ? (Number.isInteger(hz / 1000) ? String(hz / 1000) : (hz / 1000).toFixed(1)) : null;
  $("#fmt-rate").textContent = bits && rateKhz ? `${bits}/${rateKhz}` : rateKhz ? `${rateKhz} kHz` : "—";
  const isCue = t != null && (t.cue_start_sample != null || t.cue_end_sample != null);
  $("#fmt-cue").hidden = !isCue;
  const mode = s?.mode ?? "Shared";
  const modeEl = $("#fmt-mode");
  modeEl.textContent = mode;
  modeEl.dataset.mode = mode;
  $("#fmt-badge").title = s
    ? [
        `Device: ${s.device ?? "—"}`,
        `Source: ${bits ?? "?"}-bit / ${fmtRate(hz)}${isCue ? " (CUE slice)" : ""}`,
        `Container: ${s.container ?? "—"}`,
        s.note ?? "",
      ]
        .filter(Boolean)
        .join("\n")
    : "";
  const locked = !!s?.dac_locked;
  const djActive = mode === "32f DJ";
  pitch.disabled = locked || djActive;
  pitch.title = djActive ? "Use Deck A/B ultra-pitch sliders in Auto DJ" : "";
  if (s && document.activeElement !== pitch) {
    pitch.value = String(s.pitch);
    pitchOut.value = `${s.pitch > 0 ? "+" : ""}${s.pitch.toFixed(1)}%`;
  }
  if (s && document.activeElement !== volume) setVolumeUi(s.volume);
  volume.classList.toggle("bypassed", locked);
  volume.setAttribute("aria-disabled", String(locked));
  volume.title = locked ? "Bit-perfect: volume is bypassed (set it on the DAC/amp)" : "Volume";
  syncStemStripAvailability(s?.channels ?? null);
  syncStemStatusUi(s?.stem_status ?? null);
}

// ---------------------------------------------------------------------------- 36px S Stem Micro-Strip

const stemStrip = $("#stem-strip");
const stemBtn = $<HTMLButtonElement>("#stem-btn");
const stemActiveDot = $("#stem-active-dot");
const stemStatusPill = $("#stem-status-pill");
const stemNote = $("#stem-note");
const stemResetBtn = $<HTMLButtonElement>("#stem-reset");
const stemCloseBtn = $<HTMLButtonElement>("#stem-close");
const stemGains: [number, number, number, number] = [0, 0, 0, 0];
let stemStripOpen = false;
let stemStereoOnlyBlocked = false;

const snapStemDb = (db: number): number => {
  if (!Number.isFinite(db) || Math.abs(db) < 0.02) return 0;
  if (db <= -59.5) return -60;
  return Math.max(-60, Math.min(0, Math.round(db * 10) / 10));
};

const fmtStemDb = (db: number): string => (db <= -60 ? "-∞" : `${db.toFixed(1)} dB`);

const renderStemFader = (idx: number) => {
  const ch = stemStrip.querySelector<HTMLElement>(`.stem-ch[data-stem="${idx}"]`);
  if (!ch) return;
  const db = stemGains[idx];
  const pct = Math.max(0, Math.min(100, ((db + 60) / 60) * 100));
  const slider = ch.querySelector<HTMLElement>(".stem-slider");
  const fill = ch.querySelector<HTMLElement>(".stem-fill");
  const thumb = ch.querySelector<HTMLElement>(".stem-thumb");
  const val = ch.querySelector<HTMLElement>(".stem-val");
  const label = fmtStemDb(db);
  if (fill) fill.style.width = `${pct}%`;
  if (thumb) thumb.style.left = `${pct}%`;
  if (val) val.textContent = label;
  ch.classList.toggle("is-deflected", db !== 0);
  if (slider) {
    slider.setAttribute("aria-valuenow", String(db));
    slider.setAttribute("aria-valuetext", label);
    slider.setAttribute("aria-disabled", String(stemStereoOnlyBlocked));
  }
};

const syncStemBtnIndicator = () => {
  const deflected = stemGains.some((g) => g !== 0);
  stemActiveDot.hidden = !deflected;
  stemBtn.classList.toggle("has-deflected", deflected);
};

const syncStemStatusUi = (stemStatus: string | null) => {
  const warming = stemStatus === "warming" && !stemStereoOnlyBlocked;
  const desynced = stemStatus === "desynced";
  stemBtn.classList.toggle("is-warming", warming);
  if (warming) {
    stemStatusPill.textContent = "Warming…";
    stemStatusPill.hidden = false;
  } else if (desynced) {
    stemStatusPill.textContent = "Resync needed";
    stemStatusPill.hidden = false;
  } else {
    stemStatusPill.hidden = true;
  }
};

const pushStemGains = () => {
  syncStemBtnIndicator();
  void api.setStemGains([stemGains[0], stemGains[1], stemGains[2], stemGains[3]]);
};

function syncStemStripAvailability(channels: number | null) {
  const blocked = channels != null && channels > 2;
  if (blocked === stemStereoOnlyBlocked) return;
  stemStereoOnlyBlocked = blocked;
  stemNote.hidden = !blocked;
  stemStrip.classList.toggle("is-unsupported", blocked);
  for (let i = 0; i < 4; i++) renderStemFader(i);
}

function setStemStripOpen(open: boolean, returnFocus?: HTMLElement | null) {
  if (open === stemStripOpen) return;
  stemStripOpen = open;
  stemStrip.hidden = !open;
  stemBtn.setAttribute("aria-pressed", String(open));
  stemBtn.classList.toggle("is-active", open);
  if (open) {
    escapeStack.push("stem-strip", () => setStemStripOpen(false), returnFocus ?? null);
    void api.setStemStripOpen(true);
  } else {
    escapeStack.remove("stem-strip");
    void api.setStemStripOpen(false);
  }
}

stemBtn.addEventListener("click", () => setStemStripOpen(!stemStripOpen, stemBtn));

stemStrip.querySelectorAll<HTMLElement>(".stem-ch").forEach((ch) => {
  const idx = Number(ch.dataset.stem);
  const slider = ch.querySelector<HTMLElement>(".stem-slider");
  if (!slider || Number.isNaN(idx)) return;
  const dbFromClientX = (clientX: number): number => {
    const r = slider.getBoundingClientRect();
    const ratio = r.width > 0 ? Math.max(0, Math.min(1, (clientX - r.left) / r.width)) : 1;
    return snapStemDb(-60 + ratio * 60);
  };
  let startDb = 0;
  bindPointerScrub(
    slider,
    {
      canStart: () => !stemStereoOnlyBlocked,
      onStart: (x) => {
        startDb = stemGains[idx];
        stemGains[idx] = dbFromClientX(x);
        renderStemFader(idx);
        pushStemGains();
      },
      onMove: (x) => {
        const next = dbFromClientX(x);
        if (next !== stemGains[idx]) {
          stemGains[idx] = next;
          renderStemFader(idx);
          pushStemGains();
        }
      },
      onCommit: (x) => {
        stemGains[idx] = dbFromClientX(x);
        renderStemFader(idx);
        pushStemGains();
      },
      onCancel: () => {
        // Pillar C: rollback (never commit) on pointercancel / lostpointercapture.
        stemGains[idx] = startDb;
        renderStemFader(idx);
        pushStemGains();
      },
    },
    2,
  );
  slider.addEventListener("dblclick", () => {
    if (stemStereoOnlyBlocked) return;
    stemGains[idx] = 0;
    renderStemFader(idx);
    pushStemGains();
  });
  slider.addEventListener("keydown", (e) => {
    if (stemStereoOnlyBlocked) return;
    const step = e.shiftKey ? 0.1 : 1.0;
    let next: number | null = null;
    if (e.key === "ArrowRight" || e.key === "ArrowUp") next = snapStemDb(stemGains[idx] + step);
    else if (e.key === "ArrowLeft" || e.key === "ArrowDown") next = snapStemDb(stemGains[idx] - step);
    else if (e.key === "Home") next = -60;
    else if (e.key === "End") next = 0;
    if (next !== null) {
      e.preventDefault();
      stemGains[idx] = next;
      renderStemFader(idx);
      pushStemGains();
    }
  });
});

stemResetBtn.addEventListener("click", () => {
  for (let i = 0; i < 4; i++) {
    stemGains[i] = 0;
    renderStemFader(i);
  }
  pushStemGains();
});
stemCloseBtn.addEventListener("click", () => setStemStripOpen(false));

store.sub("status", () => {
  renderTransport();
  renderFormat();
});
store.sub("position", renderPosition);
store.sub("nowplaying", () => {
  if (clipSelection && clipSelection.trackId !== store.nowPlayingId) {
    clearClipSelection();
  }
  renderNowPlaying();
  renderFormat();
  renderPosition();
  void loadActiveWaveform(store.nowPlayingId);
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

// Scrubber: hover timestamp, complete pointer-capture drag to seek, Shift+drag / Loop Clip mode to clip 4/8 bars, arrow keys ±5 s.
interface ClipRegion {
  trackId: string;
  startMs: number;
  endMs: number;
  bars: number;
}
let clipMode = false;
let clipDefaultBars: 4 | 8 = 8;
let clipDragging = false;
let clipAnchorMs = 0;
let clipDraft: ClipRegion | null = null;
let clipSelection: ClipRegion | null = null;
let clipPrevBeforeDrag: ClipRegion | null = null;

function trackBarMs(): number {
  const bpm = store.nowPlaying?.bpm;
  return 240_000 / Math.max(45, bpm && isFinite(bpm) ? bpm : 120);
}

function snapClipWindow(anchorMs: number, curMs: number, durMs: number, preferBars: 4 | 8, wasClick: boolean): ClipRegion | null {
  const trackId = store.nowPlayingId;
  if (!trackId || durMs <= 0) return null;
  const barMs = trackBarMs();
  if (wasClick) {
    const span = Math.min(durMs, preferBars * barMs);
    const startMs = Math.max(0, Math.min(durMs - span, anchorMs));
    return { trackId, startMs: Math.round(startMs), endMs: Math.round(startMs + span), bars: preferBars };
  }
  const rawStart = Math.min(anchorMs, curMs);
  const rawSpan = Math.abs(curMs - anchorMs);
  // Snap dragged span cleanly to 4 or 8 bars when close, else nearest integer bar count (1..16).
  const rawBars = rawSpan / barMs;
  let bars = Math.max(1, Math.min(16, Math.round(rawBars)));
  if (Math.abs(rawBars - 4) <= 1.2) bars = 4;
  else if (Math.abs(rawBars - 8) <= 1.5) bars = 8;
  const snappedSpan = Math.min(durMs, bars * barMs);
  const startMs = Math.max(0, Math.min(durMs - snappedSpan, rawStart));
  return { trackId, startMs: Math.round(startMs), endMs: Math.round(startMs + snappedSpan), bars };
}

function renderClipBar() {
  const reg = clipSelection;
  const show = !!reg && reg.trackId === store.nowPlayingId && (store.durationMs ?? 0) > 0;
  scrubClipBar.hidden = !show;
  if (!show || !reg) return;
  scrubClipReadout.textContent = `${fmtTime(reg.startMs)}–${fmtTime(reg.endMs)} · ${reg.bars}b`;
  clip4bBtn.setAttribute("aria-pressed", String(reg.bars === 4));
  clip8bBtn.setAttribute("aria-pressed", String(reg.bars === 8));
}

function clearClipSelection() {
  clipSelection = null;
  clipDraft = null;
  clipDragging = false;
  escapeStack.remove("waveform-clip");
  renderClipBar();
  scheduleWaveformDraw();
}

function setClipMode(on: boolean) {
  clipMode = on;
  btnClipMode.setAttribute("aria-pressed", String(clipMode));
  btnClipMode.classList.toggle("active", clipMode);
  scrubber.classList.toggle("clip-mode", clipMode);
}

btnClipMode.addEventListener("click", () => {
  setClipMode(!clipMode);
});

const resizeClipToBars = (bars: 4 | 8) => {
  clipDefaultBars = bars;
  const dur = store.durationMs ?? 0;
  if (!clipSelection || dur <= 0) return;
  const span = Math.min(dur, bars * trackBarMs());
  const startMs = Math.max(0, Math.min(dur - span, clipSelection.startMs));
  clipSelection = { ...clipSelection, startMs: Math.round(startMs), endMs: Math.round(startMs + span), bars };
  renderClipBar();
  scheduleWaveformDraw();
};
clip4bBtn.addEventListener("click", (e) => {
  e.stopPropagation();
  resizeClipToBars(4);
});
clip8bBtn.addEventListener("click", (e) => {
  e.stopPropagation();
  resizeClipToBars(8);
});
clipAuditionBtn.addEventListener("click", (e) => {
  e.stopPropagation();
  if (!clipSelection) return;
  store.positionMs = clipSelection.startMs;
  void seekAndPlay(clipSelection.startMs).catch((err) => toast(String(err), "error"));
  renderPosition();
});
clipClearBtn.addEventListener("click", (e) => {
  e.stopPropagation();
  clearClipSelection();
});
clipSendBtn.addEventListener("click", (e) => {
  e.stopPropagation();
  const reg = clipSelection;
  if (!reg) return;
  const label = `${reg.bars}b (${fmtTime(reg.startMs)}–${fmtTime(reg.endMs)})`;
  void api
    .stageRoulette(reg.trackId, "loop", reg.startMs, reg.endMs)
    .then((itemId) => {
      clearClipSelection();
      setClipMode(false);
      toastAction({
        message: `Clipped ${label} to Sample Jar`,
        durationMs: 5000,
        onUndo: () => api.removeStagedRoulette(itemId).then(() => toast("Removed clipped loop from Sample Jar")),
      });
    })
    .catch((err) => toast(`Failed to clip loop: ${err}`, "error"));
});
scrubClipBar.addEventListener("pointerdown", (e) => e.stopPropagation());

const msAt = (clientX: number) => {
  const r = scrubber.getBoundingClientRect();
  const f = Math.min(1, Math.max(0, (clientX - r.left) / Math.max(1, r.width)));
  return { f, ms: f * (store.durationMs ?? 0) };
};
scrubber.addEventListener("pointermove", (e) => {
  const { f, ms } = msAt(e.clientX);
  hoverFrac = f;
  scrubHover.style.transform = `scaleX(${f})`;
  scrubTip.hidden = !(store.durationMs && store.durationMs > 0);
  if (clipDragging && clipDraft) {
    scrubTip.textContent = `${fmtTime(clipDraft.startMs)}–${fmtTime(clipDraft.endMs)} · ${clipDraft.bars}b`;
  } else {
    scrubTip.textContent = e.shiftKey || clipMode ? `Clip ${fmtTime(ms)}` : fmtTime(ms);
  }
  const w = scrubber.clientWidth;
  scrubTip.style.left = `${Math.min(w - 48, Math.max(48, f * w))}px`;
  if (!dragging && !clipDragging) scheduleWaveformDraw();
});
scrubber.addEventListener("pointerleave", () => {
  hoverFrac = -1;
  if (!dragging && !clipDragging) {
    scrubTip.hidden = true;
    scrubHover.style.transform = "scaleX(0)";
  }
  scheduleWaveformDraw();
});
bindPointerScrub(scrubber, {
  canStart: (e) => {
    if ((e.target as HTMLElement | null)?.closest("#scrub-clip-bar")) return false;
    return Boolean(store.durationMs && store.durationMs > 0);
  },
  onStart: (clientX, _clientY, e) => {
    const startMs = msAt(clientX).ms;
    if (e.shiftKey || clipMode) {
      clipDragging = true;
      clipAnchorMs = startMs;
      clipPrevBeforeDrag = clipSelection;
      clipDraft = snapClipWindow(startMs, startMs, store.durationMs ?? 0, clipDefaultBars, true);
      scrubber.classList.add("dragging");
      scheduleWaveformDraw();
      return;
    }
    dragging = true;
    scrubber.classList.add("dragging");
    dragMs = startMs;
    renderPosition();
  },
  onMove: (clientX, _clientY, isDragging) => {
    const curMs = msAt(clientX).ms;
    if (clipDragging) {
      clipDraft = snapClipWindow(clipAnchorMs, curMs, store.durationMs ?? 0, clipDefaultBars, !isDragging);
      scheduleWaveformDraw();
      return;
    }
    dragMs = curMs;
    renderPosition();
  },
  onCommit: (clientX, _clientY, wasClick) => {
    scrubber.classList.remove("dragging");
    const curMs = msAt(clientX).ms;
    if (clipDragging) {
      const committed = snapClipWindow(clipAnchorMs, curMs, store.durationMs ?? 0, clipDefaultBars, wasClick);
      clipDragging = false;
      clipDraft = null;
      clipPrevBeforeDrag = null;
      if (committed) {
        clipSelection = committed;
        escapeStack.push("waveform-clip", () => clearClipSelection(), scrubber);
        renderClipBar();
      }
      scheduleWaveformDraw();
      return;
    }
    dragging = false;
    dragMs = curMs;
    store.positionMs = dragMs;
    void seekTo(dragMs).catch((e) => toast(String(e), "error"));
    renderPosition();
  },
  onCancel: () => {
    scrubber.classList.remove("dragging");
    if (clipDragging) {
      clipDragging = false;
      clipDraft = null;
      clipSelection = clipPrevBeforeDrag;
      clipPrevBeforeDrag = null;
      renderClipBar();
      scheduleWaveformDraw();
      return;
    }
    dragging = false;
    renderPosition();
  },
});
scrubber.addEventListener("keydown", (e) => {
  if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
  e.preventDefault();
  void seekTo(store.positionMs + (e.key === "ArrowRight" ? 5000 : -5000)).catch((err) => toast(String(err), "error"));
});

// Pitch (varispeed, DSP mode only).
let pitchRaf = 0;
pitch.addEventListener("input", () => {
  const v = Number(pitch.value);
  pitchOut.value = `${v > 0 ? "+" : ""}${v.toFixed(1)}%`;
  cancelAnimationFrame(pitchRaf);
  pitchRaf = requestAnimationFrame(() => void api.setPitch(v).catch((err) => toast(String(err), "error")));
});
pitch.addEventListener("dblclick", () => {
  pitch.value = "0";
  pitchOut.value = "0.0%";
  void api.setPitch(0).catch((err) => toast(String(err), "error"));
});

// Volume wedge (pointer capture + rollback on cancel/lostpointercapture; bypassed when DAC locked).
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
  void api.setVolume(currentVolume).catch((err) => toast(String(err), "error"));
}
let volStart = 0.8;
const volAt = (x: number) => {
  const r = volume.getBoundingClientRect();
  return (x - r.left) / Math.max(1, r.width);
};
bindPointerScrub(volume, {
  onStart: (clientX) => {
    volStart = currentVolume;
    commitVolume(volAt(clientX));
  },
  onMove: (clientX) => commitVolume(volAt(clientX)),
  onCommit: (clientX) => commitVolume(volAt(clientX)),
  onCancel: () => commitVolume(volStart),
});
volume.addEventListener(
  "wheel",
  (e) => {
    if (volume.getAttribute("aria-disabled") === "true") return;
    e.preventDefault();
    commitVolume(currentVolume + (e.deltaY < 0 ? 0.05 : -0.05));
  },
  { passive: false },
);
volume.addEventListener("keydown", (e) => {
  if (volume.getAttribute("aria-disabled") === "true") return;
  const d = e.key === "ArrowRight" || e.key === "ArrowUp" ? 0.05 : e.key === "ArrowLeft" || e.key === "ArrowDown" ? -0.05 : 0;
  if (!d) return;
  e.preventDefault();
  commitVolume(currentVolume + d);
});

// ---------------------------------------------------------------------------- keyboard

// Capture-phase listeners so WebView2's default F10 menu activation cannot steal focus
// and held global transport function keys cannot repeat-spam.
function activeGlobalFKeys(): Record<string, "previous" | "toggle" | "next"> {
  const gh = store.appConfig?.config.global_hotkeys ?? { previous: "F9", toggle: "F10", next: "F11" };
  const map: Record<string, "previous" | "toggle" | "next"> = {};
  for (const act of ["previous", "toggle", "next"] as const) {
    const k = (gh[act] ?? "").trim();
    if (/^F([1-9]|1[0-2])$/i.test(k)) map[k.toUpperCase()] = act;
  }
  return map;
}

window.addEventListener(
  "keydown",
  (e) => {
    if (keymap.recording) return;
    if (!e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey) {
      const fMap = activeGlobalFKeys();
      const act = fMap[e.key.toUpperCase()];
      if (act) {
        e.preventDefault();
        e.stopPropagation();
        if (e.repeat) return;
        dispatchMediaKey(act);
        return;
      }
    }
  },
  { capture: true },
);
window.addEventListener(
  "keyup",
  (e) => {
    if (keymap.recording) return;
    if (!e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey && e.key === "F10") {
      const fMap = activeGlobalFKeys();
      if ("F10" in fMap) {
        e.preventDefault();
        e.stopPropagation();
      }
    }
  },
  { capture: true },
);

document.addEventListener("keydown", (e) => {
  const target = e.target as HTMLElement | null;
  const typing = isEditableTarget(target);
  if (!typing && !e.ctrlKey && !e.metaKey && !e.altKey && !e.repeat && (e.key === "s" || e.key === "S")) {
    e.preventDefault();
    setStemStripOpen(!stemStripOpen, target);
    return;
  }
  const action = keymap.match(e, typing);
  if (!action) return;

  if (action === "play_pause" && target?.matches("button, [role=switch], [role=slider]")) {
    return;
  }

  switch (action) {
    case "focus_search":
    case "focus_search_alt":
      e.preventDefault();
      focusSearch(target);
      break;
    case "open_settings":
      e.preventDefault();
      void settings.open(undefined, target);
      break;
    case "locate_playing":
      e.preventDefault();
      if (store.nowPlayingId && store.byId.has(store.nowPlayingId)) {
        selectTab(tabs[0]);
        library.revealTrack(store.nowPlayingId);
      } else {
        toast("Nothing playing in library");
      }
      break;
    case "toggle_drawer":
      e.preventDefault();
      if (tabs[0].getAttribute("aria-selected") !== "true") {
        selectTab(tabs[0]);
        library.openDrawer();
      } else {
        library.toggleDrawer();
      }
      break;
    case "tab_library":
      e.preventDefault();
      selectTab(tabs[0]);
      break;
    case "tab_galaxy":
      e.preventDefault();
      selectTab(tabs[1]);
      break;
    case "tab_radio":
      e.preventDefault();
      selectTab(tabs[2]);
      break;
    case "tab_jar":
      e.preventDefault();
      selectTab(tabs[3]);
      break;
    case "tab_scout":
      e.preventDefault();
      selectTab(tabs[4]);
      break;
    case "undo":
      if (triggerLastUndo()) e.preventDefault();
      break;
    case "show_hotkeys":
      e.preventDefault();
      settings.openHotkeys(target);
      break;
    case "surprise_me":
      e.preventDefault();
      void surpriseMe();
      break;
    case "play_pause":
      e.preventDefault();
      void togglePlay();
      break;
    case "next_track":
      e.preventDefault();
      void next();
      break;
    case "prev_track":
      e.preventDefault();
      void prev();
      break;
  }
});

const syncShortcutHints = () => {
  const kbd = document.querySelector<HTMLElement>(".search-kbd");
  if (kbd) kbd.textContent = formatChord(keymap.get("focus_search"));
};
keymap.sub(syncShortcutHints);
syncShortcutHints();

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
  searchIndex = null; // rebuilt lazily on the next search
});

const shellLifetime = new AbortController();
import.meta.hot?.dispose(() => shellLifetime.abort());

async function boot() {
  document.documentElement.style.setProperty("--row-h", `${store.rowHeight}px`);
  initStoreEvents();
  const cfgPayload = await loadAppConfig();
  mountModeMismatchNotice();

  // Boot-time WebView cache hygiene: clear transient caches when app version upgrades.
  if (cfgPayload?.app_version) {
    const prevVer = localStorage.getItem("music-deck:app-version");
    if (prevVer && prevVer !== cfgPayload.app_version) {
      if ("caches" in window) {
        void caches.keys().then((keys) => Promise.all(keys.map((k) => caches.delete(k)))).catch(() => {});
      }
    }
    localStorage.setItem("music-deck:app-version", cfgPayload.app_version);
  }

  on("core://sync", () => scheduleLibraryReload("music-core sync"));
  on("core://error", (e) => {
    if (!store.isStandalone) console.warn("music-core:", e);
  });
  on("core://event", (ev) => {
    const obj = ev as Record<string, unknown> | null;
    const kind = String(obj?.event ?? obj?.type ?? "");
    if (kind === "sync_progress") {
      if (obj) {
        store.coreSync = {
          state: String(obj.state ?? "idle"),
          files_scanned: Number(obj.files_scanned ?? 0),
          delta_files: Number(obj.delta_files ?? 0),
          started_at: (obj.started_at as string | null) ?? null,
          finished_at: (obj.finished_at as string | null) ?? null,
          last_error: (obj.last_error as string | null) ?? null,
        };
        store.emit("core-health");
      }
      return;
    }
    if (kind === "enrich_updated") {
      if (obj?.enrich && typeof obj.enrich === "object") {
        store.coreEnrich = obj.enrich as typeof store.coreEnrich;
        store.emit("core-health");
      }
      return;
    }
    if (kind === "catalog_updated") {
      if (obj?.sync && typeof obj.sync === "object") {
        store.coreSync = obj.sync as typeof store.coreSync;
        store.emit("core-health");
      }
      scheduleLibraryReload(kind);
      void refreshCoreHealth();
      return;
    }
    if (/semantic|catalog|sync|ingest|tracks?_(added|updated|removed)/i.test(kind)) {
      scheduleLibraryReload(kind);
      if (/semantic/i.test(kind)) {
        store.emit("tracks-meta");
        void refreshCoreHealth();
      }
    }
  });
  on("indexer://progress", (prog) => {
    store.scanProgress = prog;
    store.emit("scan");
    if (prog.phase === "done") {
      toast(prog.message);
      // The scan may have just created the local catalog: refresh catalog_exists (mode notice).
      void loadAppConfig();
    } else if (prog.phase === "error") {
      toast(`Library scan error: ${prog.message}`, "error");
    }
  });
  on("library://updated", () => scheduleLibraryReload("local scan"));
  on("file-ops://move-progress", (prog) => {
    store.moveProgress = prog;
    store.emit("move-progress");
  });
  on("playlists://updated", () => {
    library.refreshPlaylists();
  });

  const savedPrefs = uiPrefs.load();
  const savedTab = savedPrefs.activeTab;
  if (Number.isInteger(savedTab) && savedTab >= 0 && savedTab < tabs.length && savedTab !== 0) {
    selectTab(tabs[savedTab], false);
  }
  renderDaemonPill();
  renderTransport();
  renderNowPlaying();
  renderFormat();
  renderPosition();
  if (savedPrefs.preferredDevice) {
    void api.setAudioDevice(savedPrefs.preferredDevice).catch(() => {});
  }

  const needsOnboarding =
    cfgPayload &&
    cfgPayload.config.mode === "standalone" &&
    !cfgPayload.catalog_exists &&
    cfgPayload.config.library_folders.length === 0;

  if (needsOnboarding) {
    onboarding.open(false);
  } else {
    try {
      await loadLibrary();
      if (uiPrefs.load().restoreSession) {
        await library.restoreSession(loadSavedSession()).catch((e) => console.warn("session restore:", e));
      }
    } catch (e) {
      if (cfgPayload?.config.mode === "standalone" && cfgPayload.config.library_folders.length > 0) {
        void api.startLibraryScan().catch(() => {});
      } else if (!isModeMismatch(cfgPayload)) {
        toast(`Catalog unavailable: ${e}`, "error");
      }
    }
  }
  initSessionPersistence();
  let shellBatchTimer = 0;
  let shellBatchAction: string | null = null;
  let shellBatchIds: string[] = [];
  let shellBatchUnmatched = 0;
  if (shellLifetime.signal.aborted) return;
  let shellDraining = false;
  let shellDrainAgain = false;

  const flushShellOpenBatch = async () => {
    const action = shellBatchAction;
    const ids = explorerOrder(shellBatchIds, id => store.byId.get(id));
    const unmatched = shellBatchUnmatched;
    shellBatchAction = null;
    shellBatchIds = [];
    shellBatchUnmatched = 0;
    shellBatchTimer = 0;
    if (unmatched > 0 && !ids.length) {
      toast(`Skipped ${unmatched} unsupported or missing path${unmatched === 1 ? "" : "s"}`, "error");
      return;
    }
    if (!action || !ids.length) return;
    if (action === "play") {
      void playFrom(ids, 0);
      if (tabs[0].getAttribute("aria-selected") !== "true") selectTab(tabs[0]);
      library.openDrawer("queue");
      toast(`Playing ${ids.length} track${ids.length === 1 ? "" : "s"}`);
    } else if (action === "enqueue") {
      if (tabs[0].getAttribute("aria-selected") !== "true") selectTab(tabs[0]);
      try {
        const res = await library.appendToCurrentPlaylist(ids);
        if (res) {
          if (!res.failed && res.inserted === 0) {
            toast(`No new tracks added to "${res.name}"`);
          }
        } else {
          enqueueAfterCurrent(ids);
          library.openDrawer("queue");
          toast(`Queued ${ids.length} track${ids.length === 1 ? "" : "s"} up next`);
        }
      } catch (e) {
        toast(`Failed to append to playlist: ${e}`, "error");
      }
    }
  };

  const handleShellOpen = (ev: ResolvedShellOpen) => {
    if (!ev) return;
    for (const ext of ev.external_tracks ?? []) {
      store.byId.set(ext.id, ext);
    }
    const unmatched = ev.unmatched_paths?.length ?? 0;
    if (!ev.track_ids.length && unmatched === 0) {
      return;
    }
    // Windows Explorer invokes once per selected file — coalesce rapid events into one batch.
    if (shellBatchAction && shellBatchAction !== ev.action) {
      clearTimeout(shellBatchTimer);
      void flushShellOpenBatch();
    }
    shellBatchAction = ev.action;
    shellBatchIds.push(...ev.track_ids);
    shellBatchUnmatched += unmatched;
    clearTimeout(shellBatchTimer);
    shellBatchTimer = window.setTimeout(() => void flushShellOpenBatch(), 180);
  };

  const drainShellInbox = async () => {
    if (shellDraining) {
      shellDrainAgain = true;
      return;
    }
    shellDraining = true;
    try {
      do {
        shellDrainAgain = false;
        const batches = await api.drainShellIngress();
        for (const b of batches) {
          handleShellOpen(b);
        }
      } while (shellDrainAgain && !shellLifetime.signal.aborted);
    } catch {
      /* ignore transient IPC errors during startup */
    } finally {
      shellDraining = false;
    }
  };

  // Subscribe BEFORE draining so no warm single-instance wake-up is ever missed.
  const unlisten = await on("shell://inbox-updated", () => {
    void drainShellInbox();
  });
  if (shellLifetime.signal.aborted) { unlisten(); return; }
  shellLifetime.signal.addEventListener("abort", unlisten, { once: true });
  void drainShellInbox();
  try {
    store.status = await api.engineStatus();
    store.emit("status");
  } catch {
    /* engine status arrives via events */
  }
  void settings.refreshDiagnostics();
  setInterval(() => void settings.refreshDiagnostics(), 30_000);

  if (cfgPayload?.config.check_updates) {
    void api
      .checkForUpdates()
      .then((u) => {
        store.updateInfo = u;
        store.emit("update");
        if (u.update_available && u.latest_version) {
          settingsDot.hidden = false;
          toast(`music-deck ${u.latest_version} is available in Settings → Diagnostics`);
        }
      })
      .catch(() => {});
  }
}

void boot();
