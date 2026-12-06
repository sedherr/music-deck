// Stage 3 Galaxy data model:
// Normalizes 3D UMAP coordinates into [-60, 60], places unprojected live tracks
// in deterministic spherical halos around their release/moniker/label/genre centroid,
// and builds both Track-level (18k) and Album-level (~1.6k) star datasets.

import type { Track, UmapPoint } from "../api";

export interface StarNode {
  index: number;
  id: string; // representative track id
  track: Track;
  x: number;
  y: number;
  z: number;
  projected: boolean;
  isBeacon: boolean;
  isUnheardGem: boolean;
  isRepelled: boolean;
  color: [number, number, number];
  magnitude: number;
  trackIds: string[]; // 1 item in Tracks mode; all tracks in release in Albums mode
}

export interface GalaxyDataset {
  tracks: StarNode[];
  albums: StarNode[];
  trackById: Map<string, StarNode>;
  albumByTrackId: Map<string, StarNode>;
}

function percentile(sorted: number[], p: number): number {
  if (!sorted.length) return 0;
  const idx = (sorted.length - 1) * p;
  const lo = Math.floor(idx);
  const hi = Math.ceil(idx);
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (idx - lo);
}

function hash32(s: string): number {
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

export type GalaxyPalette = "starlight" | "harmonic" | "biolum" | "thermal";

export const GALAXY_BG: Record<GalaxyPalette, number> = {
  starlight: 0x07090e,
  harmonic: 0x08090e,
  biolum: 0x050a12,
  thermal: 0x0b0609,
};

/** 12-key Camelot wheel in perceptually balanced sRGB (matches ui-craft OKLCH ring). */
const CAMELOT_RGB: readonly [number, number, number][] = [
  [0.42, 0.85, 0.90], // 1A/1B Cyan-Teal
  [0.44, 0.88, 0.72], // 2A/2B Mint
  [0.52, 0.88, 0.56], // 3A/3B Green
  [0.74, 0.86, 0.44], // 4A/4B Lime-Gold
  [0.92, 0.78, 0.44], // 5A/5B Warm Amber
  [0.96, 0.62, 0.44], // 6A/6B Coral-Orange
  [0.96, 0.48, 0.52], // 7A/7B Rose-Red
  [0.94, 0.48, 0.74], // 8A/8B Magenta
  [0.78, 0.54, 0.94], // 9A/9B Violet
  [0.60, 0.62, 0.96], // 10A/10B Indigo
  [0.48, 0.74, 0.96], // 11A/11B Azure
  [0.46, 0.82, 0.96], // 12A/12B Ice-Blue
];

function camelotColor(key: string | null | undefined): [number, number, number] | null {
  if (!key) return null;
  const m = /^(\d+)[ABab]$/.exec(key.trim());
  if (!m) return null;
  const idx = (Number(m[1]) - 1) % 12;
  return CAMELOT_RGB[(idx + 12) % 12] ?? null;
}

/** Computes a star's RGB color under the selected Galaxy color scheme. */
export function computeNodeColor(node: StarNode, palette: GalaxyPalette): [number, number, number] {
  const { track: t, isBeacon, isUnheardGem, isRepelled } = node;
  if (palette === "starlight") {
    return starColor(t, isBeacon, isUnheardGem, isRepelled);
  }
  if (palette === "harmonic") {
    if (isRepelled) return [0.42, 0.24, 0.28];
    const cam = camelotColor(t.musical_key);
    if (isBeacon) return cam ? [Math.min(1, cam[0] + 0.22), Math.min(1, cam[1] + 0.18), Math.min(1, cam[2] + 0.12)] : [1.0, 0.88, 0.52];
    if (cam) return isUnheardGem ? [Math.min(1, cam[0] * 1.08), Math.min(1, cam[1] * 1.08), Math.min(1, cam[2] * 1.08)] : cam;
    return isUnheardGem ? [0.62, 0.88, 0.98] : [0.68, 0.72, 0.82];
  }
  if (palette === "biolum") {
    if (isBeacon) return [1.0, 0.72, 0.42]; // warm coral-amber beacon
    if (isUnheardGem) return [0.34, 0.98, 0.86]; // electric bioluminescent mint
    if (isRepelled) return [0.36, 0.20, 0.34];
    const f = Math.min(1, Math.max(0, (node.x + 55) / 110));
    return [0.36 + f * 0.46, 0.62 + (1 - f) * 0.28, 0.96 - f * 0.12];
  }
  // thermal (infrared)
  if (isBeacon) return [1.0, 0.90, 0.46]; // white-gold hot core
  if (isUnheardGem) return [1.0, 0.52, 0.36]; // bright ember-coral
  if (isRepelled) return [0.28, 0.16, 0.32];
  const prior = t.taste_prior ?? 0.5;
  if (prior >= 0.68) return [0.98, 0.44, 0.54];
  if (prior >= 0.42) return [0.76, 0.34, 0.76];
  return [0.42, 0.34, 0.78];
}

/** Astronomical starlight temperature palette (warm amber beacons -> cool blue-white). */
function starColor(t: Track, isBeacon: boolean, isUnheardGem: boolean, isRepelled: boolean): [number, number, number] {
  if (isBeacon) return [1.0, 0.86, 0.48]; // warm gold-white beacon
  if (isUnheardGem) return [0.56, 0.88, 1.0]; // crisp ice-cyan gem
  if (isRepelled) return [0.52, 0.24, 0.28]; // dim ember
  const prior = t.taste_prior ?? 0.5;
  if (prior >= 0.65) return [0.98, 0.94, 0.84];
  if (prior <= 0.3) return [0.64, 0.72, 0.92];
  return [0.82, 0.88, 0.98];
}

export function buildGalaxyDataset(tracks: Track[], umapPoints: UmapPoint[]): GalaxyDataset {
  const rawMap = new Map<string, UmapPoint>();
  for (const p of umapPoints) rawMap.set(p.id, p);

  const xs: number[] = [];
  const ys: number[] = [];
  const zs: number[] = [];
  for (const p of umapPoints) {
    xs.push(p.x);
    ys.push(p.y);
    zs.push(p.z);
  }
  xs.sort((a, b) => a - b);
  ys.sort((a, b) => a - b);
  zs.sort((a, b) => a - b);

  const mx = percentile(xs, 0.5);
  const my = percentile(ys, 0.5);
  const mz = percentile(zs, 0.5);
  const span = Math.max(
    1e-3,
    percentile(xs, 0.98) - percentile(xs, 0.02),
    percentile(ys, 0.98) - percentile(ys, 0.02),
    percentile(zs, 0.98) - percentile(zs, 0.02),
  );
  const scale = 110 / span;

  // Group projected coordinates by release, moniker, label, scene, genre for halo placement.
  const acc = new Map<string, { sx: number; sy: number; sz: number; n: number }>();
  const addAcc = (key: string | null | undefined, x: number, y: number, z: number) => {
    if (!key) return;
    let e = acc.get(key);
    if (!e) {
      e = { sx: 0, sy: 0, sz: 0, n: 0 };
      acc.set(key, e);
    }
    e.sx += x;
    e.sy += y;
    e.sz += z;
    e.n++;
  };

  for (const t of tracks) {
    const p = rawMap.get(t.id);
    if (!p) continue;
    const x = (p.x - mx) * scale;
    const y = (p.y - my) * scale;
    const z = (p.z - mz) * scale;
    if (t.release_id) addAcc(`rel:${t.release_id}`, x, y, z);
    if (t.moniker) addAcc(`mon:${t.moniker}`, x, y, z);
    if (t.label) addAcc(`lbl:${t.label}`, x, y, z);
    if (t.scene) {
      for (const s of t.scene.split(";")) addAcc(`scn:${s.trim()}`, x, y, z);
    }
    if (t.genre) {
      for (const g of t.genre.split(";")) addAcc(`gen:${g.trim()}`, x, y, z);
    }
  }

  const pickCentroid = (t: Track): [number, number, number] => {
    const keys: string[] = [];
    if (t.release_id) keys.push(`rel:${t.release_id}`);
    if (t.moniker) keys.push(`mon:${t.moniker}`);
    if (t.label) keys.push(`lbl:${t.label}`);
    if (t.scene) for (const s of t.scene.split(";")) keys.push(`scn:${s.trim()}`);
    if (t.genre) for (const g of t.genre.split(";")) keys.push(`gen:${g.trim()}`);
    for (const k of keys) {
      const e = acc.get(k);
      if (e && e.n > 0) return [e.sx / e.n, e.sy / e.n, e.sz / e.n];
    }
    return [0, 0, 0];
  };

  // Determine 0-play releases in 5.0★ / high-prior neighborhoods.
  const releaseStats = new Map<string, { plays: number; maxPrior: number; hasFive: boolean }>();
  for (const t of tracks) {
    const rk = t.release_id || `${t.artist}::${t.album}`;
    let st = releaseStats.get(rk);
    if (!st) {
      st = { plays: 0, maxPrior: 0, hasFive: false };
      releaseStats.set(rk, st);
    }
    st.plays += t.play_count;
    if ((t.taste_prior ?? 0) > st.maxPrior) st.maxPrior = t.taste_prior ?? 0;
    if (t.rating != null && t.rating >= 4.5) st.hasFive = true;
  }

  const trackNodes: StarNode[] = [];
  const trackById = new Map<string, StarNode>();

  for (let i = 0; i < tracks.length; i++) {
    const t = tracks[i];
    const p = rawMap.get(t.id);
    let x: number;
    let y: number;
    let z: number;
    let projected = false;
    if (p) {
      x = (p.x - mx) * scale;
      y = (p.y - my) * scale;
      z = (p.z - mz) * scale;
      projected = true;
    } else {
      const [cx, cy, cz] = pickCentroid(t);
      const h = hash32(t.id);
      const theta = ((h & 0xffff) / 65535) * Math.PI * 2;
      const phi = Math.acos(2 * (((h >>> 16) & 0xffff) / 65535) - 1);
      const r = 0.9 + ((h >>> 8) & 0xff) / 255;
      x = cx + r * Math.sin(phi) * Math.cos(theta);
      y = cy + r * Math.sin(phi) * Math.sin(theta);
      z = cz + r * Math.cos(phi);
    }

    const rk = t.release_id || `${t.artist}::${t.album}`;
    const rst = releaseStats.get(rk)!;
    const isBeacon = (t.rating != null && t.rating >= 4.5) || (t.taste_prior != null && t.taste_prior >= 0.84);
    const isUnheardGem = rst.plays === 0 && (rst.maxPrior >= 0.72 || rst.hasFive);
    const isRepelled = (t.rating != null && t.rating <= 1.0) || (t.nearest_neg_pole_sim != null && t.nearest_neg_pole_sim >= 0.78);
    const magnitude = isBeacon ? 1.55 : isUnheardGem ? 1.28 : isRepelled ? 0.62 : 0.82 + (t.taste_prior ?? 0.5) * 0.35;

    const node: StarNode = {
      index: i,
      id: t.id,
      track: t,
      x,
      y,
      z,
      projected,
      isBeacon,
      isUnheardGem,
      isRepelled,
      color: starColor(t, isBeacon, isUnheardGem, isRepelled),
      magnitude,
      trackIds: [t.id],
    };
    trackNodes.push(node);
    trackById.set(t.id, node);
  }

  // Album-level collapsed centroids (~1,660 releases).
  const albumGroups = new Map<string, StarNode[]>();
  for (const n of trackNodes) {
    const rk = n.track.release_id || `${n.track.artist}::${n.track.album}`;
    let arr = albumGroups.get(rk);
    if (!arr) {
      arr = [];
      albumGroups.set(rk, arr);
    }
    arr.push(n);
  }

  const albumNodes: StarNode[] = [];
  const albumByTrackId = new Map<string, StarNode>();
  let ai = 0;
  for (const group of albumGroups.values()) {
    let sx = 0;
    let sy = 0;
    let sz = 0;
    let rep = group[0];
    let anyBeacon = false;
    let anyGem = false;
    let allRepelled = true;
    const ids: string[] = [];
    for (const n of group) {
      sx += n.x;
      sy += n.y;
      sz += n.z;
      ids.push(n.id);
      if (n.isBeacon) anyBeacon = true;
      if (n.isUnheardGem) anyGem = true;
      if (!n.isRepelled) allRepelled = false;
      if ((n.track.taste_prior ?? 0) > (rep.track.taste_prior ?? 0)) rep = n;
    }
    const node: StarNode = {
      index: ai++,
      id: rep.id,
      track: rep.track,
      x: sx / group.length,
      y: sy / group.length,
      z: sz / group.length,
      projected: rep.projected,
      isBeacon: anyBeacon,
      isUnheardGem: anyGem,
      isRepelled: allRepelled,
      color: starColor(rep.track, anyBeacon, anyGem, allRepelled),
      magnitude: anyBeacon ? 1.65 : anyGem ? 1.38 : 1.05,
      trackIds: ids,
    };
    albumNodes.push(node);
    for (const tid of ids) albumByTrackId.set(tid, node);
  }

  return { tracks: trackNodes, albums: albumNodes, trackById, albumByTrackId };
}
