// Pure text matching for the Library browser and Ctrl+K search.
// DOM-free so LibraryView, main.ts and the Node regression tests run the exact same logic.

import type { Track } from "./api";

/** Accent-, case- and width-insensitive form (full-width "ＴＥＡＲ" → "tear", "é" → "e"). */
export function foldText(s: string): string {
  // Accents come off Latin/Greek/Cyrillic letters only: kana voicing marks (パ vs ハ) carry meaning.
  return s
    .normalize("NFKD")
    .replace(/([\p{Script=Latin}\p{Script=Greek}\p{Script=Cyrillic}])\p{M}+/gu, "$1")
    .normalize("NFC")
    .toLowerCase();
}

/**
 * `foldText` with every space, symbol and punctuation mark dropped, so letter-spaced names
 * ("t e l e p a t h"), decorated names ("▒disease▒", "--DLM") and "AC/DC" all match plainly.
 */
export function compactText(s: string): string {
  return foldText(s).replace(/[^\p{L}\p{N}]+/gu, "");
}

// ------------------------------------------------------------------ type-to-jump

/** Collects quick keystrokes into one query; a pause longer than `resetMs` starts a new one. */
export class TypeAhead {
  private buf = "";
  private last = -Infinity;
  constructor(private resetMs = 900) {}

  push(ch: string, now: number): string {
    if (now - this.last > this.resetMs) this.buf = "";
    this.last = now;
    this.buf += ch;
    return this.buf;
  }

  reset() {
    this.buf = "";
    this.last = -Infinity;
  }
}

/**
 * Index of the label a type-to-jump `query` lands on, or -1.
 * - Rows before `firstIdx` (the "All …" row) are never targets.
 * - Matches the start of the compacted label, so "dlm" finds "--DLM" and "telepath" finds
 *   "t e l e p a t h テレパシー能力者"; failing that, the start of any word.
 * - One letter typed repeatedly ("ttt") cycles through the labels starting with it, from the
 *   row after `current`, like foobar2000 and Explorer.
 */
export function typeaheadTarget(labels: readonly string[], query: string, current: number, firstIdx = 1): number {
  if (!query) return -1;
  const repeated = query.length > 1 && [...query].every((c) => c === query[0]);
  const q = compactText(repeated ? query[0] : query);
  if (!q) return -1;
  const n = labels.length;
  if (n <= firstIdx) return -1;
  // A fresh query searches from the top; a repeated letter (or a single letter while already on a
  // match for it) moves on to the next match.
  const cycling = repeated || (query.length === 1 && current >= firstIdx && compactText(labels[current] ?? "").startsWith(q));
  const start = cycling ? current + 1 : firstIdx;
  const order: number[] = [];
  for (let k = 0; k < n - firstIdx; k++) {
    const i = firstIdx + ((start - firstIdx + k + (n - firstIdx)) % (n - firstIdx));
    order.push(i);
  }
  for (const i of order) if (compactText(labels[i]).startsWith(q)) return i;
  // Word-start fallback ("hecker" → "Tim Hecker") needs 2+ letters, and ignores the 1-letter
  // "words" of letter-spaced names, so a single "a" never lands on "t e l e p a t h".
  const fq = repeated ? "" : foldText(query).trim();
  if (fq.length >= 2) {
    for (const i of order) {
      if (foldText(labels[i]).split(/[^\p{L}\p{N}]+/u).some((w) => w.length >= 2 && w.startsWith(fq))) return i;
    }
  }
  return -1;
}

// ------------------------------------------------------------------ Ctrl+K search

/** How well `name` answers `query` (0 = no match). Exact > prefix > word prefix > contains. */
export function scoreName(name: string, query: string): number {
  const cq = compactText(query);
  if (!cq) return 0;
  const cn = compactText(name);
  if (!cn) return 0;
  if (cn === cq) return 100;
  if (cn.startsWith(cq)) return 80;
  const tokens = foldText(query).split(/\s+/).filter(Boolean);
  const fn = foldText(name);
  const words = fn.split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  if (tokens.length && tokens.every((tk) => words.some((w) => w.startsWith(compactText(tk) || tk)))) return 60;
  if (cn.includes(cq) || (tokens.length && tokens.every((tk) => fn.includes(tk)))) return 40;
  return 0;
}

export interface ArtistHit {
  /** The Moniker browser key (`moniker ?? artist`). */
  key: string;
  label: string;
  tracks: number;
  albums: number;
  score: number;
}

export interface AlbumHit {
  /** Same key as the browser's Album column. */
  key: string;
  label: string;
  artist: string;
  /** Moniker shared by every track on the album, so the browser can show artist → album; null for compilations. */
  artistKey: string | null;
  year: number | null;
  tracks: number;
  score: number;
}

export interface SearchIndex {
  tracks: readonly Track[];
  /** Per track: folded text of every searchable field. */
  hay: string[];
  /** Per track: `hay` compacted (no spaces/symbols). */
  hayCompact: string[];
  artists: { key: string; names: string[]; tracks: number; albums: Set<string> }[];
  albums: { key: string; label: string; artist: string; artistKey: string | null; year: number | null; tracks: number }[];
}

