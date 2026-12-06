// Cover art from music-core atlases: `atlas_<id>.webp` + per-track `[u0, v0, u1, v1]`.
// Each atlas is fetched once over IPC, decoded once into an ImageBitmap and cached.

import { api, type Track } from "./api";

const bitmaps = new Map<string, Promise<ImageBitmap | null>>();
const resolvedBitmaps = new Map<string, ImageBitmap>();

export function atlasBitmapMip(atlasId: number, mip: 0 | 1 | 2 = 0): Promise<ImageBitmap | null> {
  const key = `${atlasId}:${mip}`;
  let p = bitmaps.get(key);
  if (!p) {
    p = api
      .loadCoverAtlas(atlasId, mip)
      .then((buf) => createImageBitmap(new Blob([buf], { type: "image/webp" })))
      .then((bmp) => {
        resolvedBitmaps.set(key, bmp);
        return bmp;
      })
      .catch(() => null);
    bitmaps.set(key, p);
  }
  return p;
}

export function atlasBitmap(atlasId: number): Promise<ImageBitmap | null> {
  return atlasBitmapMip(atlasId, 0);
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

function blitCover(ctx: CanvasRenderingContext2D, bmp: ImageBitmap, uv: [number, number, number, number], w: number, h: number) {
  let [u0, v0, u1, v1] = uv;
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

/**
 * Draws `track`'s cover into `canvas` (DPR-aware). `hidden` renders a blind placeholder
 * for unrevealed Omakase picks. Cached atlases draw synchronously with zero placeholder
 * flash, and identical redraws short-circuit via `drawnToken`.
 */
export async function drawCover(
  canvas: HTMLCanvasElement,
  track: Track | null,
  hidden = false,
  mip: 0 | 1 | 2 = 0,
): Promise<void> {
  const dpr = window.devicePixelRatio || 1;
  const cssW = canvas.clientWidth || canvas.width;
  const cssH = canvas.clientHeight || canvas.height;
  const w = Math.max(1, Math.round(cssW * dpr));
  const h = Math.max(1, Math.round(cssH * dpr));
  const token = `${track?.id ?? "none"}:${hidden ? 1 : 0}:${mip}:${w}x${h}`;
  if (canvas.dataset.drawnToken === token && canvas.width === w && canvas.height === h) {
    return;
  }
  if (canvas.width !== w || canvas.height !== h) {
    canvas.width = w;
    canvas.height = h;
  }
  canvas.dataset.token = token;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;

  if (!hidden && track && track.atlas_id != null && track.atlas_uv) {
    const cached = resolvedBitmaps.get(`${track.atlas_id}:${mip}`);
    if (cached) {
      blitCover(ctx, cached, track.atlas_uv, w, h);
      canvas.dataset.drawnToken = token;
      return;
    }
  }

  placeholder(ctx, w, h, track, hidden);
  if (hidden || !track || track.atlas_id == null || !track.atlas_uv) {
    canvas.dataset.drawnToken = token;
    return;
  }
  canvas.dataset.drawnToken = "";

  const bmp = await atlasBitmapMip(track.atlas_id, mip);
  if (!bmp || canvas.dataset.token !== token) return;
  blitCover(ctx, bmp, track.atlas_uv, w, h);
  canvas.dataset.drawnToken = token;
}
