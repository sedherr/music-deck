// Pure, deterministic playlist ordering and append-snap helpers.
// Kept DOM-free so both LibraryView and Node regression tests execute the exact same logic.

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

export interface SortablePlaylistEntry {
  entry_id: string;
  track_id: string | null;
}

export interface SortableTrackMeta {
  artist: string;
  album_artist: string | null;
  album: string;
  track_no: number | null;
  title: string;
}

export interface SelectedSortPlan {
  changed: boolean;
  orderedEntryIds: string[];
  slotIndices: number[];
}

/**
 * Sorts ONLY the entries whose `entry_id` is in `selectedEntryIds` in place across their
 * exact slot indices, ordering by (album_artist ?? artist, album, track_no ?? Infinity, title).
 * Unselected entries remain at their exact original positions.
 * Returns `changed: false` if fewer than 2 entries are selected or if they are already ordered.
 */
export function buildSelectedAlbumSortOrder(
  entries: readonly SortablePlaylistEntry[],
  selectedEntryIds: ReadonlySet<string>,
  getTrack: (trackId: string | null) => SortableTrackMeta | null,
): SelectedSortPlan {
  const orderedEntryIds = entries.map((e) => e.entry_id);
  const slotIndices: number[] = [];
  for (let i = 0; i < entries.length; i++) {
    if (selectedEntryIds.has(entries[i].entry_id)) {
      slotIndices.push(i);
    }
  }
  if (slotIndices.length < 2) {
    return { changed: false, orderedEntryIds, slotIndices };
  }

  const selected = slotIndices.map((slotIdx) => {
    const e = entries[slotIdx];
    return { e, t: getTrack(e.track_id), slotIdx };
  });

  selected.sort((a, b) => {
    if (!a.t && !b.t) return a.slotIdx - b.slotIdx;
    if (!a.t) return 1;
    if (!b.t) return -1;
    const trackA = a.t.track_no ?? Number.POSITIVE_INFINITY;
    const trackB = b.t.track_no ?? Number.POSITIVE_INFINITY;
    return (
      collator.compare(a.t.album_artist ?? a.t.artist, b.t.album_artist ?? b.t.artist) ||
      collator.compare(a.t.album, b.t.album) ||
      trackA - trackB ||
      collator.compare(a.t.title, b.t.title) ||
      a.slotIdx - b.slotIdx
    );
  });

  let changed = false;
  for (let k = 0; k < slotIndices.length; k++) {
    const targetSlot = slotIndices[k];
    const nextId = selected[k].e.entry_id;
    if (orderedEntryIds[targetSlot] !== nextId) {
      orderedEntryIds[targetSlot] = nextId;
      changed = true;
    }
  }

  return { changed, orderedEntryIds, slotIndices };
}

export interface AppendSnapPlan {
  newEntryIds: string[];
  visibleIndices: number[];
  firstVisibleIdx: number;
  lastVisibleIdx: number;
  hiddenByFilter: boolean;
}

/**
 * Locates newly appended playlist entries in the projected table by canonical `entry_id`
 * (never by `track_id`, which breaks when duplicate tracks already exist earlier in the playlist).
 */
export function computeAppendSnapPlan(
  rows: readonly { key: string }[],
  resEntries: readonly { entry_id: string }[],
  insertedCount: number,
): AppendSnapPlan {
  if (insertedCount <= 0 || resEntries.length === 0) {
    return {
      newEntryIds: [],
      visibleIndices: [],
      firstVisibleIdx: -1,
      lastVisibleIdx: -1,
      hiddenByFilter: false,
    };
  }
  const start = Math.max(0, resEntries.length - insertedCount);
  const newEntryIds = resEntries.slice(start).map((e) => e.entry_id);
  const newIdSet = new Set(newEntryIds);
  const visibleIndices: number[] = [];
  for (let i = 0; i < rows.length; i++) {
    if (newIdSet.has(rows[i].key)) {
      visibleIndices.push(i);
    }
  }
  if (visibleIndices.length === 0) {
    return {
      newEntryIds,
      visibleIndices,
      firstVisibleIdx: -1,
      lastVisibleIdx: -1,
      hiddenByFilter: true,
    };
  }
  return {
    newEntryIds,
    visibleIndices,
    firstVisibleIdx: visibleIndices[0],
    lastVisibleIdx: visibleIndices[visibleIndices.length - 1],
    hiddenByFilter: false,
  };
}

/**
 * Computes the scrollTop needed to cleanly show an appended range `[firstIdx, lastIdx]`:
 * - If the entire range fits in the viewport, aligns `lastIdx` with the bottom edge so every
 *   newly added row is visible at the bottom of the playlist.
 * - If the range is taller than the viewport, aligns `firstIdx` with the top edge so the user
 *   sees the beginning of the newly added block.
 */
export function computeRangeBottomScrollTop(
  firstIdx: number,
  lastIdx: number,
  rowHeight: number,
  viewportHeight: number,
): number {
  if (firstIdx < 0 || lastIdx < firstIdx || rowHeight <= 0) return 0;
  const blockHeight = (lastIdx - firstIdx + 1) * rowHeight;
  if (viewportHeight <= 0 || blockHeight > viewportHeight) {
    return Math.max(0, firstIdx * rowHeight);
  }
  return Math.max(0, (lastIdx + 1) * rowHeight - viewportHeight);
}
