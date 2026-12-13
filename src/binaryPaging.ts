// Zero-JSON binary IPC codec (`MDPG` v1) + LRU paged window cache + packed `u32` bulk selection
// encoder for 150k-row VirtualList scrolling at 120fps (`RFC_001` §6).
// Pure (no DOM), unit-tested in Node via `scripts/regression-tests.mjs`.

export const MDPG_MAGIC_0 = 0x4d; // 'M'
export const MDPG_MAGIC_1 = 0x44; // 'D'
export const MDPG_MAGIC_2 = 0x50; // 'P'
export const MDPG_MAGIC_3 = 0x47; // 'G'
export const MDPG_VERSION = 1;
export const MDPG_HEADER_BYTES = 16;
export const MDPG_FIXED_ROW_BYTES = 40;

export interface PagedTrackRow {
  denseId: number;
  id: string;
  title: string;
  artist: string;
  album: string;
  codec: string | null;
  musicalKey: string | null;
  path: string;
  durationMs: number | null;
  trackNo: number | null;
  year: number | null;
  sampleRate: number | null;
  bitDepth: number | null;
  channels: number | null;
  playCount: number;
  bpm: number | null;
  dr: number | null;
  rating: number | null;
  tastePrior: number | null;
  hasCue: boolean;
  hasAtlas: boolean;
}

export interface DecodedTrackWindow {
  totalRows: number;
  rows: PagedTrackRow[];
}

const utf8Decoder = new TextDecoder("utf-8");
const utf8Encoder = new TextEncoder();

/** Decodes an `MDPG` v1 little-endian binary window returned by `fetch_track_window_bin`. */
export function decodeTrackWindowBin(buf: ArrayBuffer | Uint8Array): DecodedTrackWindow {
  const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf);
  if (bytes.byteLength < MDPG_HEADER_BYTES) {
    throw new Error(`MDPG buffer truncated: ${bytes.byteLength} bytes`);
  }
  if (
    bytes[0] !== MDPG_MAGIC_0 ||
    bytes[1] !== MDPG_MAGIC_1 ||
    bytes[2] !== MDPG_MAGIC_2 ||
    bytes[3] !== MDPG_MAGIC_3
  ) {
    throw new Error("Invalid MDPG magic header");
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const version = view.getUint16(4, true);
  if (version !== MDPG_VERSION) {
    throw new Error(`Unsupported MDPG version: ${version}`);
  }
  const totalRows = view.getUint32(8, true);
  const rowCount = view.getUint32(12, true);
  const rows: PagedTrackRow[] = new Array(rowCount);

  let pos = MDPG_HEADER_BYTES;
  const readStr = (): string => {
    if (pos + 2 > bytes.byteLength) throw new Error("MDPG truncated string length");
    const len = view.getUint16(pos, true);
    pos += 2;
    if (pos + len > bytes.byteLength) throw new Error("MDPG truncated string payload");
    const s = len === 0 ? "" : utf8Decoder.decode(bytes.subarray(pos, pos + len));
    pos += len;
    return s;
  };

  for (let i = 0; i < rowCount; i++) {
    if (pos + MDPG_FIXED_ROW_BYTES > bytes.byteLength) {
      throw new Error(`MDPG truncated row ${i}`);
    }
    const denseId = view.getUint32(pos, true);
    const durationMsRaw = view.getInt32(pos + 4, true);
    const trackNoRaw = view.getInt32(pos + 8, true);
    const yearRaw = view.getInt32(pos + 12, true);
    const sampleRateRaw = view.getInt32(pos + 16, true);
    const bitDepthRaw = view.getInt16(pos + 20, true);
    const channelsRaw = view.getInt16(pos + 22, true);
    const playCount = view.getInt32(pos + 24, true);
    const bpmRaw = view.getInt32(pos + 28, true);
    const drRaw = view.getInt16(pos + 32, true);
    const ratingRaw = view.getInt16(pos + 34, true);
    const tastePriorRaw = view.getInt16(pos + 36, true);
    const rowFlags = view.getUint16(pos + 38, true);
    pos += MDPG_FIXED_ROW_BYTES;

    const id = readStr();
    const title = readStr();
    const artist = readStr();
    const album = readStr();
    const codec = readStr();
    const musicalKey = readStr();
    const path = readStr();

    rows[i] = {
      denseId,
      id,
      title,
      artist,
      album,
      codec: codec || null,
      musicalKey: musicalKey || null,
      path,
      durationMs: durationMsRaw >= 0 ? durationMsRaw : null,
      trackNo: trackNoRaw >= 0 ? trackNoRaw : null,
      year: yearRaw >= 0 ? yearRaw : null,
      sampleRate: sampleRateRaw >= 0 ? sampleRateRaw : null,
      bitDepth: bitDepthRaw >= 0 ? bitDepthRaw : null,
      channels: channelsRaw >= 0 ? channelsRaw : null,
      playCount,
      bpm: bpmRaw >= 0 ? bpmRaw / 10 : null,
      dr: drRaw >= 0 ? drRaw / 10 : null,
      rating: ratingRaw >= 0 ? ratingRaw / 10 : null,
      tastePrior: tastePriorRaw !== -32768 ? tastePriorRaw / 1000 : null,
      hasCue: (rowFlags & 1) !== 0,
      hasAtlas: (rowFlags & 2) !== 0,
    };
  }

  return { totalRows, rows };
}

