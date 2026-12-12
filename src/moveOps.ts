// Pure helpers for the Move Files preview (unit-tested without the WebView).

/** Must match `file_ops::FREE_SPACE_HEADROOM_BYTES`. */
export const FREE_SPACE_HEADROOM_BYTES = 256 * 1024 * 1024;

export interface SpaceShortfall {
  requiredBytes: number;
  freeBytes: number;
}

export interface SizedMoveItem {
  size_bytes: number;
  /** Source on the destination volume (per item; a batch may mix volumes). */
  sameVolume: boolean;
}

/** Mirrors `file_ops::required_move_bytes`: all cross-volume bytes + the largest same-volume file. */
export function requiredMoveBytes(items: readonly SizedMoveItem[]): number {
  let cross = 0;
  let sameMax = 0;
  for (const it of items) {
    if (it.sameVolume) sameMax = Math.max(sameMax, it.size_bytes);
    else cross += it.size_bytes;
  }
  return cross + sameMax;
}

/**
 * Pre-flight free-space check for the files the user approved. Moves stage-copy one file at a
 * time and delete each source after verifying, so a same-volume file needs only its own size
 * free while it is staged; cross-volume files all land before their sources go. Returns `null`
 * when it fits or space is unknown.
 */
export function moveSpaceShortfall(
  selected: readonly SizedMoveItem[],
  freeBytes: number | null | undefined,
): SpaceShortfall | null {
  if (freeBytes == null || !selected.length) return null;
  const requiredBytes = requiredMoveBytes(selected);
  if (requiredBytes === 0 || requiredBytes + FREE_SPACE_HEADROOM_BYTES <= freeBytes) return null;
  return { requiredBytes, freeBytes };
}

export interface MoveRow {
  source: string;
  is_companion: boolean;
  status: string;
}

const parentDir = (p: string) => p.slice(0, Math.max(p.lastIndexOf("\\"), p.lastIndexOf("/"))).toLowerCase();

/**
 * Companion files (cue, cover, log…) held back because the user unchecked an audio file from
 * the same source folder: a partial album keeps its CUE sheet and artwork with the files left
 * behind.
 */
export function heldCompanions(items: readonly MoveRow[], excluded: ReadonlySet<string>): Set<string> {
  // A folder is partial when any of its audio stays behind: unticked, or not movable at all
  // (conflict / blocked / error). Its .cue, cover and logs then stay with what remains.
  const partialFolders = new Set(
    items.filter((i) => !i.is_companion && (i.status !== "ready" || excluded.has(i.source))).map((i) => parentDir(i.source)),
  );
  return new Set(items.filter((i) => i.is_companion && partialFolders.has(parentDir(i.source))).map((i) => i.source));
}
