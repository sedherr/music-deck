// Browser-only stand-in for the Tauri backend (`npm run dev` without Tauri): deterministic
// synthetic data, simulated transport, no audio output. Loaded with a dynamic import() from
// api.ts only when not running inside Tauri, so it is split out of the desktop bundle's entry chunk.

import { encodeTrackWindowBin } from "./binaryPaging";
import type {
  AiReadiness,
  AppConfig,
  AppConfigPayload,
  CoreEnrichTriggerResponse,
  CoreHealth,
  Diagnostics,
  EngineStatus,
  EventMap,
  HybridTrackHit,
  IncomingScanResult,
  LocalSidecarStatus,
  MoveExecuteResponse,
  MoveExecuteResult,
  MovePreviewResult,
  OutputMode,
  RadioArcItem,
  RadioDeckAction,
  RadioDeckSnapshot,
  RadioParams,
  RadioStatePayload,
  RecycleBinResult,
  ScoutSnapshot,
  SearchHit,
  ShellMenuStatus,
  StagedRouletteItem,
  TagApplyResult,
  TagPreview,
  TagSearchResponse,
  TagUndoCandidate,
  TailscaleStatus,
  TasteHeadStatus,
  TasteProfile,
  Track,
  Unlisten,
  UpdateInfo,
  Backend,
  CallArgs,
  Commands,
} from "./api";

/** One handler per command, checked against `Commands`: a missing command, a wrong argument
 *  shape or a wrong return shape is a `tsc` error (docs/ipc-types-plan.md §5.4). */
type Handler<K extends keyof Commands> = (args: Commands[K]["args"]) => Commands[K]["ret"] | Promise<Commands[K]["ret"]>;
type PreviewHandlers = { [K in keyof Commands]: Handler<K> };

