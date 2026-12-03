// 3-tier semantic landmarks ("Planetarium Star-Chart") with spatial tightness
// filtering (drops diffuse umbrella tags) and 2D screen-space collision culling.

import * as THREE from "three";
import type { StarNode } from "./data";

export type LandmarkMode = "auto" | "macro" | "imprints" | "artists" | "off";

export interface Landmark {
  id: string;
  label: string;
  tier: 1 | 2 | 3; // 1 = Scenes & tight Genres, 2 = Imprints, 3 = Artists
  x: number;
  y: number;
  z: number;
  count: number;
  albumCount: number;
  memberIndices: number[];
}

export function buildLandmarks(nodes: StarNode[]): Landmark[] {
  const buckets = new Map<string, { label: string; tier: 1 | 2 | 3; indices: number[]; albums: Set<string> }>();
  const add = (key: string, label: string, tier: 1 | 2 | 3, idx: number, albumKey: string) => {
    let b = buckets.get(key);
    if (!b) {
      b = { label, tier, indices: [], albums: new Set() };
      buckets.set(key, b);
    }
    b.indices.push(idx);
    b.albums.add(albumKey);
  };

  const UMBRELLA_T1 = new Set(["electronic", "stage & screen"]);

  for (let i = 0; i < nodes.length; i++) {
    const n = nodes[i];
    const t = n.track;
    const ak = t.release_id || `${t.artist}::${t.album}`;
    if (t.scene) {
      for (const s of t.scene.split(";")) {
        const clean = s.trim();
        if (clean && !UMBRELLA_T1.has(clean.toLowerCase())) add(`t1:${clean.toLowerCase()}`, clean, 1, i, ak);
      }
    }
    if (t.genre) {
      for (const g of t.genre.split(";")) {
        const clean = g.trim();
        if (clean && !UMBRELLA_T1.has(clean.toLowerCase())) add(`t1:${clean.toLowerCase()}`, clean, 1, i, ak);
      }
    }
    if (t.label) {
      const clean = t.label.trim();
      if (clean) add(`t2:${clean.toLowerCase()}`, clean, 2, i, ak);
    }
    const artist = (t.moniker || t.artist || "").trim();
    if (artist && artist !== "Various Artists" && artist !== "Unknown Artist") {
      add(`t3:${artist.toLowerCase()}`, artist, 3, i, ak);
    }
  }

  const total = Math.max(1, nodes.length);
  const out: Landmark[] = [];

  for (const [id, b] of buckets) {
    const count = b.indices.length;
    const minCount = b.tier === 1 ? 24 : b.tier === 2 ? 18 : 16;
    if (count < minCount) continue;
    if (b.tier === 1 && count > total * 0.22) continue; // drop umbrella tags like Electronic

    let sx = 0;
    let sy = 0;
    let sz = 0;
    for (const idx of b.indices) {
      sx += nodes[idx].x;
      sy += nodes[idx].y;
      sz += nodes[idx].z;
    }
    const cx = sx / count;
    const cy = sy / count;
    const cz = sz / count;

    let distSum = 0;
    for (const idx of b.indices) {
      const dx = nodes[idx].x - cx;
      const dy = nodes[idx].y - cy;
      const dz = nodes[idx].z - cz;
      distSum += Math.sqrt(dx * dx + dy * dy + dz * dz);
    }
    const spread = distSum / count;
    const maxSpread = b.tier === 1 ? 36 : b.tier === 2 ? 30 : 24;
    if (spread > maxSpread) continue;

    out.push({
      id,
      label: b.label,
      tier: b.tier,
      x: cx,
      y: cy,
      z: cz,
      count,
      albumCount: b.albums.size,
      memberIndices: b.indices,
    });
  }

  out.sort((a, b) => b.count - a.count);
  return out;
}

export interface ProjectedLandmark {
  landmark: Landmark;
  sx: number;
  sy: number;
  opacity: number;
}

const _v = new THREE.Vector3();

export function projectLandmarks(
  landmarks: Landmark[],
  mode: LandmarkMode,
  camera: THREE.PerspectiveCamera,
  camDist: number,
  width: number,
  height: number,
  hasSpotlight = false,
  hasPathStrip = false,
): ProjectedLandmark[] {
  if (mode === "off" || width <= 0 || height <= 0) return [];

  const wantTier: 1 | 2 | 3 =
    mode === "macro"
      ? 1
      : mode === "imprints"
        ? 2
        : mode === "artists"
          ? 3
          : camDist > 92
            ? 1
            : camDist > 48
              ? 2
              : 3;

  const visible: ProjectedLandmark[] = [];
  const boxes: [number, number, number, number][] = [];

  for (const lm of landmarks) {
    if (lm.tier !== wantTier) continue;
    _v.set(lm.x, lm.y, lm.z).project(camera);
    if (_v.z < -1 || _v.z > 1) continue;

    const sx = (_v.x * 0.5 + 0.5) * width;
    const sy = (-_v.y * 0.5 + 0.5) * height;
    const bottomSafe = hasPathStrip ? height - 118 : height - 42;
    if (sx < 40 || sx > width - 40 || sy < 62 || sy > bottomSafe) continue;
    if (hasSpotlight && sy < 104 && Math.abs(sx - width * 0.5) < 230) continue;

    const w = Math.min(200, lm.label.length * 7.2 + 24);
    const h = 24;
    const x0 = sx - w * 0.5;
    const y0 = sy - h * 0.5;
    const x1 = sx + w * 0.5;
    const y1 = sy + h * 0.5;

    let collides = false;
    for (const [bx0, by0, bx1, by1] of boxes) {
      if (x0 < bx1 && x1 > bx0 && y0 < by1 && y1 > by0) {
        collides = true;
        break;
      }
    }
    if (collides) continue;

    boxes.push([x0, y0, x1, y1]);
    visible.push({ landmark: lm, sx, sy, opacity: 0.9 });
    if (visible.length >= 12) break;
  }

  return visible;
}
