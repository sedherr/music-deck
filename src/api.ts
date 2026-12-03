// Typed Tauri IPC wrappers.
//
// Inside Tauri every call goes to the Rust backend (which owns the DAC — there is no
// <audio> / AudioContext anywhere in this frontend). In a plain browser (`npm run dev`
// without Tauri) a deterministic preview backend stands in so the UI can be developed
// and reviewed; it simulates transport state only and never produces sound.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export const IS_TAURI = "__TAURI_INTERNALS__" in window;

export type Stars = number;

export interface Track {
  id: string;
  path: string;
  title: string;
  artist: string;
  album: string;
  album_artist: string | null;
  track_no: number | null;
  year: number | null;
  genre: string | null;
  scene: string | null;
  label: string | null;
  moniker: string | null;
  creator: string | null;
  duration_ms: number | null;
  sample_rate: number | null;
  bit_depth: number | null;
  channels: number | null;
  codec: string | null;
  bpm: number | null;
  musical_key: string | null;
  dr: number | null;
  rg_track_gain: number | null;
  rg_track_peak: number | null;
  cue_start_sample: number | null;
  cue_end_sample: number | null;
  script_variants_json: string | null;
  atlas_id: number | null;
  atlas_uv: [number, number, number, number] | null;
  taste_prior: number | null;
  release_id: string | null;
  nearest_neg_pole_sim: number | null;
  play_count: number;
  rating: Stars | null;
}

export interface UmapPoint {
  id: string;
  x: number;
  y: number;
  z: number;
}

export type OutputMode = "Shared" | "Bit-Perfect" | "DSP Pitch";

export interface EngineStatus {
  playing: boolean;
  track_id: string | null;
  mode: OutputMode;
  codec: string | null;
  lossless: boolean;
  sample_rate: number | null;
  bit_depth: number | null;
  channels: number | null;
  container: string | null;
  device: string | null;
  dac_locked: boolean;
  volume: number;
  pitch: number;
  position_ms: number;
  duration_ms: number | null;
  note: string | null;
  omakase_session: string | null;
}

export interface Playlist {
  id: string;
  name: string;
  track_ids: string[];
  unresolved: number;
}

export interface SearchHit {
  track_id: string;
  score: number | null;
}

export interface OmakasePick {
  session_id: string;
  track_id: string;
  prior_score: number;
}

export interface CoreStatus {
  reachable: boolean;
  ws_connected: boolean;
  last_sync: unknown;
  last_sync_at: string | null;
  last_error: string | null;
}

export interface Diagnostics {
  anomalies: Record<string, unknown>[];
  engine: EngineStatus;
  core: CoreStatus;
  catalog: Record<string, unknown>;
  telemetry: Record<string, unknown>;
  log: { at: string; source: string; message: string }[];
}

export interface PositionEvent {
  trackId: string;
  positionMs: number;
  durationMs: number | null;
}

export interface TrackStartedEvent {
  trackId: string;
  outputMode: OutputMode;
  omakaseSession: string | null;
}

export interface TrackEndedEvent {
  trackId: string;
  listenedMs: number;
  durationMs: number;
  completed: boolean;
}

export interface EventMap {
  "audio://status": EngineStatus;
  "audio://position": PositionEvent;
  "audio://track-started": TrackStartedEvent;
  "audio://track-ended": TrackEndedEvent;
  "audio://spectrum": number[];
  "audio://media-key": "next" | "previous" | "toggle";
  "audio://error": string;
  "core://event": unknown;
  "core://sync": unknown;
  "core://status": CoreStatus;
  "core://error": string;
}

export type Unlisten = () => void;

// ---------------------------------------------------------------------------- backend

interface Backend {
  call<T>(cmd: string, args?: Record<string, unknown>): Promise<T>;
  on<K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void): Promise<Unlisten>;
}

const tauriBackend: Backend = {
  call: <T,>(cmd: string, args?: Record<string, unknown>) => invoke<T>(cmd, args),
  on: <K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void) =>
    listen<EventMap[K]>(event, (e) => cb(e.payload)),
};

