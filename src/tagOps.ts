// Pure helpers for the auto-tagger dialog (unit-tested without the WebView).

import type { TagApplyFile, TagApplyResult, TagField, TagPreviewFile, TagUndoCandidate, Track } from "./api";
import { pathKey } from "./pathKey";

export const TAG_FIELD_LABELS: Record<TagField, string> = {
  artist: "Artist",
  album_artist: "Album Artist",
  album: "Album",
  title: "Title",
  track_number: "Track",
  track_total: "Total Tracks",
  disc_number: "Disc",
  disc_total: "Total Discs",
  date: "Date",
  label: "Label",
  catalog_number: "Catalog #",
  genre: "Genre",
  style: "Style",
  musicbrainz_release_id: "MB Release ID",
  musicbrainz_recording_id: "MB Recording ID",
  musicbrainz_release_group_id: "MB Release Group ID",
  discogs_release_id: "Discogs Release ID",
};

/**
 * Key for one file/field checkbox. Field first (fields never contain `:`), so keys are
 * unambiguous, and no NUL: the HTML tokenizer turns U+0000 in attribute values into U+FFFD, so
 * a NUL-joined key read back from `data-key` never matched (unchecking a field did nothing).
 */
export const tagChangeKey = (path: string, field: string) => `${field}:${path}`;

