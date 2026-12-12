// App-wide state: library, play queue, engine status and Blind Omakase session.

import {
  api,
  on,
  type AppConfigPayload,
  type CoreEnrichStatus,
  type CoreStatus,
  type CoreSyncStatus,
  type EngineStatus,
  type MoveProgress,
  type RadioStatePayload,
  type ScanProgress,
  type Track,
  type UpdateInfo,
  type UpdateProgressEvent,
} from "./api";
import { createLatestRunner, uiPrefs, type RowDensity } from "./dom";
import {
  captureSession,
  parseSession,
  type SessionRestorePlan,
  type SessionSnapshot,
  type SessionSource,
} from "./session";

export type DaemonState =
  | { status: "disconnected"; retryInMs: number; lastError: string | null }
  | { status: "connecting"; attempt: number }
  | { status: "online"; wsConnected: boolean; lastSyncAt: string | null };

export interface OmakaseState {
  sessionId: string;
  trackId: string;
  revealed: boolean;
  priorScore: number;
  scope: "library" | "filter";
}

export type StoreEvent =
  | "tracks"
  | "tracks-meta"
  | "status"
  | "position"
  | "nowplaying"
  | "omakase-jump"
  | "optional-cols"
  | "density"
  | "prefs"
  | "queue"
  | "radio"
  | "radio-seed"
  | "daemon"
  | "core-health"
  | "config"
  | "scan"
  | "move-progress"
  | "incoming"
  | "update";

class Store extends EventTarget {
  tracks: Track[] = [];
  byId = new Map<string, Track>();
  status: EngineStatus | null = null;
  positionMs = 0;
  durationMs: number | null = null;
  nowPlayingId: string | null = null;
  /** Metadata for non-catalog local audio (e.g., Sample Jar preview_mix.flac or solo stems). */
  ephemeralTrack: { id: string; title: string; artist: string; album: string } | null = null;
  queueEntryKeys: (string | null)[] = [];
  queue: string[] = [];
  queueIndex = -1;
  queueRevision = 0;
  /** Where the current queue came from (Library view, a playlist, Incoming) for session restore. */
  queueSource: SessionSource = { kind: "library" };
  /** True after a session restore primed the queue but the engine has not loaded the track yet. */
  restorePending = false;
  /** Scrub position chosen while a restored track was not loaded yet (applied on first Play). */
  pendingSeek: { index: number; ms: number } | null = null;
  /**
   * The queue was built by Auto DJ / Omakase / a stray engine track, not by the user: never
   * saved as the session (so stopping Auto DJ does not overwrite the last real queue).
   */
  ephemeralSession = false;
  omakase: OmakaseState | null = null;
  spectrum: number[] = new Array(12).fill(0);
  optionalCols = uiPrefs.load().optionalCols;
  rowHeight: RowDensity = ([26, 30, 34] as const).includes(uiPrefs.load().rowHeight) ? uiPrefs.load().rowHeight : 26;
  followPlaying = uiPrefs.load().followPlaying;
  surpriseScope: "library" | "filter" = uiPrefs.load().surpriseScope === "filter" ? "filter" : "library";
  radio: RadioStatePayload | null = null;
  daemon: DaemonState = { status: "connecting", attempt: 1 };
  coreSync: CoreSyncStatus | null = null;
  coreEnrich: CoreEnrichStatus | null = null;
  appConfig: AppConfigPayload | null = null;
  scanProgress: ScanProgress | null = null;
  moveProgress: MoveProgress | null = null;
  updateInfo: UpdateInfo | null = null;
  updateProgress: UpdateProgressEvent | null = null;
  updateInstalling = false;
  /** Tracks currently visible (sorted/filtered) in the library table — used as the play queue. */
  visibleIds: string[] = [];
  /** Human-readable description of the active Library filter (null when showing All Tracks). */
  filterLabel: string | null = null;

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