const backend: Backend = IS_TAURI ? tauriBackend : createPreviewBackend();

export const on = backend.on;

export const api = {
  listTracks: () => backend.call<Track[]>("list_tracks"),
  listScenes: () => backend.call<Record<string, unknown>[]>("list_scenes"),
  listPlaylists: () => backend.call<Playlist[]>("list_playlists"),
  loadCoverAtlas: (atlasId: number, mip?: 0 | 1 | 2) =>
    backend.call<ArrayBuffer>("load_cover_atlas", { atlasId, mip: mip ?? null }),
  loadUmapPoints: () => backend.call<UmapPoint[]>("load_umap_points"),
  loadWaveformPeaks: (trackId: string) => backend.call<ArrayBuffer>("load_waveform_peaks", { trackId }),
  diagnostics: () => backend.call<Diagnostics>("get_diagnostics"),

  playTrack: (trackId: string, opts: { autoplay?: boolean; omakaseSession?: string } = {}) =>
    backend.call<void>("play_track", { trackId, autoplay: opts.autoplay ?? true, omakaseSession: opts.omakaseSession ?? null }),
  queueNext: (trackId: string | null) => backend.call<void>("queue_next", { trackId }),
  transport: (action: "play" | "pause" | "toggle" | "stop") => backend.call<void>("transport", { action }),
  seek: (positionMs: number) => backend.call<void>("seek", { positionMs: Math.max(0, Math.round(positionMs)) }),
  setVolume: (volume: number) => backend.call<void>("set_volume", { volume }),
  setPitch: (pitch: number) => backend.call<void>("set_pitch", { pitch }),
  setDacLock: (locked: boolean) => backend.call<void>("set_dac_lock", { locked }),
  previewTrack: (trackId: string, startRatio = 0.35) =>
    backend.call<void>("preview_track", { trackId, startRatio }),
  stopPreview: () => backend.call<void>("stop_preview"),
  engineStatus: () => backend.call<EngineStatus>("engine_status"),

  rateTrack: (trackId: string, stars: Stars | null) => backend.call<void>("rate_track", { trackId, stars }),
  surpriseMe: (exclude: string | null) => backend.call<OmakasePick | null>("surprise_me", { exclude }),
  revealOmakase: (sessionId: string) => backend.call<string | null>("reveal_omakase", { sessionId }),
  rateOmakase: (sessionId: string, stars: Stars) => backend.call<void>("rate_omakase", { sessionId, stars }),
  stageRoulette: (trackId: string, kind: "track" | "loop" = "track", startMs: number | null = null, endMs: number | null = null) =>
    backend.call<string>("stage_roulette", { trackId, kind, startMs, endMs }),

  semanticSearch: (query: string, k = 40) => backend.call<SearchHit[]>("semantic_search", { query, k }),
  geodesic: (from: string, to: string, hops = 8, avoidNegativePoles = true) =>
    backend.call<string[]>("geodesic", { from, to, hops, avoidNegativePoles }),
  coreSync: () => backend.call<unknown>("core_sync"),
  coreStatus: () => backend.call<CoreStatus>("core_status"),
};

// ---------------------------------------------------------------------------- preview

