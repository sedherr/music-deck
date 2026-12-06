// App-wide state: library, play queue, engine status and Blind Omakase session.

import { api, on, type CoreStatus, type EngineStatus, type RadioStatePayload, type Track } from "./api";
import { createLatestRunner, uiPrefs } from "./dom";

export type DaemonState =
  | { status: "disconnected"; retryInMs: number; lastError: string | null }
  | { status: "connecting"; attempt: number }
  | { status: "online"; wsConnected: boolean; lastSyncAt: string | null };

export interface OmakaseState {
  sessionId: string;
  trackId: string;
  revealed: boolean;
}

export type StoreEvent = "tracks" | "tracks-meta" | "status" | "position" | "nowplaying" | "optional-cols" | "radio" | "radio-seed" | "daemon";

class Store extends EventTarget {
  tracks: Track[] = [];
  byId = new Map<string, Track>();
  status: EngineStatus | null = null;
  positionMs = 0;
  durationMs: number | null = null;
  nowPlayingId: string | null = null;
  /** Metadata for non-catalog local audio (e.g., Sample Jar preview_mix.flac or solo stems). */
  ephemeralTrack: { id: string; title: string; artist: string; album: string } | null = null;
  queue: string[] = [];
  queueIndex = -1;
  omakase: OmakaseState | null = null;
  spectrum: number[] = new Array(12).fill(0);
  optionalCols = uiPrefs.load().optionalCols;
  radio: RadioStatePayload | null = null;
  daemon: DaemonState = { status: "connecting", attempt: 1 };
  /** Tracks currently visible (sorted/filtered) in the library table — used as the play queue. */
  visibleIds: string[] = [];

  emit(type: StoreEvent) {
    this.dispatchEvent(new Event(type));
  }

  sub(type: StoreEvent, cb: () => void): () => void {
    this.addEventListener(type, cb);
    return () => this.removeEventListener(type, cb);
  }

  get nowPlaying(): Track | null {
    return this.nowPlayingId != null ? this.byId.get(this.nowPlayingId) ?? null : null;
  }

  /** Always false: Surprise Me plays unplayed gems openly per settled /grill-me UX. */
  get blind(): boolean {
    return false;
  }
}

export const store = new Store();

export async function loadLibrary(): Promise<void> {
  const tracks = await api.listTracks();
  store.tracks = tracks;
  store.byId = new Map(tracks.map((t) => [t.id, t]));
  store.emit("tracks");
}

function syncQueueNext() {
  const n = store.queue[store.queueIndex + 1];
  api.queueNext(n ?? null).catch((e) => toast(String(e)));
}

const playbackRunner = createLatestRunner();
let daemonAttempt = 0;

export function applyCoreStatus(s: CoreStatus): void {
  if (s.reachable) {
    daemonAttempt = 0;
    store.daemon = { status: "online", wsConnected: s.ws_connected, lastSyncAt: s.last_sync_at };
  } else {
    const retryInMs = Math.min(30_000, 2000 * 2 ** Math.min(daemonAttempt, 4));
    store.daemon = { status: "disconnected", retryInMs, lastError: s.last_error };
  }
  store.emit("daemon");
}

export async function reconnectDaemon(): Promise<boolean> {
  daemonAttempt += 1;
  store.daemon = { status: "connecting", attempt: daemonAttempt };
  store.emit("daemon");
  try {
    await api.coreSync();
    const status = await api.coreStatus();
    applyCoreStatus(status);
    return status.reachable;
  } catch (e) {
    const retryInMs = Math.min(30_000, 2000 * 2 ** Math.min(daemonAttempt, 4));
    store.daemon = { status: "disconnected", retryInMs, lastError: String(e) };
    store.emit("daemon");
    return false;
  }
}

export async function playFrom(ids: string[], index: number): Promise<void> {
  if (!ids.length) return;
  const run = playbackRunner.next();
  store.queue = ids.slice();
  store.queueIndex = Math.max(0, Math.min(index, ids.length - 1));
  store.omakase = null;
  await api.playTrack(store.queue[store.queueIndex]).catch((e) => {
    if (run.isCurrent()) toast(String(e));
  });
  if (!run.isCurrent()) return;
  syncQueueNext();
}

/** Inserts `ids` right after the current queue position (and re-arms gapless next). */
export function enqueueAfterCurrent(ids: string[]) {
  if (store.queueIndex < 0) {
    void playFrom(ids, 0);
    return;
  }
  store.queue.splice(store.queueIndex + 1, 0, ...ids);
  syncQueueNext();
}