  /** True when running in Tier-1 Standalone mode without music-core enabled. */
  get isStandalone(): boolean {
    const cfg = this.appConfig?.config;
    if (!cfg) return false;
    return cfg.mode === "standalone" && !cfg.core_url && this.daemon.status !== "online";
  }

  /** Always false: Surprise Me plays unplayed gems openly per settled /grill-me UX. */
  get blind(): boolean {
    return false;
  }
}

export const store = new Store();

export async function loadAppConfig(): Promise<AppConfigPayload | null> {
  try {
    const payload = await api.getAppConfig();
    store.appConfig = payload;
    store.emit("config");
    return payload;
  } catch {
    return null;
  }
}

function normalizePathKey(raw: string): string {
  let s = raw.trim().replace(/\\/g, "/");
  if (s.startsWith("//?/UNC/")) s = "//" + s.slice(8);
  else if (s.startsWith("//?/")) s = s.slice(4);
  return s.toLowerCase();
}

const movedPathMap = new Map<string, string>();

/** Records recently moved `from -> to` file pairs so active `ext:` rows auto-promote once indexed. */
export function recordMovedPaths(pairs: { from: string; to: string }[]): void {
  for (const p of pairs) {
    const fromKey = normalizePathKey(p.from);
    const toKey = normalizePathKey(p.to);
    if (fromKey && toKey) {
      movedPathMap.set(fromKey, toKey);
    }
  }
}

/** Forgets `original -> library` mappings for files an Undo restored (pairs in restore direction). */
export function forgetMovedPaths(restored: { from: string; to: string }[]): void {
  for (const p of restored) {
    const originalKey = normalizePathKey(p.to);
    if (originalKey) movedPathMap.delete(originalKey);
  }
}

/** Removes trashed external paths from `store.byId` and `store.queue` cleanly. */
export function removeTracksByPath(paths: string[]): void {
  if (!paths.length) return;
  const keys = new Set(paths.map(normalizePathKey));
  const removedIds = new Set<string>();
  for (const [id, t] of store.byId.entries()) {
    if (keys.has(normalizePathKey(t.path))) {
      removedIds.add(id);
      store.byId.delete(id);
    }
  }
  if (!removedIds.size) return;
  store.tracks = store.tracks.filter(t => !removedIds.has(t.id));
  let queueChanged = false;
  if (store.queue.length) {
    const prevIdx = store.queueIndex;
    const nextQueue: string[] = [];
    let nextIdx = -1;
    for (let i = 0; i < store.queue.length; i++) {
      const qid = store.queue[i];
      if (removedIds.has(qid)) {
        queueChanged = true;
        continue;
      }
      if (i === prevIdx) nextIdx = nextQueue.length;
      nextQueue.push(qid);
    }
    if (queueChanged) {
      store.queue = nextQueue;
      store.queueIndex = nextIdx >= 0 ? nextIdx : Math.min(prevIdx, nextQueue.length - 1);
      syncQueueNext();
      store.emit("queue");
    }
  }
  store.emit("tracks");
}

