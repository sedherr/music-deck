// Pure rule for reconciling frontend transport state with an `audio://status` snapshot (no DOM, unit-tested).

import type { EngineStatus } from "./bindings/EngineStatus";

export interface TransportSnapshot {
  nowPlayingId: string | null;
  ephemeralTrack: unknown | null;
  omakase: unknown | null;
  positionMs: number;
  durationMs: number | null;
  restorePending: boolean;
}

export interface TransportStatusDiff {
  nowPlayingChanged: boolean;
  positionChanged: boolean;
}

/**
 * Applies an `audio://status` snapshot to the transport fields on `store`.
 * When the engine reports no loaded track (`track_id == null`) and we are not holding a
 * restored-but-unplayed session (`!restorePending`), clears stale now-playing state so
 * a failed load or stop never leaves the previous track stuck in the transport bar.
 */
export function applyEngineStatus(state: TransportSnapshot, status: EngineStatus): TransportStatusDiff {
  let nowPlayingChanged = false;
  let positionChanged = false;

  if (status.track_id == null) {
    if (!state.restorePending) {
      if (state.nowPlayingId != null || state.ephemeralTrack != null || state.omakase != null) {
        state.nowPlayingId = null;
        state.ephemeralTrack = null;
        state.omakase = null;
        nowPlayingChanged = true;
      }
      if (state.positionMs !== 0 || state.durationMs != null) {
        state.positionMs = 0;
        state.durationMs = null;
        positionChanged = true;
      }
    }
    return { nowPlayingChanged, positionChanged };
  }

  if (status.duration_ms != null) state.durationMs = status.duration_ms;
  if (status.mode === "32f DJ" && status.track_id !== state.nowPlayingId) {
    state.nowPlayingId = status.track_id;
    nowPlayingChanged = true;
  }
  return { nowPlayingChanged, positionChanged };
}
