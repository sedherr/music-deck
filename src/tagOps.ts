// Pure helpers for the auto-tagger dialog (unit-tested without the WebView).

import type { TagApplyFile, TagField, TagPreviewFile, TagUndoCandidate } from "./api";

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

/** Path comparison key: separators unified; case-folded for Windows drive/UNC paths. */
export const tagPathKey = (p: string) => {
  const s = p.trim().replace(/^\\\\\?\\/, "").replace(/\//g, "\\");
  return /^[A-Za-z]:|^\\\\/.test(s) ? s.toLowerCase() : s;
};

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
