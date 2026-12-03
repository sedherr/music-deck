// Cover art from music-core atlases: `atlas_<id>.webp` + per-track `[u0, v0, u1, v1]`.
// Each atlas is fetched once over IPC, decoded once into an ImageBitmap and cached.

import { api, type Track } from "./api";

const bitmaps = new Map<number, Promise<ImageBitmap | null>>();

export function atlasBitmap(atlasId: number): Promise<ImageBitmap | null> {
  let p = bitmaps.get(atlasId);
  if (!p) {
    p = api
      .loadCoverAtlas(atlasId)
      .then((buf) => createImageBitmap(new Blob([buf], { type: "image/webp" })))
      .catch(() => null);
    bitmaps.set(atlasId, p);
  }
  return p;
}

function placeholder(ctx: CanvasRenderingContext2D, w: number, h: number, t: Track | null, hidden: boolean) {
  ctx.fillStyle = "#2b2b2b";
  ctx.fillRect(0, 0, w, h);
  ctx.fillStyle = "#5c5c5c";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.font = `400 ${Math.round(h * 0.38)}px 'Segoe UI', system-ui, sans-serif`;
  const glyph = hidden ? "?" : (t?.album || t?.title || "♪").trim().charAt(0).toUpperCase() || "♪";
  ctx.fillText(glyph, w / 2, h / 2 + 1);
}

/**
 * Draws `track`'s cover into `canvas` (DPR-aware). `hidden` renders a blind placeholder
 * for unrevealed Omakase picks. Stale async draws are dropped via a per-canvas token.
 */
export async function drawCover(canvas: HTMLCanvasElement, track: Track | null, hidden = false): Promise<void> {
  const dpr = window.devicePixelRatio || 1;
  const cssW = canvas.clientWidth || canvas.width;
  const cssH = canvas.clientHeight || canvas.height;
  const w = Math.max(1, Math.round(cssW * dpr));
  const h = Math.max(1, Math.round(cssH * dpr));
  if (canvas.width !== w || canvas.height !== h) {
    canvas.width = w;
    canvas.height = h;
  }
  const token = `${track?.id ?? "none"}:${hidden ? 1 : 0}:${w}x${h}`;
  canvas.dataset.token = token;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  placeholder(ctx, w, h, track, hidden);
  if (hidden || !track || track.atlas_id == null || !track.atlas_uv) return;

  const bmp = await atlasBitmap(track.atlas_id);
  if (!bmp || canvas.dataset.token !== token) return;
  let [u0, v0, u1, v1] = track.atlas_uv;
  // Accept pixel rects as well as normalized UVs.
  if (Math.max(u0, v0, u1, v1) > 1.0001) {
    u0 /= bmp.width;
    u1 /= bmp.width;
    v0 /= bmp.height;
    v1 /= bmp.height;
  }
  const sx = u0 * bmp.width;
  const sy = v0 * bmp.height;
  const sw = Math.max(1, (u1 - u0) * bmp.width);
  const sh = Math.max(1, (v1 - v0) * bmp.height);
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(bmp, sx, sy, sw, sh, 0, 0, w, h);
}
