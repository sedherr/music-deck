// Pure rule for loading Smart Crates saved by older versions (no DOM, so it is unit-tested).

/** The fields of a stored crate that this rule reads (stored data may be partial or malformed). */
export interface StoredCrateLike {
  playlistId?: unknown;
  facetSel?: unknown;
  artistSel?: unknown;
  albumMode?: unknown;
  albumSel?: unknown;
  bpmMin?: unknown;
  bpmMax?: unknown;
  camelotKey?: unknown;
  unplayedOnly?: unknown;
}

/** True when the crate filters anything: a browser pick, Unheard Gems, or a BPM / key / unplayed rule. */
export function crateHasCriteria(c: StoredCrateLike): boolean {
  return (
    c.facetSel != null ||
    c.artistSel != null ||
    c.albumSel != null ||
    (c.albumMode != null && c.albumMode !== "all") ||
    c.bpmMin != null ||
    c.bpmMax != null ||
    !!c.camelotKey ||
    !!c.unplayedOnly
  );
}

/**
 * v0.6.0 saved a crate made while a playlist was open as "that playlist, with no picks". Crates
 * are library-wide now, so without the playlist such a crate would show the whole library under
 * the old name. Drop it when it has no criteria of its own; keep it (as a library filter) otherwise.
 */
export function keepStoredCrate(c: unknown): c is StoredCrateLike {
  if (!c || typeof c !== "object") return false;
  const crate = c as StoredCrateLike;
  return crate.playlistId == null || crateHasCriteria(crate);
}