/** Browser-only stand-in. Deterministic data, simulated transport, no audio output. */
export function createPreviewBackend(): Backend {
  const listeners = new Map<string, Set<(p: unknown) => void>>();
  /** Typed like the real backend's events (`EventMap`), so a malformed mock payload is a tsc error. */
  const emit = <K extends keyof EventMap>(event: K, payload: EventMap[K]) => listeners.get(event)?.forEach((cb) => cb(payload));
  // Real TrackStarted/TrackEnded events carry a playback sequence number: each start takes the
  // next one, and the matching end repeats it.
  let playbackSeq = 0;
  const trackStarted = (e: Omit<EventMap["audio://track-started"], "playbackSeq">) =>
    emit("audio://track-started", { ...e, playbackSeq: ++playbackSeq });
  const trackEnded = (e: Omit<EventMap["audio://track-ended"], "playbackSeq">) =>
    emit("audio://track-ended", { ...e, playbackSeq });

  let seed = 0x5eed;
  const rand = () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const pick = <T,>(arr: readonly T[]) => arr[Math.floor(rand() * arr.length)];

  const genres = ["Ambient", "Breakbeat", "Chopped & Screwed", "Dub Techno", "Footwork", "Garage", "Grime", "IDM", "Jungle", "Phonk", "Plunderphonics", "Vaporwave", "Trip-Hop", "Drill", "Electro"];
  const scenes = ["Houston Screw", "Bristol Soundsystem", "Chicago Juke", "Detroit", "UK Bass", "Memphis Tapes", "Berlin Dub", "Osaka Noise"];
  const labels = ["Warp", "Hyperdub", "Planet Mu", "Tri Angle", "Basic Channel", "Swishahouse", "PAN", "Ninja Tune", "Rephlex", "Big Dada", "Kranky"];
  const syll = ["ka", "zo", "mi", "ra", "vel", "tor", "nu", "shi", "dex", "lo", "qua", "ryn", "bo", "sen", "ji", "mar"];
  const word = (n: number) => Array.from({ length: n }, () => pick(syll)).join("");
  const cap = (s: string) => s[0].toUpperCase() + s.slice(1);

  const creators = Array.from({ length: 700 }, () => cap(word(2)) + " " + cap(word(2)));
  const tracks: Track[] = [];
  let id = 1;
  const keys = ["1A", "2A", "3A", "4A", "5A", "6A", "7A", "8A", "9A", "10A", "11A", "12A", "1B", "5B", "8B", "11B"];
  while (tracks.length < 18087) {
    const creator = pick(creators);
    const moniker = rand() < 0.35 ? cap(word(3)) : creator;
    const album = cap(word(2)) + " " + cap(word(3));
    const year = 1988 + Math.floor(rand() * 37);
    const genre = pick(genres);
    const scene = pick(scenes);
    const label = pick(labels);
    const hiRes = rand() < 0.3;
    const atlas = Math.floor(rand() * 6);
    const cell = Math.floor(rand() * 64);
    const n = 4 + Math.floor(rand() * 10);
    const unheard = rand() < 0.22;
    const prior = rand();
    for (let k = 1; k <= n && tracks.length < 18087; k++) {
      const title = cap(word(2 + Math.floor(rand() * 2))) + (rand() < 0.2 ? ` (${cap(word(2))} Mix)` : "");
      tracks.push({
        id: String(id++),
        path: `D:\\Music\\${moniker}\\${album}\\${String(k).padStart(2, "0")} ${title}.flac`,
        title,
        artist: moniker,
        album,
        album_artist: moniker,
        track_no: k,
        year,
        genre,
        scene,
        label,
        moniker,
        creator,
        duration_ms: Math.floor((120 + rand() * 360) * 1000),
        sample_rate: hiRes ? pick([48000, 96000]) : 44100,
        bit_depth: hiRes ? 24 : 16,
        channels: 2,
        codec: "flac",
        bpm: Math.round((60 + rand() * 110) * 10) / 10,
        musical_key: pick(keys),
        dr: Math.round(4 + rand() * 10),
        rg_track_gain: -6 - rand() * 4,
        rg_track_peak: 0.98,
        cue_start_sample: null,
        cue_end_sample: null,
        script_variants_json: rand() < 0.05 ? JSON.stringify([title.toUpperCase(), "テスト " + title]) : null,
        atlas_id: atlas,
        atlas_uv: [(cell % 8) / 8, Math.floor(cell / 8) / 8, (cell % 8 + 1) / 8, (Math.floor(cell / 8) + 1) / 8],
        taste_prior: Math.min(1, prior + (rand() - 0.5) * 0.1),
        release_id: `rel_${album.toLowerCase().replace(/\s+/g, "_")}`,
        nearest_neg_pole_sim: rand() * 0.9,
        catalog_number: null,
        discogs_release_id: null,
        play_count: unheard ? 0 : Math.floor(rand() * 40),
        rating: rand() < 0.03 ? 5 : rand() < 0.01 ? 0.5 : null,
      });
    }
  }
  const byId = new Map(tracks.map((t) => [t.id, t]));
  const previewStaged: StagedRouletteItem[] = [];
  let previewTastePaused = false;
  let previewTasteEvents = 0;
  const playlists: { id: string; name: string; track_ids: string[]; unresolved: number }[] = [
    "Late Night Screw",
    "Sample Diggin'",
    "Rainy Bristol",
    "Gym Phonk",
    "Ableton Jar",
  ].map((name, i) => ({
    id: `preview-${i}`,
    name,
    track_ids: Array.from({ length: 30 + Math.floor(rand() * 200) }, () => String(1 + Math.floor(rand() * tracks.length))),
    unresolved: 0,
  }));

  const status: EngineStatus = {
    playing: false,
    track_id: null,
    mode: "Shared",
    codec: null,
    lossless: true,
    sample_rate: null,
    bit_depth: null,
    channels: null,
    container: null,
    device: "Preview (no audio output)",
    preferred_device: null,
    dac_locked: false,
    volume: 0.8,
    pitch: 0,
    position_ms: 0,
    duration_ms: null,
    note: "Browser preview — transport is simulated; the Rust engine owns real playback.",
    omakase_session: null,
    stem_status: null,
  };
  let queued: string | null = null;
  let bands = new Array(12).fill(0);

  const mode = (): OutputMode => (radio.active ? "32f DJ" : status.dac_locked ? "Bit-Perfect" : status.pitch !== 0 ? "DSP Pitch" : "Shared");
  const publish = () => {
    status.mode = mode();
    emit("audio://status", { ...status });
  };
  const start = (tid: string, session: string | null) => {
    const t = byId.get(tid);
    if (!t) throw `track ${tid} not found`;
    if (status.track_id != null) {
      trackEnded({ trackId: status.track_id, listenedMs: status.position_ms, durationMs: status.duration_ms ?? 0, completed: false });
    }
    Object.assign(status, {
      track_id: tid,
      codec: t.codec,
      sample_rate: t.sample_rate,
      bit_depth: t.bit_depth,
      channels: 2,
      container: status.dac_locked ? (t.bit_depth === 16 ? "16/16" : "32/24") : "32f",
      position_ms: 0,
      duration_ms: t.duration_ms,
      playing: true,
      omakase_session: session,
    });
    trackStarted({ trackId: tid, title: t.title, artist: t.artist, outputMode: mode(), omakaseSession: session });
    publish();
  };

  setInterval(() => {
    if (radio.active || !status.playing || status.track_id == null) return;
    status.position_ms += 100 * (status.dac_locked ? 1 : 1 + status.pitch / 100);
    const dur = status.duration_ms ?? 0;
    if (status.position_ms >= dur) {
      trackEnded({ trackId: status.track_id, listenedMs: dur, durationMs: dur, completed: true });
      const nxt = queued;
      queued = null;
      status.track_id = null;
      if (nxt != null) start(nxt, null);
      else {
        status.playing = false;
        publish();
      }
      return;
    }
    emit("audio://position", { trackId: status.track_id, positionMs: status.position_ms, durationMs: dur });
  }, 100);

  setInterval(() => {
    const target = status.playing ? 1 : 0;
    bands = bands.map((b, i) => {
      const v = target * Math.min(1, Math.max(0, 0.75 - i * 0.04 + (rand() - 0.5) * 0.5));
      return v > b ? v : b * 0.8 + v * 0.2;
    });
    if (status.playing || bands.some((b) => b > 0.01)) emit("audio://spectrum", bands);
  }, 33);

  const atlasCache = new Map<number, Promise<ArrayBuffer>>();
  const makeAtlas = async (aid: number): Promise<ArrayBuffer> => {
    const size = 512;
    const c = new OffscreenCanvas(size, size);
    const g = c.getContext("2d")!;
    const cell = size / 8;
    for (let i = 0; i < 64; i++) {
      const x = (i % 8) * cell;
      const y = Math.floor(i / 8) * cell;
      const h = (aid * 47 + i * 23) % 360;
      const grad = g.createLinearGradient(x, y, x + cell, y + cell);
      grad.addColorStop(0, `hsl(${h} 30% 34%)`);
      grad.addColorStop(1, `hsl(${(h + 40) % 360} 24% 16%)`);
      g.fillStyle = grad;
      g.fillRect(x, y, cell, cell);
      g.strokeStyle = "rgba(255,255,255,.18)";
      g.beginPath();
      g.arc(x + cell / 2, y + cell / 2, cell * (0.18 + (i % 5) * 0.05), 0, Math.PI * 2);
      g.stroke();
    }
    const blob = await c.convertToBlob({ type: "image/webp" });
    return blob.arrayBuffer();
  };

  // ------------------------------------------------------------------ DJ Mode sim
  // Mirrors the Rust RadioBus contract closely enough to exercise RadioView: two decks,
  // an A<->B crossfader glide at cue-out (or on drop_next / 0.5★ cut), hold loops,
  // chop stutter flag, crate-filtered arc and a 50-entry broadcast log.

  const RADIO_DEFAULTS: RadioParams = {
    station: "screw",
    crate_type: "none",
    crate_value: null,
    seed_track_id: null,
    seed_query: null,
    screw_bias_pct: -18,
    arc_drift: 0.35,
    anchor_gravity: 0.7,
    unheard_ratio: 0.25,
    bumper_mode: "cuts",
    auto_chop: false,
  };
  const emptyDeck = (): RadioDeckSnapshot => ({
    track_id: null, title: "", artist: "", album: "", base_bpm: 0, effective_bpm: 0, pitch_pct: 0, half_time: false,
    base_key: "", shifted_key: "", semitones: 0, position_ms: 0, duration_ms: 0, cue_in_ms: 0, cue_out_ms: 0,
    hold: false, is_5star: false, is_unheard: false, next_chop_ms: null,
  });
  const radio: RadioStatePayload = {
    active: false, playing: false, planner: "preview", params: { ...RADIO_DEFAULTS },
    deck_a: emptyDeck(), deck_b: emptyDeck(), active_deck: "A", auto_mix: true, chop_active: false,
    chop_pattern: null, chop_delay_ms: 0, chop_seq: 0, peaks_seq: 0,
    crossfader: 0, bass_owner: "A", lufs_out: -14, limiter_gr_db: 0, vocal_clash: 0, queue: [], played: [],
  };
  const radioItems = new Map<string, RadioArcItem>();
  let radioPool: Track[] = [];
  let radioCursor = 0;
  let glide: { from: number; to: number; t0: number; ms: number } | null = null;
  let chopUntil = 0;
  let lastRadioTick = performance.now();

  const semis = (pitchPct: number) => Math.round(12 * Math.log2(Math.max(0.01, 1 + pitchPct / 100)));
  const camelotShift = (key: string, st: number) => {
    const m = /^(\d+)([AB])$/.exec(key);
    if (!m) return key;
    return `${((((Number(m[1]) - 1 + st * 7) % 12) + 12) % 12) + 1}${m[2]}`;
  };
  const deckRatio = (d: RadioDeckSnapshot) => (1 + d.pitch_pct / 100) * (d.half_time ? 0.5 : 1);
  const effBpm = (d: RadioDeckSnapshot) => Math.round(d.base_bpm * deckRatio(d) * 10) / 10;

  const mkRadioItem = (t: Track, p: RadioParams): RadioArcItem => {
    const bpm = t.bpm ?? 120;
    const half = bpm > 130;
    const st = semis(p.screw_bias_pct);
    const needsBumper = p.bumper_mode !== "off" && rand() < (p.bumper_mode === "cuts" ? 0.12 : 0.3);
    return {
      track_id: t.id,
      title: t.title,
      artist: t.artist,
      album: t.album,
      bpm,
      pitch_pct: p.screw_bias_pct,
      half_time: half,
      effective_bpm: Math.round(bpm * (1 + p.screw_bias_pct / 100) * (half ? 0.5 : 1) * 10) / 10,
      base_key: t.musical_key ?? "8A",
      shifted_key: camelotShift(t.musical_key ?? "8A", st),
      delta_camelot: Math.floor(rand() * 2),
      fold_mode: half ? "2:1" : "1:1",
      cue_in_ms: 8000,
      cue_out_ms: Math.max(45000, (t.duration_ms ?? 180000) - 24000),
      lufs_integrated: -14 + (rand() - 0.5) * 2,
      is_5star: (t.rating ?? 0) >= 4.5 || (t.taste_prior ?? 0) >= 0.75,
      is_unheard: t.play_count === 0,
      needs_bumper: needsBumper,
      transition_style: needsBumper ? "bumper" : "blend",
    };
  };
  const mkRadioDeck = (it: RadioArcItem): RadioDeckSnapshot => ({
    track_id: it.track_id,
    title: it.title,
    artist: it.artist,
    album: it.album,
    base_bpm: it.bpm,
    effective_bpm: it.effective_bpm,
    pitch_pct: it.pitch_pct,
    half_time: it.half_time,
    base_key: it.base_key,
    shifted_key: it.shifted_key,
    semitones: semis(it.pitch_pct),
    position_ms: it.cue_in_ms,
    duration_ms: it.cue_out_ms + 10000,
    cue_in_ms: it.cue_in_ms,
    cue_out_ms: it.cue_out_ms,
    hold: false,
    is_5star: it.is_5star,
    is_unheard: it.is_unheard,
    next_chop_ms: null,
  });
  const crateMatch = (t: Track, p: RadioParams) => {
    if (!p.crate_value || p.crate_type === "none") return true;
    if (p.crate_type === "scene") return t.scene === p.crate_value;
    if (p.crate_type === "label") return t.label === p.crate_value;
    if (p.crate_type === "cohort") return t.genre === p.crate_value;
    return true;
  };
  const buildRadioPool = (p: RadioParams) => {
    const ok = (t: Track) => !(t.rating != null && t.rating <= 0.5);
    let pool = tracks.filter((t) => ok(t) && crateMatch(t, p));
    const seed = p.seed_track_id ? byId.get(p.seed_track_id) : null;
    if (seed) {
      const near = pool.filter((t) => t.id !== seed.id && (t.scene === seed.scene || t.genre === seed.genre));
      pool = [seed, ...(near.length >= 8 ? near : pool.filter((t) => t.id !== seed.id))];
    } else if (p.unheard_ratio > 0.6) {
      pool = [...pool.filter((t) => t.play_count === 0), ...pool.filter((t) => t.play_count > 0)];
    }
    radioPool = pool.length ? pool : tracks.filter(ok);
    radioCursor = 0;
  };
  const nextRadioItem = (): RadioArcItem | null => {
    const used = new Set([radio.deck_a.track_id, radio.deck_b.track_id, ...radio.queue.map((x) => x.track_id)]);
    for (let tries = 0; tries < radioPool.length; tries++) {
      const t = radioPool[radioCursor % radioPool.length];
      radioCursor++;
      if (t && !used.has(t.id) && !(t.rating != null && t.rating <= 0.5)) {
        const it = mkRadioItem(t, radio.params);
        radioItems.set(it.track_id, it);
        return it;
      }
    }
    return null;
  };
  const replenishRadio = () => {
    while (radio.queue.length < 6) {
      const it = nextRadioItem();
      if (!it) break;
      radio.queue.push(it);
    }
  };
  const activeDeck = () => (radio.active_deck === "B" ? radio.deck_b : radio.deck_a);
  const cuedDeck = () => (radio.active_deck === "B" ? radio.deck_a : radio.deck_b);
  const setSlot = (slot: "A" | "B", d: RadioDeckSnapshot) => {
    if (slot === "A") radio.deck_a = d;
    else radio.deck_b = d;
  };
  const loadCued = () => {
    const slot = radio.active_deck === "A" ? "B" : "A";
    const it = radio.queue.shift() ?? nextRadioItem();
    setSlot(slot, it ? mkRadioDeck(it) : emptyDeck());
    replenishRadio();
    radio.peaks_seq++;
  };
  const publishRadio = () => emit("radio://state", structuredClone(radio));
  /** Platter / scrubber seek: clamp into the deck, re-emit position for the on-air deck. */
  const seekRadioDeck = (slot: "A" | "B", ms: number) => {
    const d = slot === "B" ? radio.deck_b : radio.deck_a;
    if (!d.track_id) return;
    d.position_ms = Math.max(0, Math.min(d.duration_ms, Number.isFinite(ms) ? ms : 0));
    if (slot === radio.active_deck) {
      status.position_ms = d.position_ms;
      emit("audio://position", { trackId: d.track_id, positionMs: d.position_ms, durationMs: d.duration_ms });
    }
    publishRadio();
  };
  const syncRadioStatus = () => {
    const d = activeDeck();
    status.track_id = d.track_id;
    status.position_ms = d.position_ms;
    status.duration_ms = d.duration_ms;
    emit("audio://status", { ...status, mode: "32f DJ" });
  };
  const startGlide = (ms: number) => {
    if (!cuedDeck().track_id) return;
    glide = { from: radio.crossfader, to: radio.active_deck === "A" ? 1 : 0, t0: performance.now(), ms };
  };
  /** Outgoing deck is fully faded out: log it, swap active deck, cue the next arc item. */
  const completeTransition = () => {
    const out = activeDeck();
    if (out.track_id) {
      radio.played.unshift({
        track_id: out.track_id,
        title: out.title,
        artist: out.artist,
        album: out.album,
        effective_bpm: out.effective_bpm,
        pitch_pct: out.pitch_pct,
        shifted_key: out.shifted_key,
        is_5star: out.is_5star,
      });
      if (radio.played.length > 50) radio.played.length = 50;
      trackEnded({ trackId: out.track_id, listenedMs: out.position_ms - out.cue_in_ms, durationMs: out.duration_ms, completed: true });
    }
    radio.active_deck = radio.active_deck === "A" ? "B" : "A";
    radio.crossfader = radio.active_deck === "B" ? 1 : 0;
    radio.bass_owner = radio.active_deck;
    glide = null;
    loadCued();
    const inc = activeDeck();
    if (inc.track_id) trackStarted({ trackId: inc.track_id, title: inc.title, artist: inc.artist, outputMode: "32f DJ", omakaseSession: null });
    syncRadioStatus();
  };

  setInterval(() => {
    const now = performance.now();
    const dt = Math.min(500, now - lastRadioTick);
    lastRadioTick = now;
    if (!radio.active || !radio.playing) return;
    const act = activeDeck();
    const cue = cuedDeck();

    // Transport: active deck always runs; the cued deck runs once it is audible.
    if (act.track_id) {
      act.position_ms += dt * deckRatio(act);
      if (act.hold && act.position_ms >= act.cue_out_ms) {
        act.position_ms -= Math.min((4 * 240000) / Math.max(40, act.base_bpm), act.cue_out_ms * 0.5);
      }
      act.position_ms = Math.min(act.position_ms, act.duration_ms);
    }
    const audibleB = radio.active_deck === "A" ? radio.crossfader > 0.001 : radio.crossfader < 0.999;
    if (cue.track_id && (glide || audibleB)) cue.position_ms = Math.min(cue.duration_ms, cue.position_ms + dt * deckRatio(cue));

    // Auto-mix: glide out at cue-out (8 s blend, 2.5 s for bumper cuts).
    if (!glide && radio.auto_mix && !act.hold && act.track_id && act.position_ms >= act.cue_out_ms) {
      const style = cue.track_id ? radioItems.get(cue.track_id)?.transition_style : "blend";
      startGlide(style === "bumper" ? 2500 : 8000);
    }
    if (glide) {
      const k = Math.min(1, (now - glide.t0) / glide.ms);
      const e = k * k * (3 - 2 * k);
      radio.crossfader = glide.from + (glide.to - glide.from) * e;
      radio.bass_owner = radio.crossfader >= 0.5 ? "B" : "A"; // LR4 bass swap at the midpoint
      if (k >= 1) completeTransition();
    } else if (!radio.auto_mix && cue.track_id) {
      if ((radio.active_deck === "A" && radio.crossfader > 0.999) || (radio.active_deck === "B" && radio.crossfader < 0.001)) completeTransition();
    }
    if (act.track_id && !glide && act.position_ms >= act.duration_ms) completeTransition();

    // Auto-chop: occasional 1-beat stutter on the active deck.
    if (radio.params.auto_chop && !radio.chop_active && rand() < 0.008) {
      chopUntil = now + 60000 / Math.max(40, act.effective_bpm || 90);
      radio.chop_seq = (radio.chop_seq ?? 0) + 1;
      radio.chop_pattern = "1B CHOP";
      radio.chop_delay_ms = Math.round(60000 / Math.max(40, act.effective_bpm || 90));
    }
    radio.chop_active = now < chopUntil;
    act.next_chop_ms = radio.params.auto_chop && act.track_id ? Math.round(act.position_ms + 4500) : null;

    radio.lufs_out = -14 + (rand() - 0.5) * 0.6;
    radio.limiter_gr_db = -(0.2 + rand() * 0.8);
    radio.vocal_clash = glide ? 0.04 + rand() * 0.05 : rand() * 0.02;
    const live = activeDeck();
    if (live.track_id) {
      status.position_ms = live.position_ms;
      emit("audio://position", { trackId: live.track_id, positionMs: live.position_ms, durationMs: live.duration_ms });
    }
    publishRadio();
  }, 100);

  /** "RP54" + u32 offsetMs, then 10 ms bins of [peak_u8, low_u8, mid_u8, high_u8] (mirrors radio.rs). */
  const rp54Peaks = (trackId: string): ArrayBuffer => {
    let h = 1;
    for (let i = 0; i < trackId.length; i++) h = (h * 31 + trackId.charCodeAt(i)) | 0;
    const t = byId.get(trackId);
    const durMs = t?.duration_ms ?? 180000;
    const BIN = 10;
    const nBins = Math.ceil(durMs / BIN);
    const buf = new ArrayBuffer(8 + nBins * 4);
    const u8 = new Uint8Array(buf);
    u8.set([82, 80, 53, 52], 0); // "RP54"
    new DataView(buf).setUint32(4, 0, true); // offsetMs
    const binsPerBeat = Math.max(8, Math.round(60000 / (t?.bpm ?? 120) / BIN));
    let s = h >>> 0 || 1;
    const noise = () => {
      s ^= s << 13;
      s ^= s >>> 17;
      s ^= s << 5;
      return (s >>> 0) / 4294967296;
    };
    const q = (v: number) => Math.round(Math.max(0, Math.min(1, v)) * 255);
    for (let b = 0; b < nBins; b++) {
      const ms = b * BIN;
      const section = 0.55 + 0.45 * Math.abs(Math.sin(ms / 23000 + h));
      const fade = Math.max(0, Math.min(1, ms / 4000, (durMs - ms) / 6000));
      const env = fade * section;
      const ph = b % binsPerBeat;
      const kick = Math.exp(-ph / 3.5); // sub-bass thump decaying over ~35 ms
      const snare = Math.floor(b / binsPerBeat) % 2 === 1 ? Math.exp(-ph / 2.2) : 0;
      const hat = (b + (binsPerBeat >> 1)) % (binsPerBeat >> 1) < 2 ? 0.5 : 0;
      const low = env * (0.18 + 0.75 * kick + 0.06 * noise());
      const mid = env * (0.22 + 0.25 * noise() + 0.45 * snare);
      const high = env * (0.08 + 0.18 * noise() + 0.4 * hat + 0.25 * snare);
      const peak = Math.min(1, Math.max(low, mid, high) * 1.05 + env * 0.08 * noise());
      const o = 8 + b * 4;
      u8[o] = q(peak);
      u8[o + 1] = q(low);
      u8[o + 2] = q(mid);
      u8[o + 3] = q(high);
    }
    return buf;
  };

  let appConfig: AppConfig = {
    version: 1,
    mode: "external_core",
    library_folders: [],
    external_index_root: "D:\\Music_Index",
    core_url: null,
    core_dir: null,
    core_bearer_token: null,
    core_tailscale_enabled: false,
    core_tailscale_ip: null,
    stems_root: "D:\\Music_Stems",
    stem_cache_cap_gb: 2,
    stem_gpu_cuda_enabled: false,
    packs_root: "D:\\Ableton_Roulette_Packs",
    ableton_path: null,
    global_hotkeys: { previous: "F9", toggle: "F10", next: "F11" },
    check_updates: true,
    onboarding_completed: true,
    move_template: "{artist}/{album}/{track_num} - {title}",
    move_to_library_enabled: false,
    ingest_root: null,
    incoming_folders: [],
    context_menu_enabled: false,
  };
  const appConfigPayload = (): AppConfigPayload => ({
    config: structuredClone(appConfig),
    platform: "windows",
    app_version: "0.1.0",
    index_root: "D:\\Music_Index",
    catalog_exists: true,
    scan_running: false,
    supports_wasapi_exclusive: true,
  });
  let discogsToken: string | null = null;

  const handlers: PreviewHandlers = {
    list_tracks: () => tracks.map((t) => ({ ...t })),
    query_library_projection: () => ({
      projection_id: 1,
      total_rows: tracks.length,
      catalog_size: tracks.length,
    }),
    fetch_track_window_bin: ({ offset, limit }) => {
      const slice = tracks.slice(offset, offset + Math.min(limit, 4096));
      const rows = slice.map((t, idx) => ({
        denseId: offset + idx,
        id: t.id,
        title: t.title,
        artist: t.artist,
        album: t.album,
        codec: t.codec,
        musicalKey: t.musical_key,
        path: t.path,
        durationMs: t.duration_ms,
        trackNo: t.track_no,
        year: t.year,
        sampleRate: t.sample_rate,
        bitDepth: t.bit_depth,
        channels: t.channels,
        playCount: t.play_count,
        bpm: t.bpm,
        dr: t.dr,
        rating: t.rating,
        tastePrior: t.taste_prior,
        hasCue: t.cue_start_sample != null,
        hasAtlas: t.atlas_id != null,
      }));
      return encodeTrackWindowBin(rows, tracks.length);
    },
    bulk_select_dense_bin: () => ({
      requested: 0,
      resolved: 0,
      invalid: 0,
      total_duration_ms: 0,
      unique_artists: 0,
      unique_albums: 0,
    }),
    list_scenes: () => scenes.map((name, i) => ({ id: i + 1, name })),
    list_playlists: () =>
      playlists.map((p) => ({
        id: p.id,
        name: p.name,
        source_kind: "fb2k",
        mode: "live_import",
        source_status: "live",
        hidden: false,
        revision: 1,
        item_count: p.track_ids.length,
        unresolved_count: p.unresolved,
        capabilities: {
          can_reorder: true,
          can_append: true,
          can_remove: true,
          can_rename: true,
          can_delete: false,
          can_hide: true,
          can_reset: false,
        },
      })),
    get_playlist: ({ id }) => {
      const p = playlists.find((x) => x.id === id);
      if (!p) throw `NOT_FOUND: ${id}`;
      return {
        summary: {
          id: p.id,
          name: p.name,
          source_kind: "fb2k",
          mode: "live_import",
          source_status: "live",
          hidden: false,
          revision: 1,
          item_count: p.track_ids.length,
          unresolved_count: p.unresolved,
          capabilities: {
            can_reorder: true,
            can_append: true,
            can_remove: true,
            can_rename: true,
            can_delete: false,
            can_hide: true,
            can_reset: false,
          },
        },
        entries: p.track_ids.map((tid, idx) => ({
          entry_id: `live:${p.id}:${idx}`,
          ordinal: idx,
          locator: tracks.find((t) => t.id === tid)?.path ?? "",
          cue_locator: null,
          track_id: tid,
          resolution: "catalog",
          display_name: tracks.find((t) => t.id === tid)?.title ?? tid,
          added_at: "",
        })),
        extra_tracks: [],
      };
    },
    create_playlist: ({ name }) => ({
      id: `pl:${Date.now()}`,
      name: String(name || "New Playlist"),
      source_kind: "native",
      mode: "native",
      source_status: "native",
      hidden: false,
      revision: 1,
      item_count: 0,
      unresolved_count: 0,
      capabilities: {
        can_reorder: true,
        can_append: true,
        can_remove: true,
        can_rename: true,
        can_delete: true,
        can_hide: false,
        can_reset: false,
      },
    }),
    mutate_playlist: ({ id, expectedRevision }) => ({
      playlist_id: id,
      revision: Number(expectedRevision ?? 1) + 1,
      operation_id: null,
      inserted_count: 0,
      skipped_count: 0,
      removed_count: 0,
      moved_count: 0,
      inserted_entry_ids: [],
      summary: null,
      entries: [],
      extra_tracks: [],
    }),
    reveal_in_file_manager: () => ({ revealed: 0, errors: ["Browser preview cannot open file manager"] }),
    inspect_track_properties: () => ({
      items: [],
      summary: {
        total_entries: 0,
        unique_files: 0,
        existing_files: 0,
        missing_files: 0,
        total_size_bytes: 0,
        total_duration_ms: 0,
        unique_folders: 0,
        codecs: {},
      },
    }),
    list_recently_played: () =>
      tracks.slice(0, 12).map((t, idx) => ({
        track_id: t.id,
        started_at: new Date(Date.now() - idx * 240_000).toISOString(),
        listen_mode: idx % 3 === 0 ? "library" : idx % 3 === 1 ? "omakase" : "radio",
        listened_ms: Math.min(t.duration_ms ?? 95_000, 95_000),
        completion_ratio: 0.65,
      })),
    load_cover_atlas: ({ atlasId }) => {
      let atlas = atlasCache.get(atlasId);
      if (!atlas) atlasCache.set(atlasId, (atlas = makeAtlas(atlasId)));
      return atlas;
    },
    load_umap_points: () => {
      const centers = Array.from({ length: 12 }, (_, i) => {
        const a = (i / 12) * Math.PI * 2;
        const r = 3.2 + (i % 3) * 1.4;
        return [6 + Math.cos(a) * r, (i % 4 - 1.5) * 2.1, 8 + Math.sin(a) * r];
      });
      return tracks.map((t, i) => {
        const c = centers[(t.genre ? t.genre.charCodeAt(0) : i) % centers.length];
        const jx = (rand() - 0.5) * 2.4;
        const jy = (rand() - 0.5) * 2.0;
        const jz = (rand() - 0.5) * 2.4;
        return { id: t.id, x: c[0] + jx, y: c[1] + jy, z: c[2] + jz };
      });
    },
    load_waveform_peaks: ({ trackId }) => {
      let h = 1;
      for (const ch of String(trackId ?? "")) h = (h * 31 + ch.charCodeAt(0)) | 0;
      const nBins = 512;
      const out = new Int8Array(nBins * 2);
      for (let i = 0; i < nBins; i++) {
        const env = Math.min(1, i / 20, (nBins - 1 - i) / 28);
        const mod = 0.3 + 0.7 * Math.abs(Math.sin(i * 0.09 + (h & 255)) * Math.cos(i * 0.023 + (h >>> 4)));
        const peak = Math.max(4, Math.min(127, Math.round(env * mod * 124)));
        out[i * 2] = -peak;
        out[i * 2 + 1] = peak;
      }
      return out.buffer;
    },
    get_diagnostics: (): Diagnostics => ({
      anomalies: [
        { id: 1, track_id: 412, kind: "clipping", detail: "true peak +0.4 dBTP", detected_at: "2026-11-30T21:04:00Z" },
        { id: 2, track_id: 9077, kind: "cue_mismatch", detail: "cue end beyond file length by 588 frames", detected_at: "2026-12-01T08:12:00Z" },
        { id: 3, track_id: 15002, kind: "fake_lossless", detail: "spectral cutoff 16 kHz in 24/96 file", detected_at: "2026-12-02T17:40:00Z" },
      ],
      taste_gaps: [],
      engine: { ...status },
      core: { reachable: false, ws_connected: false, last_sync: null, last_sync_at: null, last_error: "preview mode: music-core not contacted" },
      catalog: { path: "D:\\Music_Index\\catalog.sqlite", mode: "preview", tracks: tracks.length },
      telemetry: { path: "D:\\Music_Index\\telemetry.sqlite", journal_mode: "preview" },
      log: [],
    }),
    play_track: ({ trackId, autoplay, omakaseSession }) => {
      start(trackId, omakaseSession ?? null);
      if (autoplay === false) {
        status.playing = false;
        publish();
      }
    },
    queue_next: ({ trackId }) => {
      queued = trackId ?? null;
    },
    transport: ({ action }) => {
      if (status.track_id == null) return;
      if (action === "stop") {
        status.playing = false;
        status.track_id = null;
      } else status.playing = action === "play" ? true : action === "pause" ? false : !status.playing;
      publish();
    },
    seek: ({ positionMs }) => {
      if (radio.active) {
        seekRadioDeck(radio.active_deck, Number(positionMs));
        return;
      }
      status.position_ms = Math.min(positionMs, status.duration_ms ?? 0);
      if (status.track_id != null)
        emit("audio://position", { trackId: status.track_id, positionMs: status.position_ms, durationMs: status.duration_ms ?? 0 });
    },
    set_volume: ({ volume }) => {
      status.volume = volume;
      publish();
    },
    set_pitch: ({ pitch }) => {
      status.pitch = Math.round(pitch * 10) / 10;
      publish();
    },
    set_dac_lock: ({ locked }) => {
      status.dac_locked = locked;
      const t = status.track_id != null ? byId.get(status.track_id) : null;
      status.container = locked ? (t?.bit_depth === 16 ? "16/16" : "32/24") : "32f";
      publish();
    },
    set_stem_gains: () => {},
    set_stem_strip_open: () => {},
    preview_track: () => {},
    stop_preview: () => {},
    engine_status: () => ({ ...status, mode: mode() }),
    list_audio_devices: () => [
      { name: "Preview (no audio output)", is_default: true, is_virtual: false },
      { name: "USB DAC (Preview)", is_default: false, is_virtual: false },
      { name: "VB-Audio Virtual Cable (Preview)", is_default: false, is_virtual: true },
    ],
    set_audio_device: ({ device }) => {
      status.preferred_device = device ?? null;
      status.device = device || "Preview (no audio output)";
      publish();
    },
    get_stem_cache_stats: () => ({
      path: appConfig.stems_root ?? "D:\\Music_Stems",
      bytes: 1_200_000_000,
      cap_bytes: (appConfig.stem_cache_cap_gb || 2) * 1024 * 1024 * 1024,
      file_count: 20,
    }),
    prune_stem_cache: ({ clearAll }) => ({
      path: appConfig.stems_root ?? "D:\\Music_Stems",
      bytes: clearAll ? 0 : Math.min(1_200_000_000, (appConfig.stem_cache_cap_gb || 2) * 1024 * 1024 * 1024),
      cap_bytes: (appConfig.stem_cache_cap_gb || 2) * 1024 * 1024 * 1024,
      file_count: clearAll ? 0 : 20,
    }),
    rate_track: ({ trackId, stars }) => {
      const t = byId.get(trackId);
      if (t) t.rating = stars ?? null;
    },
    surprise_me: ({ exclude, candidateIds }) => {
      const allow = Array.isArray(candidateIds) && candidateIds.length ? new Set<string>(candidateIds) : null;
      const pool = tracks.filter(
        (t) => t.id !== exclude && !(t.rating != null && t.rating <= 0.5) && (!allow || allow.has(t.id)),
      );
      if (!pool.length) return null;
      let best = pool[0];
      for (let i = 0; i < 40; i++) {
        const c = pick(pool);
        if ((c.taste_prior ?? 0) * (c.play_count === 0 ? 3 : 1) > (best.taste_prior ?? 0)) best = c;
      }
      const session_id = crypto.randomUUID();
      start(best.id, session_id);
      return { session_id, track_id: best.id, prior_score: best.taste_prior ?? 0.5 };
    },
    reveal_omakase: () => status.track_id,
    rate_omakase: ({ stars }) => {
      const t = status.track_id != null ? byId.get(status.track_id) : null;
      if (t) t.rating = stars;
    },
    stage_roulette: ({ trackId, kind, startMs, endMs }) => {
      const id = crypto.randomUUID();
      const t = byId.get(trackId);
      const bpm = t?.bpm || 120;
      const barMs = 240_000 / Math.max(45, bpm);
      const sb = startMs != null ? Math.max(0, Math.floor(startMs / barMs)) : 0;
      const eb =
        startMs != null && endMs != null && endMs > startMs
          ? sb + Math.max(1, Math.round((endMs - startMs) / barMs))
          : sb + 8;
      previewStaged.unshift({
        item_id: id,
        track_id: trackId,
        start_bar: sb,
        end_bar: eb,
        start_ms: startMs ?? null,
        end_ms: endMs ?? null,
        lane_hint: kind || "track",
        created_at: new Date().toISOString(),
      });
      return id;
    },
    list_staged_roulette: () => previewStaged.slice(),
    remove_staged_roulette: ({ itemId }) => {
      const idx = previewStaged.findIndex((x) => x.item_id === itemId);
      if (idx >= 0) previewStaged.splice(idx, 1);
    },
    update_staged_lane: () => {},
    list_roulette_packs: () => [],
    play_local_pack_audio: () => {},
    open_pack_in_shell: () => {},
    search_loops: () => ({ status: "ok", count: 0, loops: [] }),
    request_stems: () => ({ job_id: crypto.randomUUID(), status: "failed", mode: "staged", track_id: null, stem: "drums", result: null, error: "preview mode" }),
    get_stem_job: () => ({ job_id: "", status: "failed", mode: "staged", track_id: null, stem: "drums", result: null, error: "preview mode" }),
    track_neighbors: ({ trackId, k }) => {
      const idx = tracks.findIndex((t) => t.id === String(trackId));
      const base = idx >= 0 ? idx : 0;
      const n = Math.min(k ?? 8, 12);
      const out: SearchHit[] = [];
      for (let i = 1; i <= n && out.length < n; i++) {
        const t = tracks[(base + i * 17) % tracks.length];
        if (t && t.id !== String(trackId)) {
          out.push({ track_id: t.id, score: Math.round((0.93 - i * 0.03) * 1000) / 1000 });
        }
      }
      return out;
    },
    hybrid_search_crate: ({ seedTrackId, filter, limit }): HybridTrackHit[] => {
      const n = Math.min(limit ?? 16, 24);
      const out: HybridTrackHit[] = [];
      for (const t of tracks) {
        if (out.length >= n) break;
        if (seedTrackId && t.id === seedTrackId) continue;
        if (filter.unplayed_only && t.play_count > 0) continue;
        if (filter.min_bpm != null && (t.bpm == null || t.bpm < filter.min_bpm)) continue;
        if (filter.max_bpm != null && (t.bpm == null || t.bpm > filter.max_bpm)) continue;
        if (filter.genre && (t.genre ?? "").toLowerCase() !== filter.genre.toLowerCase()) continue;
        if (filter.scene && (t.scene ?? "").toLowerCase() !== filter.scene.toLowerCase()) continue;
        if (filter.artist && t.artist.toLowerCase() !== filter.artist.toLowerCase()) continue;
        if (filter.album && t.album.toLowerCase() !== filter.album.toLowerCase()) continue;
        const chips = [];
        if (t.musical_key) chips.push({ kind: "harmonic", label: `${t.musical_key} match`, weight: 0.8 });
        if (t.play_count === 0) chips.push({ kind: "sidecar", label: "unheard gem", weight: 0.6 });
        out.push({
          track_id: t.id,
          score: Math.round((0.91 - out.length * 0.02) * 1000) / 1000,
          provenance: chips.slice(0, 3),
          unheard: t.play_count === 0,
          delta_camelot: t.musical_key ? 0 : null,
        });
      }
      return out;
    },
    local_sidecar_status: (): LocalSidecarStatus => ({
      loaded: false,
      num_slots: 0,
      num_vecs: 0,
      hot_ram_bytes: 0,
      mapped_tracks: 0,
    }),
    get_taste_head_status: (): TasteHeadStatus => ({
      active: false,
      paused: previewTastePaused,
      event_count: previewTasteEvents,
      min_events_gate: 25,
      ramp_full_events: 75,
      alpha: previewTastePaused || previewTasteEvents < 25 ? 0 : Math.min(1, (previewTasteEvents - 25) / 50),
      anchor_count: Math.min(previewTasteEvents, 2048),
      encoder_matched: true,
      file_bytes: 0,
    }),
    set_taste_head_paused: ({ paused }): TasteHeadStatus => {
      previewTastePaused = Boolean(paused);
      return {
        active: !previewTastePaused && previewTasteEvents >= 25,
        paused: previewTastePaused,
        event_count: previewTasteEvents,
        min_events_gate: 25,
        ramp_full_events: 75,
        alpha: previewTastePaused || previewTasteEvents < 25 ? 0 : Math.min(1, (previewTasteEvents - 25) / 50),
        anchor_count: Math.min(previewTasteEvents, 2048),
        encoder_matched: true,
        file_bytes: 0,
      };
    },
    reset_taste_head: (): TasteHeadStatus => {
      previewTasteEvents = 0;
      return {
        active: false,
        paused: previewTastePaused,
        event_count: 0,
        min_events_gate: 25,
        ramp_full_events: 75,
        alpha: 0,
        anchor_count: 0,
        encoder_matched: true,
        file_bytes: 0,
      };
    },
    record_taste_feedback: (): TasteHeadStatus => {
      if (!previewTastePaused) previewTasteEvents += 1;
      return {
        active: !previewTastePaused && previewTasteEvents >= 25,
        paused: previewTastePaused,
        event_count: previewTasteEvents,
        min_events_gate: 25,
        ramp_full_events: 75,
        alpha: previewTastePaused || previewTasteEvents < 25 ? 0 : Math.min(1, (previewTasteEvents - 25) / 50),
        anchor_count: Math.min(previewTasteEvents, 2048),
        encoder_matched: true,
        file_bytes: 0,
      };
    },
    semantic_search: ({ query, k }) => {
      let h = 0;
      for (const ch of String(query)) h = (h * 31 + ch.charCodeAt(0)) | 0;
      return Array.from({ length: Math.min(k ?? 20, 12) }, (_, i) => ({
        track_id: tracks[Math.abs(h * (i + 7)) % tracks.length].id,
        score: Math.round((0.92 - i * 0.03) * 1000) / 1000,
      }));
    },
    geodesic: ({ from, to, hops }) => {
      const targetLen = Math.max(2, (hops ?? 7) + 1);
      const out: string[] = [String(from)];
      const used = new Set<string>([String(from), String(to)]);
      while (out.length < targetLen - 1) {
        const cand = String(1 + Math.floor(rand() * tracks.length));
        if (!used.has(cand)) {
          used.add(cand);
          out.push(cand);
        }
      }
      out.push(String(to));
      return out;
    },
    core_sync: () => ({ preview: true }),
    core_status: () => ({ reachable: false, ws_connected: false, last_sync: null, last_sync_at: null, last_error: "preview" }),
    core_health: (): CoreHealth => ({
      status: "ok",
      tracks: tracks.length,
      releases: 0,
      semantic_ready: false,
      sync: { state: "idle", files_scanned: 0, delta_files: 0, started_at: null, finished_at: null, last_error: null },
      enrich: { running: false, pending: 0, last_run_at: null, last_processed: 0, last_added: 0, deferred_gpu_busy: false, last_error: null },
    }),
    core_enrich_delta: (): CoreEnrichTriggerResponse => ({
      status: "ok",
      triggered: false,
      enrich: { running: false, pending: 0, last_run_at: null, last_processed: 0, last_added: 0, deferred_gpu_busy: false, last_error: null },
    }),
    list_radio_crates: () => {
      const count = <K extends "scene" | "label" | "genre">(k: K) => {
        const m = new Map<string, { count: number; unheard: number }>();
        for (const t of tracks) {
          const v = t[k];
          if (!v) continue;
          const e = m.get(v) ?? { count: 0, unheard: 0 };
          e.count++;
          if (t.play_count === 0) e.unheard++;
          m.set(v, e);
        }
        return [...m.entries()].sort((a, b) => b[1].count - a[1].count);
      };
      return {
        scenes: count("scene").map(([id, e]) => ({ id, label: id, count: e.count })),
        labels: count("label").map(([id, e]) => ({ id, label: id, count: e.count })),
        cohorts: count("genre").map(([id, e]) => ({ id, label: `${id} binge`, count: e.count, unheard_count: e.unheard })),
      };
    },
    radio_start: ({ params }) => {
      radio.params = { ...RADIO_DEFAULTS, ...(params ?? {}) };
      radio.queue = [];
      radio.played = [];
      radio.deck_a = emptyDeck();
      radio.deck_b = emptyDeck();
      radio.active_deck = "A";
      radio.crossfader = 0;
      radio.bass_owner = "A";
      radio.auto_mix = true;
      radio.chop_active = false;
      glide = null;
      buildRadioPool(radio.params);
      const a = nextRadioItem();
      if (a) radio.deck_a = mkRadioDeck(a);
      loadCued();
      radio.active = true;
      radio.playing = true;
      radio.planner = "preview";
      status.playing = true;
      status.mode = "32f DJ";
      if (a) trackStarted({ trackId: a.track_id, title: a.title, artist: a.artist, outputMode: "32f DJ", omakaseSession: null });
      syncRadioStatus();
      publishRadio();
    },
    radio_stop: () => {
      radio.active = false;
      radio.playing = false;
      glide = null;
      publishRadio();
      status.playing = false;
      publish();
    },
    radio_update_params: ({ params }) => {
      const prev = radio.params;
      radio.params = { ...RADIO_DEFAULTS, ...params };
      if (prev.crate_type !== radio.params.crate_type || prev.crate_value !== radio.params.crate_value || prev.seed_track_id !== radio.params.seed_track_id) {
        buildRadioPool(radio.params);
        radio.queue = [];
      } else {
        radio.queue = radio.queue.map((it) => {
          const t = byId.get(it.track_id);
          return t ? mkRadioItem(t, radio.params) : it;
        });
      }
      replenishRadio();
      publishRadio();
    },
    radio_deck_control: ({ action }) => {
      const act = action as RadioDeckAction;
      if (!radio.active) return;
      const deckOf = (d: string) => (d === "B" ? radio.deck_b : radio.deck_a);
      switch (act.action) {
        case "set_pitch": {
          const d = deckOf(act.deck);
          d.pitch_pct = Math.max(-33, Math.min(16, act.pitch_pct));
          d.effective_bpm = effBpm(d);
          d.semitones = semis(d.pitch_pct);
          d.shifted_key = camelotShift(d.base_key, d.semitones);
          break;
        }
        case "toggle_half_time": {
          const d = deckOf(act.deck);
          d.half_time = !d.half_time;
          d.effective_bpm = effBpm(d);
          break;
        }
        case "toggle_hold_a":
          activeDeck().hold = !activeDeck().hold;
          break;
        case "toggle_hold":
          deckOf(act.deck).hold = !deckOf(act.deck).hold;
          break;
        case "set_crossfader":
          radio.auto_mix = false;
          glide = null;
          radio.crossfader = Math.max(0, Math.min(1, act.value));
          radio.bass_owner = radio.crossfader >= 0.5 ? "B" : "A";
          break;
        case "set_auto_mix":
          radio.auto_mix = act.enabled;
          if (act.enabled && !glide) {
            radio.crossfader = radio.active_deck === "B" ? 1 : 0;
            radio.bass_owner = radio.active_deck;
          }
          break;
        case "set_bass_owner":
          radio.bass_owner = act.deck;
          break;
        case "trigger_chop":
          chopUntil = performance.now() + (60000 / Math.max(40, activeDeck().effective_bpm || 90)) * Math.max(0.5, Math.min(2, act.beats ?? 1)) * 2;
          radio.chop_active = true;
          break;
        case "drop_next":
          radio.auto_mix = true;
          startGlide(700);
          break;
        case "dislike_cut": {
          const tid = act.track_id ?? activeDeck().track_id;
          const t = tid ? byId.get(tid) : null;
          if (t) t.rating = 0.5;
          radio.auto_mix = true;
          startGlide(700);
          break;
        }
        case "set_auto_chop":
          // Live toggle — the arc queue is left untouched (no params rebuild).
          radio.params = { ...radio.params, auto_chop: act.enabled };
          if (!act.enabled) {
            chopUntil = 0;
            radio.chop_active = false;
          }
          break;
        case "seek_deck":
          seekRadioDeck(act.deck, act.position_ms);
          return;
        case "eject_queue":
          radio.queue.splice(act.index, 1);
          replenishRadio();
          break;
        case "reroll_b":
        case "reroll_cued":
          if (!glide) loadCued();
          break;
      }
      publishRadio();
    },
    load_radio_peaks: ({ trackId }) => rp54Peaks(String(trackId)),
    radio_status: () => structuredClone(radio),
    get_app_config: () => appConfigPayload(),
    save_app_config: ({ config }) => {
      // Rust merges the partial config into the saved one (container `#[serde(default)]`).
      appConfig = { ...appConfig, ...config };
      return appConfigPayload();
    },
    pick_music_folder: () => null,
    start_library_scan: () => undefined,
    get_scan_status: () => false,
    detect_ai_readiness: (): AiReadiness => ({
      platform: "windows",
      accelerator: "cuda",
      gpu_name: "Preview GPU",
      uv_available: true,
      core_detected: true,
      core_reachable: true,
      detected_core_dir: "C:\\Users\\demo\\music-core",
      ableton_detected: false,
      ableton_path: null,
      m4l_bridge_installed: false,
    }),
    detect_tailscale_status: (): TailscaleStatus => ({
      installed: false,
      ipv4: null,
      mobile_url: null,
    }),
    generate_core_token: (): string =>
      Array.from({ length: 64 }, () => Math.floor(Math.random() * 16).toString(16)).join(""),
    check_for_updates: (): UpdateInfo => ({
      current_version: "0.5.3",
      latest_version: null,
      update_available: false,
      can_auto_install: false,
      release_url: null,
      release_notes: null,
      note: "Browser preview",
    }),
    install_update: (): void => {
      throw "In-app updates are only available in the desktop app";
    },
    get_cuda_runtime_status: () => ({
      supported_platform: true,
      nvidia_gpu_name: "Preview GPU",
      installed: false,
      enabled: Boolean(appConfig.stem_gpu_cuda_enabled),
      active_provider: null,
      restart_required: false,
      installed_bytes: 0,
      pack_version: "ort-1.32.0-cu12-cudnn9",
      install_dir: "C:\\Users\\demo\\AppData\\Local\\music-deck\\runtime\\cuda",
      downloading: false,
      last_error: null,
    }),
    install_cuda_runtime: () => {
      throw "CUDA runtime download is only available in the desktop app";
    },
    cancel_cuda_runtime_install: () => undefined,
    remove_cuda_runtime: () => {
      appConfig.stem_gpu_cuda_enabled = false;
      return {
        supported_platform: true,
        nvidia_gpu_name: "Preview GPU",
        installed: false,
        enabled: false,
        active_provider: null,
        restart_required: false,
        installed_bytes: 0,
        pack_version: "ort-1.32.0-cu12-cudnn9",
        install_dir: "C:\\Users\\demo\\AppData\\Local\\music-deck\\runtime\\cuda",
        downloading: false,
        last_error: null,
      };
    },
    get_taste_profile: (): TasteProfile => ({
      top_artists: [],
      top_labels: [],
      top_genres: [],
      avoided_artists: [],
      signal_source: "catalog_cold_start",
      total_play_events: 0,
    }),
    scout_snapshot: (): ScoutSnapshot => ({
      items: [],
      wantlist: [],
      mutes: [],
      last_fetched_at: null,
      refreshing: false,
    }),
    scout_refresh: (): ScoutSnapshot => ({
      items: [],
      wantlist: [],
      mutes: [],
      last_fetched_at: new Date().toISOString(),
      refreshing: false,
    }),
    scout_rabbit_hole: (): ScoutSnapshot => ({
      items: [],
      wantlist: [],
      mutes: [],
      last_fetched_at: new Date().toISOString(),
      refreshing: false,
    }),
    scout_play_preview: () => {
      throw "Preview streaming requires the desktop app";
    },
    scout_dismiss_item: () => undefined,
    scout_mute_entity: (): ScoutSnapshot => ({
      items: [],
      wantlist: [],
      mutes: [],
      last_fetched_at: null,
      refreshing: false,
    }),
    scout_unmute_entity: () => [],
    scout_wantlist_add: () => [],
    scout_wantlist_remove: () => [],
    open_external_url: () => undefined,
    pick_move_sources: () => [],
    preview_move_to_library: ({ destinationRoot, template }): MovePreviewResult => ({
      destination_root: destinationRoot,
      template,
      items: [],
      ready_count: 0,
      conflict_count: 0,
      blocked_count: 0,
      duplicate_count: 0,
      upgrade_count: 0,
      total_bytes: 0,
      same_volume: true,
      required_bytes: 0,
    }),
    execute_move_to_library: (): MoveExecuteResponse => ({
      moved_tracks: [],
      relinked_playlist_entries: 0,
      undo_available: true,
      operation_id: "preview-op",
      moved: 0,
      skipped: 0,
      failed: 0,
      pruned_dirs: 0,
      moved_pairs: [],
      locked_sources: [],
      errors: [],
      cancelled: false,
      recovery_needed: false,
    }),
    cancel_move_to_library: () => true,
    tagger_search: (): TagSearchResponse => ({
      artist: "", album: "", file_count: 0, candidates: [], discogs_enabled: false, errors: [],
    }),
    tagger_apply: (): TagApplyResult => ({
      operation_id: "preview-op", applied: 0, skipped: 0, failed: 0, undo_available: false, changed_paths: [], errors: [], halted: false,
    }),
    tagger_undo: (): TagApplyResult => ({
      operation_id: "preview-op", applied: 0, skipped: 0, failed: 0, undo_available: false, changed_paths: [], errors: [], halted: false,
    }),
    tagger_undo_candidates: (): TagUndoCandidate[] => [],
    tagger_release: () => {
      throw "Release lookups require the desktop app";
    },
    tagger_preview: ({ release }): TagPreview => ({ release, files: [], unmatched_tracks: release.tracks.length }),
    discogs_token_status: () => discogsToken !== null,
    discogs_token_set: ({ token }) => {
      const t = token.trim();
      if (!t) throw "Discogs token is empty";
      discogsToken = t;
      return true;
    },
    discogs_token_clear: () => {
      discogsToken = null;
    },
    discogs_token_test: () => {
      if (discogsToken === null) throw "No Discogs token saved";
      throw "Discogs lookups require the desktop app";
    },
    undo_move_to_library: (): MoveExecuteResult => ({
      undo_available: true,
      operation_id: "preview-op",
      moved: 0,
      skipped: 0,
      failed: 0,
      pruned_dirs: 0,
      moved_pairs: [],
      locked_sources: [],
      errors: [],
      cancelled: false,
      recovery_needed: false,
    }),
    scan_incoming_folders: (): IncomingScanResult => ({
      folders: [],
      tracks: [],
      album_count: 0,
    }),
    set_incoming_folders: ({ folders }) => (folders as string[]) ?? [],
    move_to_recycle_bin: ({ pathsToTrash }): RecycleBinResult => ({
      trashed: (pathsToTrash as string[]) ?? [],
      skipped: [],
      errors: [],
    }),
    get_shell_menu_status: (): ShellMenuStatus => ({
      enabled: false,
      supported: false,
      platform: "browser",
      detail: "Browser preview — context menu requires the desktop app",
    }),
    set_shell_menu_enabled: (): ShellMenuStatus => ({
      enabled: false,
      supported: false,
      platform: "browser",
      detail: "Browser preview — context menu requires the desktop app",
    }),
    drain_shell_ingress: () => [],
  };

  return {
    async call<K extends keyof Commands>(cmd: K, ...[args]: CallArgs<K>): Promise<Commands[K]["ret"]> {
      const h = handlers[cmd] as Handler<K> | undefined;
      // Tauri rejects with the error string, not an Error; mirror that so UI error paths match.
      if (!h) throw `preview backend: unknown command ${cmd}`;
      await new Promise((r) => setTimeout(r, 0));
      return await h((args ?? {}) as Commands[K]["args"]);
    },
    async on<K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void): Promise<Unlisten> {
      const set = listeners.get(event) ?? new Set<(p: unknown) => void>();
      listeners.set(event, set);
      set.add(cb as (p: unknown) => void);
      return () => set.delete(cb as (p: unknown) => void);
    },
  };
}