export async function next(): Promise<void> {
  if (store.status?.mode === "32f DJ") {
    const run = playbackRunner.next();
    await api.radioDeckControl({ action: "drop_next" }).catch((e) => {
      if (run.isCurrent()) toast(String(e), "error");
    });
    return;
  }
  if (store.queueIndex + 1 < store.queue.length) {
    const run = playbackRunner.next();
    store.queueIndex++;
    await api.playTrack(store.queue[store.queueIndex]).catch((e) => {
      if (run.isCurrent()) toast(String(e));
    });
    if (!run.isCurrent()) return;
    syncQueueNext();
  } else if (store.omakase) {
    await surpriseMe();
  }
}

export async function prev(): Promise<void> {
  const run = playbackRunner.next();
  if (store.positionMs > 3000 || store.queueIndex <= 0) {
    await api.seek(0).catch((e) => {
      if (run.isCurrent()) toast(String(e), "error");
    });
    return;
  }
  store.queueIndex--;
  await api.playTrack(store.queue[store.queueIndex]).catch((e) => {
    if (run.isCurrent()) toast(String(e), "error");
  });
  if (!run.isCurrent()) return;
  syncQueueNext();
}

export async function togglePlay(): Promise<void> {
  if (store.nowPlayingId == null) {
    const ids = store.visibleIds.length ? store.visibleIds : store.tracks.map((t) => t.id);
    await playFrom(ids, 0);
    return;
  }
  await api.transport("toggle").catch((e) => toast(String(e), "error"));
}

export async function surpriseMe(): Promise<void> {
  const run = playbackRunner.next();
  const pick = await api.surpriseMe(store.nowPlayingId).catch((e) => {
    if (run.isCurrent()) toast(String(e));
    return null;
  });
  if (!run.isCurrent() || !pick) return;
  store.omakase = { sessionId: pick.session_id, trackId: pick.track_id, revealed: true };
  store.queue = [pick.track_id];
  store.queueIndex = 0;
  store.emit("nowplaying");
}

export async function revealOmakase(): Promise<void> {
  if (!store.omakase || store.omakase.revealed) return;
  store.omakase.revealed = true;
  await api.revealOmakase(store.omakase.sessionId).catch(() => null);
  store.emit("nowplaying");
}

/** Thumbs: 5.0★ / 0.5★, toggling off clears. Omakase ratings go through the session. */
export async function rate(kind: "up" | "down"): Promise<void> {
  try {
    if (kind === "down" && store.radio?.active) {
      await api.radioDeckControl({ action: "dislike_cut", track_id: store.nowPlayingId });
      toast("Marked 0.5★ — cutting to next deck");
      return;
    }
    const t = store.nowPlaying;
    if (!t) return;
    const stars = kind === "up" ? 5 : 0.5;
    if (store.omakase && store.omakase.trackId === t.id) {
      if (!store.omakase.revealed) {
        toast("Reveal the track before rating it");
        return;
      }
      await api.rateOmakase(store.omakase.sessionId, stars);
      t.rating = stars;
    } else {
      const nextStars = t.rating === stars ? null : stars;
      await api.rateTrack(t.id, nextStars);
      t.rating = nextStars;
    }
    store.emit("nowplaying");
    store.emit("tracks-meta");
  } catch (e) {
    toast(String(e), "error");
  }
}

let lastMediaKeyAt = 0;

export function dispatchMediaKey(k: "next" | "previous" | "toggle"): void {
  const now = performance.now();
  if (now - lastMediaKeyAt < 120) return;
  lastMediaKeyAt = now;
  if (k === "next") void next();
  else if (k === "previous") void prev();
  else void togglePlay();
}

export async function startRadioFromTrack(trackId: string): Promise<void> {
  store.emit("radio-seed");
  await api
    .radioStart({
      station: "seed",
      seed_track_id: trackId,
      seed_query: null,
      screw_bias_pct: -14,
      arc_drift: 0.4,
      anchor_gravity: 0.5,
      unheard_ratio: 0.4,
      bumper_mode: "cuts",
    })
    .catch((e) => toast(String(e), "error"));
}

/** Start a DJ set on a crate (scene / label / binge cohort) — e.g. from a Galaxy landmark. */
export async function startRadioWithCrate(crateType: "scene" | "label" | "cohort", crateValue: string): Promise<void> {
  store.emit("radio-seed");
  await api
    .radioStart({
      station: "screw",
      crate_type: crateType,
      crate_value: crateValue,
      seed_track_id: null,
      seed_query: null,
    })
    .catch((e) => toast(String(e), "error"));
}

