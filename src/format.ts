// Pure display formatters (no DOM or store access), unit-tested via `loadPureModule`.

export function fmtTime(ms: number | null | undefined): string {
  if (ms == null || !isFinite(ms)) return "–:––";
  const s = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = String(s % 60).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

export function fmtRate(hz: number | null | undefined): string {
  if (!hz) return "–";
  const k = hz / 1000;
  return `${Number.isInteger(k) ? k : k.toFixed(1)} kHz`;
}

export function codecLabel(codec: string | null | undefined, path?: string): string {
  const c = (codec ?? path?.split(".").pop() ?? "").toLowerCase();
  if (!c) return "—";
  if (c.startsWith("pcm") || c === "wav") return "WAV";
  return c.toUpperCase();
}