export const albumKeyOf = (t: Pick<Track, "album" | "album_artist" | "artist">) => `${t.album}␟${t.album_artist ?? t.artist}`;
export const monikerOf = (t: Pick<Track, "moniker" | "artist">) => (t.moniker ?? t.artist)?.trim() || "—";

function flattenStrings(v: unknown, out: string[]) {
  if (typeof v === "string") out.push(v);
  else if (Array.isArray(v)) v.forEach((x) => flattenStrings(x, out));
  else if (v && typeof v === "object") Object.values(v).forEach((x) => flattenStrings(x, out));
}

export function buildSearchIndex(tracks: readonly Track[]): SearchIndex {
  const hay: string[] = [];
  const hayCompact: string[] = [];
  const artists = new Map<string, { key: string; names: Set<string>; tracks: number; albums: Set<string> }>();
  const albums = new Map<string, { key: string; label: string; artist: string; artistKey: string | null; year: number | null; tracks: number }>();
  for (const t of tracks) {
    const parts = [t.title, t.artist, t.album, t.album_artist ?? "", t.moniker ?? "", t.creator ?? "", t.label ?? "", t.genre ?? "", t.scene ?? ""];
    const variants: string[] = [];
    if (t.script_variants_json) {
      try {
        flattenStrings(JSON.parse(t.script_variants_json), variants);
      } catch {
        variants.push(t.script_variants_json);
      }
    }
    parts.push(...variants);
    const folded = foldText(parts.join("\u0001"));
    hay.push(folded);
    hayCompact.push(folded.replace(/[^\p{L}\p{N}]+/gu, ""));

    const ak = albumKeyOf(t);
    const mk = monikerOf(t);
    let a = artists.get(mk);
    if (!a) artists.set(mk, (a = { key: mk, names: new Set([mk]), tracks: 0, albums: new Set() }));
    a.tracks++;
    a.albums.add(ak);
    if (t.artist && t.artist !== mk) a.names.add(t.artist);
    for (const v of variants) if (v.length < 120) a.names.add(v);

    let al = albums.get(ak);
    if (!al) albums.set(ak, (al = { key: ak, label: t.album || "—", artist: t.album_artist ?? t.artist, artistKey: mk, year: t.year, tracks: 0 }));
    al.tracks++;
    if (al.artistKey !== null && al.artistKey !== mk) al.artistKey = null; // mixed artists: a compilation
  }
  return {
    tracks,
    hay,
    hayCompact,
    artists: [...artists.values()].map((a) => ({ ...a, names: [...a.names] })),
    albums: [...albums.values()],
  };
}

export interface SearchResults {
  artists: ArtistHit[];
  albums: AlbumHit[];
  tracks: Track[];
}

export function searchLibrary(idx: SearchIndex, query: string, limits = { artists: 6, albums: 8, tracks: 40 }): SearchResults {
  const q = query.trim();
  const cq = compactText(q);
  if (!cq) return { artists: [], albums: [], tracks: [] };

  const artists: ArtistHit[] = [];
  for (const a of idx.artists) {
    let s = 0;
    for (const n of a.names) s = Math.max(s, scoreName(n, q));
    if (s) artists.push({ key: a.key, label: a.key, tracks: a.tracks, albums: a.albums.size, score: s });
  }
  artists.sort((x, y) => y.score - x.score || y.tracks - x.tracks);

  const albums: AlbumHit[] = [];
  for (const al of idx.albums) {
    const s = Math.max(scoreName(al.label, q), Math.floor(scoreName(al.artist, q) * 0.5));
    if (s) albums.push({ ...al, score: s });
  }
  albums.sort((x, y) => y.score - x.score || y.tracks - x.tracks);

  // Tracks: every whitespace token in the folded text, or the whole query compacted.
  const tokens = foldText(q).split(/\s+/).filter(Boolean);
  const strong: Track[] = [];
  const weak: Track[] = [];
  for (let i = 0; i < idx.tracks.length && strong.length + weak.length < 400; i++) {
    const hit = tokens.every((tk) => idx.hay[i].includes(tk)) || idx.hayCompact[i].includes(cq);
    if (!hit) continue;
    const t = idx.tracks[i];
    (scoreName(t.title, q) >= 80 || scoreName(t.artist, q) >= 80 || scoreName(t.moniker ?? "", q) >= 80 ? strong : weak).push(t);
  }

  return {
    artists: artists.slice(0, limits.artists),
    albums: albums.slice(0, limits.albums),
    tracks: [...strong, ...weak].slice(0, limits.tracks),
  };
}

/**
 * True when a Ctrl+K query reads as a description of a sound ("warm dub techno with vinyl
 * crackle") rather than a name: no artist or album answers it well, and few tracks match by text.
 * The dropdown then lists Sounds Similar first instead of under empty library sections.
 */
export function prefersSoundSearch(query: string, res: SearchResults): boolean {
  const words = foldText(query).split(/\s+/).filter(Boolean);
  if (compactText(query).length < 3) return false;
  const strongName =
    res.artists.some((a) => a.score >= 80) ||
    res.albums.some((a) => a.score >= 80) ||
    res.tracks.some((t) => scoreName(t.title, query) >= 80);
  if (strongName) return false;
  if (!res.artists.length && !res.albums.length && res.tracks.length < 3) return true;
  return words.length >= 3 && res.tracks.length < 5;
}
