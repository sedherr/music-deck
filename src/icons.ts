// Monochrome 24x24 SVG icons (fill: currentColor).

const svg = (body: string, cls = "") =>
  `<svg class="icon ${cls}" viewBox="0 0 24 24" width="24" height="24" aria-hidden="true" focusable="false">${body}</svg>`;

const THUMB =
  "M1 21h4V9H1v12zm22-11c0-1.1-.9-2-2-2h-6.31l.95-4.57.03-.32c0-.41-.17-.79-.44-1.06L14.17 1 7.59 7.59C7.22 7.95 7 8.45 7 9v10c0 1.1.9 2 2 2h9c.83 0 1.54-.5 1.84-1.22l3.02-7.05c.09-.23.14-.47.14-.73v-2z";

export const icons = {
  prev: svg('<path d="M6 6h2v12H6zm3.5 6 8.5 6V6z"/>'),
  next: svg('<path d="M6 18l8.5-6L6 6v12zM16 6v12h2V6h-2z"/>'),
  play: svg('<path d="M8 5v14l11-7z"/>', "icon-play-optical"),
  pause: svg('<path d="M6 19h4V5H6v14zm8-14v14h4V5h-4z"/>'),
  sparkle: svg(
    '<path d="M11 3l1.75 5.25L18 10l-5.25 1.75L11 17l-1.75-5.25L4 10l5.25-1.75z"/><path d="M18.5 14.5l.8 1.9 1.9.8-1.9.8-.8 1.9-.8-1.9-1.9-.8 1.9-.8z"/>',
  ),
  thumbUp: svg(`<path d="${THUMB}"/>`),
  // Same glyph, inner <path> rotated so both thumbs share one optical centre.
  thumbDown: svg(`<path d="${THUMB}" transform="rotate(180 12 12)"/>`),
  thumbUpOutline: svg(`<path d="${THUMB}" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"/>`),
  thumbDownOutline: svg(`<path d="${THUMB}" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round" transform="rotate(180 12 12)"/>`),
  more: svg(
    '<path d="M12 8c1.1 0 2-.9 2-2s-.9-2-2-2-2 .9-2 2 .9 2 2 2zm0 2c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2zm0 6c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2z"/>',
  ),
  lock: svg(
    '<path d="M18 8h-1V6c0-2.76-2.24-5-5-5S7 3.24 7 6v2H6c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V10c0-1.1-.9-2-2-2zm-6 9c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2zm3.1-9H8.9V6c0-1.71 1.39-3.1 3.1-3.1 1.71 0 3.1 1.39 3.1 3.1v2z"/>',
    "lock-closed",
  ),
  unlock: svg(
    '<path d="M12 17c1.1 0 2-.9 2-2s-.9-2-2-2-2 .9-2 2 .9 2 2 2zm6-9h-1V6c0-2.76-2.24-5-5-5S7 3.24 7 6h1.9c0-1.71 1.39-3.1 3.1-3.1 1.71 0 3.1 1.39 3.1 3.1v2H6c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V10c0-1.1-.9-2-2-2z"/>',
    "lock-open",
  ),
  search: svg(
    '<path d="M15.5 14h-.79l-.28-.27A6.47 6.47 0 0 0 16 9.5 6.5 6.5 0 1 0 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14z"/>',
  ),
  playing: svg('<path d="M3 9v6h4l5 5V4L7 9H3zm13.5 3A4.5 4.5 0 0 0 14 7.97v8.05c1.48-.73 2.5-2.25 2.5-4.02z"/>'),
};