/** Encodes rows into an `MDPG` v1 little-endian binary window (used by previewBackend & tests). */
export function encodeTrackWindowBin(rows: readonly PagedTrackRow[], totalRows = rows.length): ArrayBuffer {
  const encodedStrings: Uint8Array[][] = rows.map((r) => [
    utf8Encoder.encode(r.id),
    utf8Encoder.encode(r.title),
    utf8Encoder.encode(r.artist),
    utf8Encoder.encode(r.album),
    utf8Encoder.encode(r.codec ?? ""),
    utf8Encoder.encode(r.musicalKey ?? ""),
    utf8Encoder.encode(r.path),
  ]);
  let totalBytes = MDPG_HEADER_BYTES;
  for (const strs of encodedStrings) {
    totalBytes += 40;
    for (const s of strs) totalBytes += 2 + Math.min(s.byteLength, 0xffff);
  }
  const out = new ArrayBuffer(totalBytes);
  const bytes = new Uint8Array(out);
  const view = new DataView(out);
  bytes[0] = MDPG_MAGIC_0;
  bytes[1] = MDPG_MAGIC_1;
  bytes[2] = MDPG_MAGIC_2;
  bytes[3] = MDPG_MAGIC_3;
  view.setUint16(4, MDPG_VERSION, true);
  view.setUint16(6, 0, true);
  view.setUint32(8, totalRows >>> 0, true);
  view.setUint32(12, rows.length >>> 0, true);

  let pos = MDPG_HEADER_BYTES;
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i];
    view.setUint32(pos, r.denseId >>> 0, true);
    view.setInt32(pos + 4, r.durationMs ?? -1, true);
    view.setInt32(pos + 8, r.trackNo ?? -1, true);
    view.setInt32(pos + 12, r.year ?? -1, true);
    view.setInt32(pos + 16, r.sampleRate ?? -1, true);
    view.setInt16(pos + 20, r.bitDepth ?? -1, true);
    view.setInt16(pos + 22, r.channels ?? -1, true);
    view.setInt32(pos + 24, r.playCount, true);
    view.setInt32(pos + 28, r.bpm != null ? Math.round(r.bpm * 10) : -1, true);
    view.setInt16(pos + 32, r.dr != null ? Math.round(r.dr * 10) : -1, true);
    view.setInt16(pos + 34, r.rating != null ? Math.round(r.rating * 10) : -1, true);
    view.setInt16(pos + 36, r.tastePrior != null ? Math.round(r.tastePrior * 1000) : -32768, true);
    view.setUint16(pos + 38, (r.hasCue ? 1 : 0) | (r.hasAtlas ? 2 : 0), true);
    pos += 40;
    for (const s of encodedStrings[i]) {
      const len = Math.min(s.byteLength, 0xffff);
      view.setUint16(pos, len, true);
      pos += 2;
      bytes.set(s.subarray(0, len), pos);
      pos += len;
    }
  }
  return out;
}

/**
 * Packs dense `u32` row IDs into a tightly packed little-endian `Uint8Array`
 * (50,000 tracks = exactly 200,000 bytes = 200 KB).
 */
export function encodeDenseSelectionBin(denseIds: readonly number[] | Uint32Array): Uint8Array {
  const n = denseIds.length;
  const out = new Uint8Array(n * 4);
  const view = new DataView(out.buffer);
  for (let i = 0; i < n; i++) {
    view.setUint32(i * 4, denseIds[i] >>> 0, true);
  }
  return out;
}

/** LRU paged window cache keyed by `(projectionId, pageIndex)` with coalesced in-flight fetches. */
export class PagedWindowCache {
  private projectionId = 0;
  private totalRows = 0;
  private pages = new Map<number, PagedTrackRow[]>();
  private inflight = new Map<number, Promise<PagedTrackRow[]>>();

  constructor(
    readonly pageSize: number,
    readonly maxCachedPages: number,
    private readonly fetchPageBin: (offset: number, limit: number) => Promise<ArrayBuffer>,
    private readonly onPageLoaded?: () => void,
  ) {}

  reset(projectionId: number, totalRows: number) {
    if (this.projectionId !== projectionId) {
      this.projectionId = projectionId;
      this.pages.clear();
      this.inflight.clear();
    }
    this.totalRows = totalRows;
  }

  getTotalRows(): number {
    return this.totalRows;
  }

  getCachedPageCount(): number {
    return this.pages.size;
  }

  /** Synchronously returns a cached row or `null` while triggering a coalesced page fetch. */
  getRow(index: number): PagedTrackRow | null {
    if (index < 0 || index >= this.totalRows) return null;
    const pageIndex = Math.floor(index / this.pageSize);
    const cached = this.pages.get(pageIndex);
    if (cached) {
      // Refresh LRU recency.
      this.pages.delete(pageIndex);
      this.pages.set(pageIndex, cached);
      return cached[index - pageIndex * this.pageSize] ?? null;
    }
    void this.ensurePage(pageIndex);
    return null;
  }

  /** Fetches (or awaits an in-flight fetch of) `pageIndex` for the current projection. */
  ensurePage(pageIndex: number): Promise<PagedTrackRow[]> {
    const existing = this.pages.get(pageIndex);
    if (existing) return Promise.resolve(existing);
    const pending = this.inflight.get(pageIndex);
    if (pending) return pending;

    const projAtStart = this.projectionId;
    const offset = pageIndex * this.pageSize;
    const p = this.fetchPageBin(offset, this.pageSize)
      .then((buf) => {
        const decoded = decodeTrackWindowBin(buf);
        if (this.projectionId !== projAtStart) return [];
        this.totalRows = decoded.totalRows;
        this.pages.set(pageIndex, decoded.rows);
        while (this.pages.size > this.maxCachedPages) {
          const oldest = this.pages.keys().next().value;
          if (oldest === undefined) break;
          this.pages.delete(oldest);
        }
        this.onPageLoaded?.();
        return decoded.rows;
      })
      .finally(() => {
        if (this.inflight.get(pageIndex) === p) {
          this.inflight.delete(pageIndex);
        }
      });

    this.inflight.set(pageIndex, p);
    return p;
  }
}
