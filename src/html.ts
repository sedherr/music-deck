// Pure HTML string helpers (no DOM access), unit-tested via `loadPureModule`.

const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };

/** Escapes any value for interpolation into HTML text or a quoted attribute; null/undefined → "". */
export const esc = (s: unknown): string => String(s ?? "").replace(/[&<>"']/g, (c) => ESC[c]);
