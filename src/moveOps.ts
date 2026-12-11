// Pure helpers for the Move Files preview (unit-tested without the WebView).

/** Must match `file_ops::FREE_SPACE_HEADROOM_BYTES`. */
export const FREE_SPACE_HEADROOM_BYTES = 256 * 1024 * 1024;

export interface SpaceShortfall {
  requiredBytes: number;
  freeBytes: number;
}

/**
 * Pre-flight free-space check for the files the user approved. Moves stage-copy one file at a
 * time and delete each source after verifying, so a same-volume move needs only the largest file
 * free; a cross-volume move needs the full total. Returns `null` when it fits or space is unknown.
 */
export function moveSpaceShortfall(
  selectedSizes: readonly number[],
  freeBytes: number | null | undefined,
  sameVolume: boolean,
): SpaceShortfall | null {
  if (freeBytes == null || !selectedSizes.length) return null;
  const requiredBytes = sameVolume
    ? selectedSizes.reduce((m, b) => Math.max(m, b), 0)
    : selectedSizes.reduce((a, b) => a + b, 0);
  if (requiredBytes === 0 || requiredBytes + FREE_SPACE_HEADROOM_BYTES <= freeBytes) return null;
  return { requiredBytes, freeBytes };
}
