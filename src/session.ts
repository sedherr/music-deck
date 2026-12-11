// Session restore (foobar2000-style): remember the last playback context so a relaunch can
// highlight the last track, stopped, and let Play resume it in the same queue.
//
// Pure, dependency-free logic so it can be unit-tested outside the WebView. `track_id` is
// content-addressed, so persisting ids in localStorage is safe across catalog reloads.

export const SESSION_VERSION = 1;
/** Queue ids kept around the current position; enough for big playlists, small for localStorage. */
export const SESSION_QUEUE_CAP = 5000;

export type SessionSource =
  | { kind: "library" }
  | { kind: "playlist"; id: string }
  | { kind: "incoming" };

export interface SessionSnapshot {
  version: number;
  source: SessionSource;
  trackId: string;
  entryKey: string | null;
  queue: string[];
  entryKeys: (string | null)[];
  queueIndex: number;
  savedAt: number;
}

export interface SessionCaptureInput {
  source: SessionSource;
  nowPlayingId: string | null;
  queue: readonly string[];
  entryKeys: readonly (string | null)[];
  queueIndex: number;
  /** Blind Omakase / Auto DJ / radio sessions are never restored. */
  specialSession: boolean;
  now: number;
}

export interface SessionRestorePlan {
  source: SessionSource;
  trackId: string;
  entryKey: string | null;
  queue: string[];
  entryKeys: (string | null)[];
  queueIndex: number;
}

export interface SessionRestoreContext {
  hasTrack(id: string): boolean;
  hasPlaylist(id: string): boolean;
}

/** Ids that never belong to a persisted queue (Scout previews, Sample Jar packs/renders). */
export function isRestorableTrackId(id: string): boolean {
  return !!id && !id.startsWith("scout_preview:") && !id.startsWith("pack:");
}

/** Builds a snapshot of the current playback context, or `null` when nothing should be saved. */
export function captureSession(input: SessionCaptureInput): SessionSnapshot | null {
  const id = input.nowPlayingId;
  if (!id || input.specialSession || !isRestorableTrackId(id)) return null;

  let queue = input.queue.slice();
  let keys = queue.map((_, i) => input.entryKeys[i] ?? null);
  let index = input.queueIndex;
  if (index < 0 || index >= queue.length || queue[index] !== id) {
    const found = queue.indexOf(id);
    if (found >= 0) index = found;
    else {
      queue = [id];
      keys = [null];
      index = 0;
    }
  }
  if (queue.length > SESSION_QUEUE_CAP) {
    // Keep a window around the current track, favouring what comes next.
    const start = Math.max(
      0,
      Math.min(index - Math.floor(SESSION_QUEUE_CAP / 4), queue.length - SESSION_QUEUE_CAP),
    );
    queue = queue.slice(start, start + SESSION_QUEUE_CAP);
    keys = keys.slice(start, start + SESSION_QUEUE_CAP);
    index -= start;
  }
  return {
    version: SESSION_VERSION,
    source: input.source,
    trackId: id,
    entryKey: keys[index] ?? null,
    queue,
    entryKeys: keys,
    queueIndex: index,
    savedAt: input.now,
  };
}

function parseSource(raw: unknown): SessionSource | null {
  if (!raw || typeof raw !== "object") return null;
  const o = raw as Record<string, unknown>;
  if (o.kind === "library" || o.kind === "incoming") return { kind: o.kind };
  if (o.kind === "playlist" && typeof o.id === "string" && o.id) return { kind: "playlist", id: o.id };
  return null;
}

/** Validates untrusted persisted JSON; returns `null` on any shape or version mismatch. */
export function parseSession(raw: unknown): SessionSnapshot | null {
  if (!raw || typeof raw !== "object") return null;
  const o = raw as Record<string, unknown>;
  if (o.version !== SESSION_VERSION) return null;
  const source = parseSource(o.source);
  if (!source || typeof o.trackId !== "string" || !o.trackId) return null;
  if (!Array.isArray(o.queue) || !o.queue.every((x) => typeof x === "string")) return null;
  const queue = (o.queue as string[]).slice(0, SESSION_QUEUE_CAP);
  const rawKeys = Array.isArray(o.entryKeys) ? (o.entryKeys as unknown[]) : [];
  const entryKeys = queue.map((_, i) => (typeof rawKeys[i] === "string" ? (rawKeys[i] as string) : null));
  const queueIndex = Number.isInteger(o.queueIndex) ? (o.queueIndex as number) : -1;
  return {
    version: SESSION_VERSION,
    source,
    trackId: o.trackId,
    entryKey: typeof o.entryKey === "string" ? o.entryKey : null,
    queue,
    entryKeys,
    queueIndex,
    savedAt: typeof o.savedAt === "number" ? o.savedAt : 0,
  };
}

/**
 * Resolves a snapshot against the live catalog. Returns `null` (fall back to the Library with no
 * selection) when the last track no longer exists. Missing queue entries are dropped, a vanished
 * playlist falls back to the Library, and duplicates are disambiguated by `entryKey`.
 */
export function planSessionRestore(
  snap: SessionSnapshot | null,
  ctx: SessionRestoreContext,
): SessionRestorePlan | null {
  if (!snap || !ctx.hasTrack(snap.trackId)) return null;

  const queue: string[] = [];
  const entryKeys: (string | null)[] = [];
  let queueIndex = -1;
  for (let i = 0; i < snap.queue.length; i++) {
    const id = snap.queue[i];
    if (!ctx.hasTrack(id)) continue;
    if (i === snap.queueIndex && id === snap.trackId) queueIndex = queue.length;
    queue.push(id);
    entryKeys.push(snap.entryKeys[i] ?? null);
  }
  if (queueIndex < 0 && snap.entryKey) {
    queueIndex = queue.findIndex((id, i) => id === snap.trackId && entryKeys[i] === snap.entryKey);
  }
  if (queueIndex < 0) queueIndex = queue.indexOf(snap.trackId);
  if (queueIndex < 0) {
    queue.splice(0, queue.length, snap.trackId);
    entryKeys.splice(0, entryKeys.length, snap.entryKey);
    queueIndex = 0;
  }

  const source: SessionSource =
    snap.source.kind === "playlist" && !ctx.hasPlaylist(snap.source.id) ? { kind: "library" } : snap.source;

  return {
    source,
    trackId: snap.trackId,
    entryKey: entryKeys[queueIndex] ?? null,
    queue,
    entryKeys,
    queueIndex,
  };
}