/** Browser-only stand-in. Deterministic data, simulated transport, no audio output. */
function createPreviewBackend(): Backend {
  const listeners = new Map<string, Set<(p: unknown) => void>>();
  const emit = (event: string, payload: unknown) => listeners.get(event)?.forEach((cb) => cb(payload));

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
        play_count: unheard ? 0 : Math.floor(rand() * 40),
        rating: rand() < 0.03 ? 5 : rand() < 0.01 ? 0.5 : null,
      });
    }
  }
  const byId = new Map(tracks.map((t) => [t.id, t]));
  const playlists: Playlist[] = ["Late Night Screw", "Sample Diggin'", "Rainy Bristol", "Gym Phonk", "Ableton Jar"].map((name, i) => ({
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
    dac_locked: false,
    volume: 0.8,
    pitch: 0,
    position_ms: 0,
    duration_ms: null,
    note: "Browser preview — transport is simulated; the Rust engine owns real playback.",
    omakase_session: null,
  };
  let queued: string | null = null;
  let bands = new Array(12).fill(0);

  const mode = (): OutputMode => (status.dac_locked ? "Bit-Perfect" : status.pitch !== 0 ? "DSP Pitch" : "Shared");
  const publish = () => {
    status.mode = mode();
    emit("audio://status", { ...status });
  };
  const start = (tid: string, session: string | null) => {
    const t = byId.get(tid);
    if (!t) throw new Error(`track ${tid} not found`);
    if (status.track_id != null) {
      emit("audio://track-ended", { trackId: status.track_id, listenedMs: status.position_ms, durationMs: status.duration_ms ?? 0, completed: false });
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
    emit("audio://track-started", { trackId: tid, outputMode: mode(), omakaseSession: session });
    publish();
  };

  setInterval(() => {
    if (!status.playing || status.track_id == null) return;
    status.position_ms += 100 * (status.dac_locked ? 1 : 1 + status.pitch / 100);
    const dur = status.duration_ms ?? 0;
    if (status.position_ms >= dur) {
      emit("audio://track-ended", { trackId: status.track_id, listenedMs: dur, durationMs: dur, completed: true });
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

  const handlers: Record<string, (a: Record<string, any>) => unknown> = {
    list_tracks: () => tracks.map((t) => ({ ...t })),
    list_scenes: () => scenes.map((name, i) => ({ id: i + 1, name })),
    list_playlists: () => playlists,
    load_cover_atlas: ({ atlasId }) => {
      if (!atlasCache.has(atlasId)) atlasCache.set(atlasId, makeAtlas(atlasId));
      return atlasCache.get(atlasId);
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
    load_waveform_peaks: () => new ArrayBuffer(0),
    get_diagnostics: (): Diagnostics => ({
      anomalies: [
        { id: 1, track_id: 412, kind: "clipping", detail: "true peak +0.4 dBTP", detected_at: "2026-11-30T21:04:00Z" },
        { id: 2, track_id: 9077, kind: "cue_mismatch", detail: "cue end beyond file length by 588 frames", detected_at: "2026-12-01T08:12:00Z" },
        { id: 3, track_id: 15002, kind: "fake_lossless", detail: "spectral cutoff 16 kHz in 24/96 file", detected_at: "2026-12-02T17:40:00Z" },
      ],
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
      status.position_ms = Math.min(positionMs, status.duration_ms ?? 0);
      emit("audio://position", { trackId: status.track_id, positionMs: status.position_ms, durationMs: status.duration_ms });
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
    preview_track: () => {
      if (status.dac_locked) throw new Error("DAC_LOCKED");
    },
    stop_preview: () => {},
    engine_status: () => ({ ...status, mode: mode() }),
    rate_track: ({ trackId, stars }) => {
      const t = byId.get(trackId);
      if (t) t.rating = stars;
    },
    surprise_me: ({ exclude }) => {
      const pool = tracks.filter((t) => t.id !== exclude && !(t.rating != null && t.rating <= 0.5));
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
    stage_roulette: () => crypto.randomUUID(),
    semantic_search: ({ query, k }) => {
      let h = 0;
      for (const ch of String(query)) h = (h * 31 + ch.charCodeAt(0)) | 0;
      return Array.from({ length: Math.min(k ?? 20, 12) }, (_, i) => ({
        track_id: 1 + (Math.abs(h * (i + 7)) % tracks.length),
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
  };

  return {
    async call<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
      const h = handlers[cmd];
      if (!h) throw new Error(`preview backend: unknown command ${cmd}`);
      await new Promise((r) => setTimeout(r, 0));
      return (await h(args as Record<string, any>)) as T;
    },
    async on<K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void): Promise<Unlisten> {
      const set = listeners.get(event) ?? new Set<(p: unknown) => void>();
      listeners.set(event, set);
      set.add(cb as (p: unknown) => void);
      return () => set.delete(cb as (p: unknown) => void);
    },
  };
}