export async function loadLibrary(): Promise<void> {
  const tracks = await api.listTracks();
  // Build normalized path index for seamless `ext:` -> catalog auto-promotion.
  const catalogByPath = new Map<string, Track>();
  for (const t of tracks) {
    catalogByPath.set(normalizePathKey(t.path), t);
  }

  // P1-7 + v0.6.0 Post-Move Loop: Preserve active ephemeral `ext:` tracks in `byId`,
  // while auto-promoting any `ext:` track whose path (or post-move destination) is now
  // present in the catalog so waveforms, ratings, and Inspector similarity light up live.
  const preservedExt: Track[] = [];
  const promotedIds = new Map<string, string>();
  for (const [id, t] of store.byId.entries()) {
    if (!id.startsWith("ext:")) continue;
    const key = normalizePathKey(t.path);
    const mappedDest = movedPathMap.get(key);
    const cat = catalogByPath.get(key) ?? (mappedDest ? catalogByPath.get(mappedDest) : undefined);
    if (cat) {
      promotedIds.set(id, cat.id);
      if (mappedDest) movedPathMap.delete(key);
    } else {
      preservedExt.push(t);
    }
  }

  store.tracks = tracks;
  store.byId = new Map(tracks.map((t) => [t.id, t]));
  for (const ext of preservedExt) {
    if (!store.byId.has(ext.id)) store.byId.set(ext.id, ext);
  }

  if (promotedIds.size > 0) {
    let queueChanged = false;
    for (let i = 0; i < store.queue.length; i++) {
      const nextId = promotedIds.get(store.queue[i]);
      if (nextId) {
        store.queue[i] = nextId;
        queueChanged = true;
      }
    }
    if (store.status?.track_id) {
      const nextPlaying = promotedIds.get(store.status.track_id);
      if (nextPlaying) {
        store.status = { ...store.status, track_id: nextPlaying };
        store.emit("nowplaying");
      }
    }
    if (store.omakase && promotedIds.has(store.omakase.trackId)) {
      store.omakase = { ...store.omakase, trackId: promotedIds.get(store.omakase.trackId)! };
    }
    if (queueChanged) {
      syncQueueNext();
      store.emit("queue");
    }
    store.emit("tracks-meta");
  }
  store.emit("tracks");
}

function syncQueueNext() {
  const n = store.queue[store.queueIndex + 1];
  api.queueNext(n ?? null).catch((e) => toast(String(e)));
}

const playbackRunner = createLatestRunner();
let daemonAttempt = 0;
const COLD_START_GRACE_MS = 4500;
let coldStartUntil = 0;
let coldStartTimer = 0;
let lastCoreStatus: CoreStatus | null = null;

export function setRowHeight(px: RowDensity): void {
  if (store.rowHeight === px) return;
  store.rowHeight = px;
  uiPrefs.save({ rowHeight: px });
  document.documentElement.style.setProperty("--row-h", `${px}px`);
  store.emit("density");
}

export function setFollowPlaying(enabled: boolean): void {
  store.followPlaying = enabled;
  uiPrefs.save({ followPlaying: enabled });
  store.emit("prefs");
}

export function setSurpriseScope(scope: "library" | "filter"): void {
  store.surpriseScope = scope;
  uiPrefs.save({ surpriseScope: scope });
  store.emit("prefs");
}

export async function refreshCoreHealth(): Promise<void> {
  if (store.isStandalone) return;
  try {
    const h = await api.coreHealth();
    if (h.sync) store.coreSync = h.sync;
    if (h.enrich) store.coreEnrich = h.enrich;
    store.emit("core-health");
  } catch {
    // Non-fatal: daemon offline or not yet ready.
  }
}