export function initStoreEvents(): void {
  on("audio://status", (s) => {
    store.status = s;
    if (s.duration_ms != null) store.durationMs = s.duration_ms;
    if (s.mode === "32f DJ" && s.track_id && s.track_id !== store.nowPlayingId) {
      store.nowPlayingId = s.track_id;
      store.emit("nowplaying");
    }
    store.emit("status");
  });
  on("audio://position", (p) => {
    store.positionMs = p.positionMs;
    store.durationMs = p.durationMs;
    store.emit("position");
  });
  on("audio://track-started", (e) => {
    store.nowPlayingId = e.trackId;
    if (!store.byId.has(e.trackId) && e.title) {
      store.ephemeralTrack = {
        id: e.trackId,
        title: e.title,
        artist: e.artist || "Sample Jar",
        album: "Ableton Roulette",
      };
    } else {
      store.ephemeralTrack = null;
    }
    store.positionMs = 0;
    store.durationMs = store.byId.get(e.trackId)?.duration_ms ?? null;
    const idx = store.queue.indexOf(e.trackId, Math.max(0, store.queueIndex));
    if (idx >= 0) store.queueIndex = idx;
    else {
      store.queue = [e.trackId];
      store.queueIndex = 0;
    }
    if (e.omakaseSession) {
      if (!store.omakase || store.omakase.sessionId !== e.omakaseSession) {
        store.omakase = { sessionId: e.omakaseSession, trackId: e.trackId, revealed: true };
      }
    } else if (store.omakase && store.omakase.trackId !== e.trackId) {
      store.omakase = null;
    }
    syncQueueNext();
    store.emit("nowplaying");
  });
  on("audio://track-ended", (e) => {
    const t = store.byId.get(e.trackId);
    if (t && (e.completed || e.listenedMs >= 30000 || (e.durationMs > 0 && e.listenedMs / e.durationMs >= 0.5))) {
      t.play_count += 1;
      store.emit("tracks-meta");
    }
    if (e.completed && store.status?.mode !== "32f DJ") {
      const endedId = e.trackId;
      window.setTimeout(() => {
        if (store.nowPlayingId !== endedId || store.status?.playing) return;
        if (store.queueIndex + 1 < store.queue.length) {
          void next();
        } else if (store.omakase?.trackId === endedId) {
          void surpriseMe();
        }
      }, 150);
    }
  });
  on("audio://spectrum", (bands) => {
    store.spectrum = bands;
  });
  on("audio://media-key", dispatchMediaKey);
  on("audio://error", (e) => toast(e, "error"));
  on("radio://state", (rs) => {
    store.radio = rs;
    store.emit("radio");
  });
  on("core://status", (s) => applyCoreStatus(s));
  on("core://error", (err) => {
    const retryInMs = Math.min(30_000, 2000 * 2 ** Math.min(daemonAttempt, 4));
    store.daemon = { status: "disconnected", retryInMs, lastError: err };
    store.emit("daemon");
  });
  void api
    .coreStatus()
    .then(applyCoreStatus)
    .catch((e) => {
      store.daemon = { status: "disconnected", retryInMs: 4000, lastError: String(e) };
      store.emit("daemon");
    });
}

// ---------------------------------------------------------------------------- toast

let toastHost: HTMLElement | null = null;

export function toast(message: string, kind: "info" | "error" = "info"): void {
  if (!toastHost) {
    toastHost = document.createElement("div");
    toastHost.className = "toasts";
    toastHost.setAttribute("role", "status");
    toastHost.setAttribute("aria-live", "polite");
    document.body.append(toastHost);
  }
  const el = document.createElement("div");
  el.className = `toast toast-${kind}`;
  el.textContent = message;
  toastHost.append(el);
  setTimeout(() => el.classList.add("out"), 3600);
  setTimeout(() => el.remove(), 4000);
}

// ---------------------------------------------------------------------------- formatting

export function fmtTime(ms: number | null | undefined): string {
  if (ms == null || !isFinite(ms)) return "–:––";
  const s = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = String(s % 60).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

export function fmtRate(hz: number | null | undefined): string {
  if (!hz) return "–";
  const k = hz / 1000;
  return `${Number.isInteger(k) ? k : k.toFixed(1)} kHz`;
}

export function codecLabel(codec: string | null | undefined, path?: string): string {
  const c = (codec ?? path?.split(".").pop() ?? "").toLowerCase();
  if (!c) return "—";
  if (c.startsWith("pcm") || c === "wav") return "WAV";
  return c.toUpperCase();
}
