// Library table model: projected rows, column definitions and playlist item conversion.
// Pure (no DOM), unit-tested via `loadPureModule`.

import type { PlaylistEntry, PlaylistItemInput, Track } from "../api";
import { codecLabel, fmtTime } from "../format";

export type ColKey = "artist" | "track_no" | "title" | "album" | "year" | "format" | "bpm" | "key" | "dr" | "rate" | "duration";

export interface ProjectedRow {
  /** Projected identity: playlist `entry_id` inside playlists, `track.id` in Library, unique key in Recently Played. */
  key: string;
  trackId: string | null;
  track: Track | null;
  entry?: PlaylistEntry;
  ordinal?: number;
}

export interface ColDef {
  key: ColKey;
  label: string;
  width: string;
  optional?: boolean;
  end?: boolean;
  sort?: (r: ProjectedRow) => string | number | null;
  text: (r: ProjectedRow) => string;
}

export const formatOf = (t: Track) => {
  const bits = t.bit_depth ? `${t.bit_depth}/` : "";
  const rate = t.sample_rate ? `${+(t.sample_rate / 1000).toFixed(1)}` : "";
  return `${codecLabel(t.codec, t.path)} ${bits}${rate}`.trim();
};

export const COLS: ColDef[] = [
  { key: "artist", label: "Artist", width: "minmax(130px, 1.3fr)", sort: (r) => r.track?.artist ?? "", text: (r) => r.track?.artist ?? "—" },
  {
    key: "track_no",
    label: "#",
    width: "42px",
    end: true,
    sort: (r) => r.track?.track_no ?? null,
    text: (r) => (r.track?.track_no ? String(r.track.track_no) : r.ordinal != null ? String(r.ordinal + 1) : ""),
  },
  {
    key: "title",
    label: "Title",
    width: "minmax(180px, 2.2fr)",
    sort: (r) => r.track?.title ?? r.entry?.display_name ?? "",
    text: (r) => r.track?.title ?? r.entry?.display_name ?? "(Missing file)",
  },
  {
    key: "album",
    label: "Album",
    width: "minmax(140px, 1.6fr)",
    sort: (r) => r.track?.album ?? "",
    text: (r) => (r.track ? r.track.album : r.entry?.resolution === "missing" ? "[Missing]" : ""),
  },
  { key: "year", label: "Date", width: "56px", end: true, sort: (r) => r.track?.year ?? null, text: (r) => (r.track?.year ? String(r.track.year) : "") },
  {
    key: "format",
    label: "Format",
    width: "96px",
    sort: (r) => (r.track ? formatOf(r.track) : ""),
    text: (r) => (r.track ? formatOf(r.track) : "MISSING"),
  },
  {
    key: "bpm",
    label: "BPM",
    width: "56px",
    end: true,
    optional: true,
    sort: (r) => r.track?.bpm ?? null,
    text: (r) => (r.track?.bpm ? r.track.bpm.toFixed(1) : ""),
  },
  {
    key: "key",
    label: "Key",
    width: "48px",
    optional: true,
    sort: (r) => r.track?.musical_key ?? null,
    text: (r) => r.track?.musical_key ?? "",
  },
  {
    key: "dr",
    label: "DR",
    width: "44px",
    end: true,
    optional: true,
    sort: (r) => r.track?.dr ?? null,
    text: (r) => (r.track?.dr != null ? `DR${Math.round(r.track.dr)}` : ""),
  },
  { key: "rate", label: "", width: "58px", text: () => "" },
  {
    key: "duration",
    label: "Length",
    width: "98px",
    end: true,
    sort: (r) => r.track?.duration_ms ?? null,
    text: (r) => (r.track ? fmtTime(r.track.duration_ms) : "—"),
  },
];

export function toPlaylistItemInput(r: ProjectedRow): PlaylistItemInput | null {
  if (r.entry?.locator) {
    return {
      locator: r.entry.locator,
      cue_locator: r.entry.cue_locator,
      track_id_hint: r.trackId,
    };
  }
  if (r.track?.path) {
    return {
      locator: r.track.path,
      cue_locator: r.track.cue_start_sample != null ? String(r.track.cue_start_sample) : null,
      track_id_hint: r.track.id,
    };
  }
  return null;
}