export function applyCoreStatus(s: CoreStatus): void {
  const wasOnline = store.daemon.status === "online";
  const wasWs = store.daemon.status === "online" && store.daemon.wsConnected;
  lastCoreStatus = s;
  if (s.reachable) {
    clearTimeout(coldStartTimer);
    coldStartUntil = 0;
    daemonAttempt = 0;
    store.daemon = { status: "online", wsConnected: s.ws_connected, lastSyncAt: s.last_sync_at };
    // Hydrate cached sync/enrich status on initial connect or WS reconnect.
    if (!wasOnline || (!wasWs && s.ws_connected)) {
      void refreshCoreHealth();
    }
  } else if (performance.now() < coldStartUntil && !s.last_error) {
    // Hold connecting state during the cold-start boot grace window to prevent offline flash.
    store.daemon = { status: "connecting", attempt: Math.max(1, daemonAttempt) };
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

export async function playFrom(
  ids: string[],
  index: number,
  keys?: string[],
  source: SessionSource = { kind: "library" },
): Promise<void> {
  if (!ids.length) return;
  const run = playbackRunner.next();
  store.queueSource = source;
  store.restorePending = false;
  store.pendingSeek = null;
  store.ephemeralSession = false;
  store.queueEntryKeys = keys?.slice() ?? ids.map(() => null);
  store.queue = ids.slice();
  store.queueIndex = Math.max(0, Math.min(index, ids.length - 1));
  store.omakase = null;
  store.emit("queue");
  await api.playTrack(store.queue[store.queueIndex]).catch((e) => {
    if (run.isCurrent()) toast(String(e));
  });
  if (!run.isCurrent()) return;
  syncQueueNext();
}

/** Inserts `ids` right after the current queue position (and re-arms gapless next). */
export function enqueueAfterCurrent(ids: string[]) {
  if (!ids.length) return;
  if (store.queueIndex < 0) {
    void playFrom(ids, 0);
    return;
  }
  store.queueEntryKeys.splice(store.queueIndex + 1, 0, ...ids.map(() => null));
  store.queue.splice(store.queueIndex + 1, 0, ...ids);
  store.queueRevision += 1;
  syncQueueNext();
  store.emit("queue");
}

/** Appends `ids` to the end of the queue without interrupting playback. */
export function appendToQueue(ids: string[]) {
  if (!ids.length) return;
  store.queueEntryKeys.push(...ids.map(() => null));
  store.queue.push(...ids);
  store.queueRevision += 1;
  if (store.queueIndex >= 0) syncQueueNext();
  store.emit("queue");
}

/** Inserts `ids` at a specific queue index (`null` = end), never displacing the active playing item. */
export function insertIntoQueueAt(ids: string[], beforeIndex: number | null) {
  if (!ids.length) return;
  const at =
    beforeIndex == null
      ? store.queue.length
      : Math.max(0, Math.min(store.queue.length, beforeIndex));
  store.queueEntryKeys.splice(at, 0, ...ids.map(() => null));
  store.queue.splice(at, 0, ...ids);
  if (store.queueIndex >= 0 && at <= store.queueIndex) {
    store.queueIndex += ids.length;
  }
  store.queueRevision += 1;
  if (store.queueIndex >= 0) syncQueueNext();
  store.emit("queue");
}

export async function jumpToQueueIndex(index: number): Promise<void> {
  if (index < 0 || index >= store.queue.length) return;
  const run = playbackRunner.next();
  const seek = store.pendingSeek?.index === index ? store.pendingSeek.ms : 0;
  store.pendingSeek = null;
  store.restorePending = false;
  store.queueIndex = index;
  store.omakase = null;
  store.emit("queue");
  const ok = await api.playTrack(store.queue[index]).then(
    () => true,
    (e) => {
      if (run.isCurrent()) toast(String(e), "error");
      return false;
    },
  );
  if (!run.isCurrent()) return;
  if (ok && seek > 0) await api.seek(seek).catch(() => undefined);
  syncQueueNext();
}

/** Seeks; while a restored track is not loaded yet, remembers the spot for the first Play. */
export async function seekTo(ms: number): Promise<void> {
  const target = Math.max(0, ms);
  if (store.restorePending && store.queueIndex >= 0) {
    store.pendingSeek = { index: store.queueIndex, ms: target };
    store.positionMs = target;
    store.emit("position");
    return;
  }
  await api.seek(target);
}

/** Seeks and makes sure playback runs (clip audition); loads a restored track first. */
export async function seekAndPlay(ms: number): Promise<void> {
  if (store.restorePending && store.queueIndex >= 0) {
    store.pendingSeek = { index: store.queueIndex, ms: Math.max(0, ms) };
    await jumpToQueueIndex(store.queueIndex);
    return;
  }
  await api.seek(ms);
  if (!store.status?.playing) await api.transport("play");
}

export function moveQueueItem(fromIndex: number, toIndex: number): void {
  if (
    fromIndex < 0 ||
    toIndex < 0 ||
    fromIndex >= store.queue.length ||
    toIndex >= store.queue.length ||
    fromIndex === toIndex
  ) {
    return;
  }
  const [item] = store.queue.splice(fromIndex, 1);
  store.queueEntryKeys.splice(toIndex, 0, ...store.queueEntryKeys.splice(fromIndex, 1));
  store.queue.splice(toIndex, 0, item);
  if (store.queueIndex === fromIndex) store.queueIndex = toIndex;
  else if (fromIndex < store.queueIndex && toIndex >= store.queueIndex) store.queueIndex -= 1;
  else if (fromIndex > store.queueIndex && toIndex <= store.queueIndex) store.queueIndex += 1;
  syncQueueNext();
  store.emit("queue");
}

export function removeQueueItem(index: number): void {
  if (index < 0 || index >= store.queue.length || index === store.queueIndex) return;
  const prevKeys = store.queueEntryKeys.slice();
  const prevQueue = store.queue.slice();
  const prevIdx = store.queueIndex;
  const removedId = store.queue[index];
  store.queueEntryKeys.splice(index, 1);
  store.queue.splice(index, 1);
  if (index < store.queueIndex) store.queueIndex -= 1;
  syncQueueNext();
  store.emit("queue");
  const title = store.byId.get(removedId)?.title ?? "track";
  toastAction({
    message: `Removed "${title}" from queue`,
    onUndo: () => {
      store.queueEntryKeys = prevKeys;
      store.queue = prevQueue;
      store.queueIndex = prevIdx;
      syncQueueNext();
      store.emit("queue");
    },
  });
}

export function clearUpcomingQueue(): void {
  if (store.queueIndex < 0 || store.queueIndex + 1 >= store.queue.length) return;
  const prevKeys = store.queueEntryKeys.slice();
  const prevQueue = store.queue.slice();
  const prevIdx = store.queueIndex;
  const removedCount = store.queue.length - (store.queueIndex + 1);
  store.queueEntryKeys.splice(store.queueIndex + 1);
  store.queue.splice(store.queueIndex + 1);
  syncQueueNext();
  store.emit("queue");
  toastAction({
    message: `Cleared ${removedCount.toLocaleString()} upcoming ${removedCount === 1 ? "track" : "tracks"}`,
    onUndo: () => {
      store.queueEntryKeys = prevKeys;
      store.queue = prevQueue;
      store.queueIndex = prevIdx;
      syncQueueNext();
      store.emit("queue");
    },
  });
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
    store.restorePending = false;
    store.pendingSeek = null;
    store.queueIndex++;
    store.emit("queue");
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
  if (store.restorePending && store.queueIndex <= 0) {
    await jumpToQueueIndex(Math.max(0, store.queueIndex));
    return;
  }
  const run = playbackRunner.next();
  if (store.queueIndex <= 0) {
    store.positionMs = 0;
    store.emit("position");
    await api.seek(0).catch((e) => {
      if (run.isCurrent()) toast(String(e), "error");
    });
    return;
  }
  // Leaving a restored-but-unloaded track: it is no longer the one Play should resume.
  store.restorePending = false;
  store.pendingSeek = null;
  store.queueIndex--;
  store.emit("queue");
  await api.playTrack(store.queue[store.queueIndex]).catch((e) => {
    if (run.isCurrent()) toast(String(e), "error");
  });
  if (!run.isCurrent()) return;
  syncQueueNext();
}

export async function togglePlay(): Promise<void> {
  if (store.restorePending && store.queueIndex >= 0 && store.queueIndex < store.queue.length) {
    // Restored-but-never-loaded track: go through the normal playTrack path (telemetry intact).
    store.restorePending = false;
    await jumpToQueueIndex(store.queueIndex);
    return;
  }
  if (store.nowPlayingId == null) {
    const ids = store.visibleIds.length ? store.visibleIds : store.tracks.map((t) => t.id);
    await playFrom(ids, 0);
    return;
  }
  // The engine has nothing loaded (e.g. the restored file was deleted and its load failed):
  // retry the queue entry instead of toggling a silent, empty transport.
  if (store.status && !store.status.track_id && store.queueIndex >= 0 && store.queueIndex < store.queue.length) {
    await jumpToQueueIndex(store.queueIndex);
    return;
  }
  await api.transport("toggle").catch((e) => toast(String(e), "error"));
}

export async function surpriseMe(opts: { auto?: boolean; scope?: "library" | "filter" } = {}): Promise<void> {
  const run = playbackRunner.next();
  const scope = opts.scope ?? store.surpriseScope;
  const candidateIds = scope === "filter" && store.visibleIds.length > 0 ? store.visibleIds : null;
  const pick = await api.surpriseMe(store.nowPlayingId, candidateIds).catch((e) => {
    if (run.isCurrent()) toast(String(e));
    return null;
  });
  if (!run.isCurrent()) return;
  if (!pick) {
    toast(scope === "filter" ? "No eligible tracks in the current filter" : "No eligible tracks found");
    return;
  }
  store.nowPlayingId = pick.track_id;
  store.ephemeralSession = true;
  store.omakase = {
    sessionId: pick.session_id,
    trackId: pick.track_id,
    revealed: true,
    priorScore: pick.prior_score,
    scope: candidateIds ? "filter" : "library",
  };
  store.queueEntryKeys = [null];
  store.queue = [pick.track_id];
  store.queueIndex = 0;
  store.emit("queue");
  store.emit("nowplaying");
  if (!opts.auto) store.emit("omakase-jump");
}

export async function dislikeAndSkip(): Promise<void> {
  const t = store.nowPlaying;
  if (!t) return;
  const prevRating = t.rating;
  const wasOmakase = Boolean(store.omakase && store.omakase.trackId === t.id);
  try {
    if (wasOmakase && store.omakase) {
      await api.rateOmakase(store.omakase.sessionId, 0.5);
    } else {
      await api.rateTrack(t.id, 0.5);
    }
    t.rating = 0.5;
    store.emit("tracks-meta");
    toastAction({
      message: `Disliked "${t.title}" — skipped`,
      onUndo: async () => {
        await api.rateTrack(t.id, prevRating);
        t.rating = prevRating;
        store.emit("tracks-meta");
        store.emit("nowplaying");
      },
    });
    if (wasOmakase) await surpriseMe();
    else await next();
  } catch (e) {
    toast(String(e), "error");
  }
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
      toast("Disliked — cutting to next deck");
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

function isEphemeralTrackId(trackId: string): boolean {
  return (
    trackId.startsWith("ext:") ||
    trackId.startsWith("pack:") ||
    trackId.startsWith("scout_preview:")
  );
}

export async function startRadioFromTrack(trackId: string): Promise<void> {
  if (isEphemeralTrackId(trackId)) {
    toast("Auto DJ requires a catalog track — wait for library sync to finish", "error");
    return;
  }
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

export async function installAvailableUpdate(): Promise<void> {
  if (store.updateInstalling) return;
  store.updateInstalling = true;
  store.updateProgress = { stage: "downloading", downloaded: 0, total: null };
  store.emit("update");
  try {
    await api.installUpdate();
  } catch (err) {
    store.updateInstalling = false;
    store.updateProgress = null;
    store.emit("update");
    toast(`Update install failed: ${err}`, "error");
  }
}

export function initStoreEvents(): void {
  on("update-progress", (p) => {
    store.updateProgress = p;
    store.emit("update");
  });
  on("audio://status", (s) => {
    store.status = s;
    if (s.mode === "32f DJ") store.ephemeralSession = true;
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
  let lastPlaybackSeq = 0;
  on("audio://track-started", (e) => {
    if (e.playbackSeq != null && e.playbackSeq > 0) {
      if (e.playbackSeq < lastPlaybackSeq) return;
      lastPlaybackSeq = e.playbackSeq;
    }
    store.nowPlayingId = e.trackId;
    store.restorePending = false;
    const isScoutPreview = e.trackId.startsWith("scout_preview:");
    if (!store.byId.has(e.trackId) && e.title) {
      store.ephemeralTrack = {
        id: e.trackId,
        title: e.title,
        artist: e.artist || (isScoutPreview ? "Release Scout" : "Sample Jar"),
        album: isScoutPreview ? "Release Scout Preview" : "Ableton Roulette",
      };
    } else {
      store.ephemeralTrack = null;
    }
    store.positionMs = 0;
    store.durationMs = store.byId.get(e.trackId)?.duration_ms ?? null;
    if (!isScoutPreview) {
      let idx = store.queue.indexOf(e.trackId, Math.max(0, store.queueIndex));
      if (idx < 0) idx = store.queue.indexOf(e.trackId);
      if (idx >= 0) store.queueIndex = idx;
      else {
        // A track the queue does not know (Auto DJ deck, preview, engine-side start).
        store.ephemeralSession = true;
        store.queueEntryKeys = [null];
        store.queue = [e.trackId];
        store.queueIndex = 0;
      }
      syncQueueNext();
      store.emit("queue");
    }
    if (e.omakaseSession) {
      if (!store.omakase || store.omakase.sessionId !== e.omakaseSession) {
        const prior = store.byId.get(e.trackId)?.taste_prior ?? 0.5;
        store.omakase = {
          sessionId: e.omakaseSession,
          trackId: e.trackId,
          revealed: true,
          priorScore: prior,
          scope: store.surpriseScope,
        };
      }
    } else if (store.omakase && store.omakase.trackId !== e.trackId) {
      store.omakase = null;
    }
    store.emit("nowplaying");
  });
  on("audio://track-ended", (e) => {
    if (e.playbackSeq != null && e.playbackSeq > 0 && e.playbackSeq < lastPlaybackSeq) {
      return;
    }
    const t = store.byId.get(e.trackId);
    // P1-7: Align frontend play_count with backend telemetry exclusion for ephemeral IDs.
    if (
      t &&
      !isEphemeralTrackId(e.trackId) &&
      (e.completed || e.listenedMs >= 30000 || (e.durationMs > 0 && e.listenedMs / e.durationMs >= 0.5))
    ) {
      t.play_count += 1;
      store.emit("tracks-meta");
    }
    if (e.completed && store.status?.mode !== "32f DJ" && !e.trackId.startsWith("scout_preview:")) {
      const endedId = e.trackId;
      window.setTimeout(() => {
        if (store.nowPlayingId !== endedId || store.status?.playing) return;
        if (store.queueIndex + 1 < store.queue.length) {
          void next();
        } else if (store.omakase?.trackId === endedId) {
          void surpriseMe({ auto: true });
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
  coldStartUntil = performance.now() + COLD_START_GRACE_MS;
  clearTimeout(coldStartTimer);
  coldStartTimer = window.setTimeout(() => {
    coldStartUntil = 0;
    if (store.daemon.status === "connecting" && lastCoreStatus && !lastCoreStatus.reachable) {
      applyCoreStatus(lastCoreStatus);
    }
  }, COLD_START_GRACE_MS + 50);

  void api
    .coreStatus()
    .then(applyCoreStatus)
    .catch((e) => {
      if (performance.now() >= coldStartUntil) {
        store.daemon = { status: "disconnected", retryInMs: 4000, lastError: String(e) };
        store.emit("daemon");
      }
    });
}

// ---------------------------------------------------------------------------- toast

export interface ActionToastOptions {
  message: string;
  kind?: "info" | "error";
  undoLabel?: string;
  onUndo?: () => void | Promise<void>;
  durationMs?: number;
}

let toastHost: HTMLElement | null = null;
let activeUndo: { run: () => void; expiresAt: number } | null = null;

// ---------------------------------------------------------------------------- session restore

const SESSION_KEY = "music-deck:session:v1";

export function loadSavedSession(): SessionSnapshot | null {
  try {
    const raw = localStorage.getItem(SESSION_KEY);
    return raw ? parseSession(JSON.parse(raw)) : null;
  } catch {
    return null;
  }
}

function saveSessionNow(): void {
  if (store.restorePending) return; // nothing changed since boot; keep the stored snapshot
  const snap = captureSession({
    source: store.queueSource,
    nowPlayingId: store.nowPlayingId,
    queue: store.queue,
    entryKeys: store.queueEntryKeys,
    queueIndex: store.queueIndex,
    specialSession: store.ephemeralSession || store.omakase != null || store.status?.mode === "32f DJ",
    now: Date.now(),
  });
  if (!snap) return;
  try {
    localStorage.setItem(SESSION_KEY, JSON.stringify(snap));
  } catch {
    /* ignore storage quota errors */
  }
}

let sessionSaveTimer = 0;
let sessionPersistenceBound = false;

/** Persists the playback context (debounced) on track/queue changes and on unload. */
export function initSessionPersistence(): void {
  if (sessionPersistenceBound) return;
  sessionPersistenceBound = true;
  const schedule = () => {
    clearTimeout(sessionSaveTimer);
    sessionSaveTimer = window.setTimeout(saveSessionNow, 800);
  };
  store.sub("nowplaying", schedule);
  store.sub("queue", schedule);
  window.addEventListener("beforeunload", () => {
    clearTimeout(sessionSaveTimer);
    saveSessionNow();
  });
}

/** Primes the queue from a restore plan without starting playback (stopped, position 0). */
export function primeRestoredSession(plan: SessionRestorePlan): void {
  store.queue = plan.queue.slice();
  store.queueEntryKeys = plan.entryKeys.slice();
  store.queueIndex = plan.queueIndex;
  store.queueSource = plan.source;
  store.nowPlayingId = plan.trackId;
  store.restorePending = true;
  store.pendingSeek = null;
  store.ephemeralSession = false;
  store.positionMs = 0;
  store.durationMs = store.byId.get(plan.trackId)?.duration_ms ?? null;
  store.emit("queue");
  store.emit("nowplaying");
  store.emit("position");
}

export function triggerLastUndo(): boolean {
  if (!activeUndo || performance.now() > activeUndo.expiresAt) {
    activeUndo = null;
    return false;
  }
  const fn = activeUndo.run;
  activeUndo = null;
  fn();
  return true;
}

export function toastAction(opts: ActionToastOptions): void {
  if (!toastHost) {
    toastHost = document.createElement("div");
    toastHost.className = "toasts";
    toastHost.setAttribute("role", "status");
    toastHost.setAttribute("aria-live", "polite");
    document.body.append(toastHost);
  }
  const kind = opts.kind ?? "info";
  const dwell = opts.durationMs ?? (opts.onUndo ? 5000 : 3600);
  const el = document.createElement("div");
  el.className = `toast toast-${kind}${opts.onUndo ? " toast-actionable" : ""}`;
  const msg = document.createElement("span");
  msg.textContent = opts.message;
  el.append(msg);

  let dismissed = false;
  const dismiss = () => {
    if (dismissed) return;
    dismissed = true;
    el.classList.add("out");
    setTimeout(() => el.remove(), 350);
  };

  if (opts.onUndo) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "toast-undo";
    btn.textContent = opts.undoLabel ?? "Undo";
    const runUndo = () => {
      if (dismissed) return;
      dismiss();
      void Promise.resolve(opts.onUndo?.()).catch((e) => toast(String(e), "error"));
    };
    btn.addEventListener("click", runUndo);
    el.append(btn);
    activeUndo = { run: runUndo, expiresAt: performance.now() + dwell };
  }

  toastHost.append(el);
  setTimeout(dismiss, dwell);
}

export function toast(message: string, kind: "info" | "error" = "info"): void {
  toastAction({ message, kind });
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