/** `m:ss` for a track length; never negative, seconds floored like `fmtDuration`. */
export const fmtTrackLength = (ms: number | null | undefined) => {
  if (ms == null || !Number.isFinite(ms)) return "";
  const total = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}`;
};

/**
 * Builds the apply payload from the preview: only taggable files the user kept checked, and
 * only the fields they kept checked. Files left with no fields are dropped.
 */
export function selectedTagEdits(
  files: readonly TagPreviewFile[],
  excludedFiles: ReadonlySet<string>,
  excludedKeys: ReadonlySet<string>,
): TagApplyFile[] {
  const out: TagApplyFile[] = [];
  for (const f of files) {
    if (!f.taggable || excludedFiles.has(f.path)) continue;
    const set: Partial<Record<TagField, string>> = {};
    for (const c of f.changes) {
      if (!excludedKeys.has(tagChangeKey(f.path, c.field))) set[c.field] = c.proposed;
    }
    if (Object.keys(set).length) out.push({ path: f.path, set });
  }
  return out;
}

/** "just now" / "5 min ago" / "3 h ago" / "2 days ago" / a date, for the undo banner. */
export function fmtAgo(iso: string, now = Date.now()): string {
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return "earlier";
  const min = Math.floor(Math.max(0, now - t) / 60_000);
  if (min < 1) return "just now";
  if (min < 60) return `${min} min ago`;
  const h = Math.floor(min / 60);
  if (h < 24) return `${h} h ago`;
  const d = Math.floor(h / 24);
  if (d < 14) return `${d} day${d === 1 ? "" : "s"} ago`;
  return `on ${new Date(t).toISOString().slice(0, 10)}`;
}

/** Banner line for one undoable earlier operation on the selected files. */
export function undoBannerText(c: TagUndoCandidate, selectedCount: number, now = Date.now()): string {
  const src = c.source === "discogs" ? "Discogs" : c.source === "musicbrainz" ? "MusicBrainz" : null;
  const n = c.paths.length;
  return [
    `Tagged ${fmtAgo(c.created_at, now)}${src ? ` from ${src}` : ""}`,
    c.release_label,
    `${n} of ${selectedCount} selected file${selectedCount === 1 ? "" : "s"}`,
  ]
    .filter(Boolean)
    .join(" · ");
}

/** Tag values to show on a track: `null` clears the field (Undo of a tag that was absent). */
export type TagValues = Partial<Record<TagField, string | null>>;

const intOrNull = (v: string | null | undefined) => {
  const n = v == null ? NaN : parseInt(v.trim(), 10);
  return Number.isFinite(n) ? n : null;
};
const textOrNull = (v: string | null | undefined) => (v != null && v.trim() ? v : null);

/** What the library scanner shows when a file has no title / artist / album tag (db/indexer.rs). */
function scannerFallback(t: Track, field: "title" | "artist" | "album"): string {
  const parts = t.path.split(/[\\/]/).filter(Boolean);
  const name = parts[parts.length - 1] ?? "";
  if (field === "title") return name.replace(/\.[^.]*$/, "") || "Untitled";
  if (field === "artist") return t.album_artist || "Unknown Artist"; // scanner: album artist, then artist
  return parts[parts.length - 2] ?? "Unknown Album";
}

/**
 * Shows written tags on a loaded track right away (optimistic UI). The next library rescan
 * replaces the row with what was read from the file, so this only needs to match the common
 * fields the views display. Returns whether anything changed.
 */
export function patchTrackFromTags(t: Track, set: TagValues): boolean {
  const before = JSON.stringify(t);
  for (const [field, v] of Object.entries(set) as [TagField, string | null][]) {
    switch (field) {
      case "title":
        t.title = textOrNull(v) ?? scannerFallback(t, "title");
        break;
      case "artist":
        t.artist = textOrNull(v) ?? scannerFallback(t, "artist");
        break;
      case "album":
        t.album = textOrNull(v) ?? scannerFallback(t, "album");
        break;
      case "album_artist":
        t.album_artist = textOrNull(v);
        break;
      case "track_number":
        t.track_no = intOrNull(v);
        break;
      case "date": {
        const y = v?.match(/\d{4}/)?.[0];
        t.year = y ? Number(y) : null;
        break;
      }
      case "genre":
        t.genre = textOrNull(v);
        break;
      case "label":
        t.label = textOrNull(v);
        break;
      case "catalog_number":
        t.catalog_number = textOrNull(v);
        break;
      case "discogs_release_id":
        t.discogs_release_id = intOrNull(v);
        break;
      default:
        break; // not shown in track rows; the rescan picks it up
    }
  }
  return JSON.stringify(t) !== before;
}

/** The edits that actually landed: all of them on a clean run, else those whose file is in
 *  `changed_paths` (resolved targets plus the caller's own path for each, e.g. canonical names). */
export function landedEdits<T extends { path: string }>(edits: readonly T[], res: TagApplyResult): T[] {
  if (!res.applied) return [];
  if (!res.failed && !res.skipped) return [...edits];
  const changed = new Set(res.changed_paths.map(pathKey));
  return edits.filter((e) => changed.has(pathKey(e.path)));
}

/** What Undo puts back for these edits: each field's value before the write (from the preview). */
export function previousValues(edits: readonly TagApplyFile[], files: readonly TagPreviewFile[]): { path: string; set: TagValues }[] {
  const byPath = new Map(files.map((f) => [pathKey(f.path), f]));
  return edits.map((e) => {
    const f = byPath.get(pathKey(e.path));
    const set: TagValues = {};
    for (const field of Object.keys(e.set) as TagField[]) {
      set[field] = f?.changes.find((c) => c.field === field)?.current ?? null;
    }
    return { path: e.path, set };
  });
}

/** Applies `edits` to every loaded track at those paths; returns how many tracks changed. */
export function reflectTagEdits(tracks: Iterable<Track>, edits: readonly { path: string; set: TagValues }[]): number {
  const want = new Map(edits.map((e) => [pathKey(e.path), e.set]));
  if (!want.size) return 0;
  let n = 0;
  for (const t of tracks) {
    let set = want.get(pathKey(t.path));
    if (set && t.cue_start_sample != null) {
      // One file, several CUE tracks: a file-level title / track number isn't any one track's.
      const { title: _title, track_number: _trackNo, ...rest } = set;
      set = rest;
    }
    if (set && patchTrackFromTags(t, set)) n++;
  }
  return n;
}
