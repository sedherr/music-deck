// The canonical lexical path key, an exact mirror of Rust `paths::compare_key`
// (src-tauri/src/paths.rs: `to_unc_path` + `normalize_compare_key`). Pure: no DOM, no filesystem.
//
// Use it for every path Map/Set key and equality check in the UI. Never send a key back to Rust
// as a file locator: keys are lower-cased and lose the `\\?\` prefix. Both sides are checked
// against src-tauri/fixtures/path-keys.json, so add a row there whenever this changes.
//
// Windows-shaped paths (drive letter, `\\server`, `//server`, `\\?\`) fold case with full Unicode
// folding like NTFS; POSIX paths stay case-sensitive. The shape decides here, while Rust decides by
// the OS it was built for, so a path of the other OS's shape (a `/mnt/…` locator on Windows) keys
// differently on the two sides. That is harmless because keys never cross IPC; compare TS keys
// with TS keys only.

/** `%XX` decoding over UTF-8 bytes, lossy like Rust `String::from_utf8_lossy`. */
function percentDecode(s: string): string {
  const bytes = new TextEncoder().encode(s);
  const out: number[] = [];
  for (let i = 0; i < bytes.length; i++) {
    if (bytes[i] === 0x25 /* % */ && i + 2 < bytes.length) {
      const hex = String.fromCharCode(bytes[i + 1], bytes[i + 2]);
      if (/^[0-9a-fA-F]{2}$/.test(hex)) {
        out.push(parseInt(hex, 16));
        i += 2;
        continue;
      }
    }
    out.push(bytes[i]);
  }
  return new TextDecoder().decode(new Uint8Array(out));
}

const isDrive = (s: string) => /^[A-Za-z]:/.test(s);

/** Drops empty and `.` segments and resolves `..` (Rust `normalize_segments` / `normalize_posix`). */
function normalizeSegments(rest: string, sep: "\\" | "/"): string {
  const out: string[] = [];
  for (const seg of rest.split(sep)) {
    if (seg === "" || seg === ".") continue;
    if (seg === "..") out.pop();
    else out.push(seg);
  }
  return out.join(sep);
}

/** `to_unc_path` + `display_path` for a Windows-shaped path: `D:\x`, `\\server\share\x`. */
function windowsDisplay(raw: string): string {
  let s = raw.replace(/\//g, "\\");
  // Already extended-length: `\\?\UNC\…` and `\\?\D:\…` are re-normalized like their short forms.
  if (s.startsWith("\\\\?\\UNC\\") || s.startsWith("\\\\?\\unc\\")) s = `\\\\${s.slice(8)}`;
  else if (s.startsWith("\\\\?\\") && isDrive(s.slice(4))) s = s.slice(4);
  let unc: string;
  if (s.startsWith("\\\\?\\") || s.startsWith("\\\\.\\")) unc = s;
  else if (s.startsWith("\\\\")) unc = `\\\\?\\UNC\\${normalizeSegments(s.slice(2), "\\")}`;
  else if (isDrive(s)) {
    const norm = normalizeSegments(s.slice(2).replace(/^\\+/, ""), "\\");
    unc = `\\\\?\\${s[0].toUpperCase()}:\\${norm}`;
  } else unc = s;
  const uncRest = unc.startsWith("\\\\?\\UNC\\") || unc.startsWith("\\\\?\\unc\\") ? unc.slice(8) : null;
  if (uncRest != null) return `\\\\${uncRest}`;
  return unc.startsWith("\\\\?\\") ? unc.slice(4) : unc;
}

/** The canonical comparison key for `path` (`d:/music/a.flac`, `//nas/share/a.flac`, `/home/u/A.flac`). */
export function pathKey(path: string): string {
  let s = path.trim();
  if (s.startsWith("file:///")) {
    const dec = percentDecode(s.slice(8));
    s = isDrive(dec) ? dec : `/${dec}`;
  } else if (s.startsWith("file://")) {
    // `file://localhost/x` is local; `file://server/share/x` (RFC 8089) is a UNC path.
    const dec = percentDecode(s.slice(7));
    if (dec.startsWith("localhost/")) {
      const local = dec.slice(10);
      s = isDrive(local) ? local : `/${local}`;
    } else s = isDrive(dec) ? dec : `//${dec}`;
  }
  const windows = isDrive(s) || s.startsWith("\\\\") || s.startsWith("//");
  if (windows) {
    return windowsDisplay(s).replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
  }
  const posix = (s.startsWith("/") ? "/" : "") + normalizeSegments(s, "/");
  return posix.replace(/\\/g, "/").replace(/\/+$/, "");
}

/** Key of the folder containing `path` (`pathKey` up to the last separator). */
export function parentKey(path: string): string {
  const k = pathKey(path);
  const i = k.lastIndexOf("/");
  return i > 0 ? k.slice(0, i) : k;
}

/** True when both strings name the same path (lexically; no symlink/junction resolution). */
export const samePath = (a: string, b: string): boolean => pathKey(a) === pathKey(b);
