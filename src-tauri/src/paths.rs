//! Path helpers.
//!
//! Invariants enforced here:
//! * Every file open on `D:\` goes through [`to_unc_path`] so it uses the `\\?\`
//!   extended-length namespace (no MAX_PATH truncation, no Win32 name munging).
//! * `D:\Music` and `D:\Music_Canonical` are read-only forever: [`open_read`] is the
//!   only file-open helper used for media, and [`assert_writable`] refuses any write
//!   target inside those roots.

use std::fs::File;
use std::path::PathBuf;

pub const DEFAULT_INDEX_ROOT: &str = r"D:\Music_Index";
pub const DEFAULT_RAW_ROOT: &str = r"D:\Music";
pub const DEFAULT_CANONICAL_ROOT: &str = r"D:\Music_Canonical";
pub const DEFAULT_PACKS_ROOT: &str = r"D:\Ableton_Roulette_Packs";
pub const DEFAULT_STEMS_ROOT: &str = r"D:\Music_Stems";

fn env_path(var: &str, default: &str) -> String {
    let raw = std::env::var(var)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default.to_string());
    raw.trim().trim_end_matches(['\\', '/']).to_string()
}

pub fn index_root() -> String {
    env_path("MUSIC_CORE_INDEX_ROOT", DEFAULT_INDEX_ROOT)
}

pub fn catalog_db() -> String {
    format!(r"{}\catalog.sqlite", index_root())
}

pub fn telemetry_db() -> String {
    format!(r"{}\telemetry.sqlite", index_root())
}

pub fn packs_root() -> String {
    env_path("ABLETON_ROULETTE_PACKS", DEFAULT_PACKS_ROOT)
}

pub fn stems_root() -> String {
    env_path("MUSIC_STEMS_ROOT", DEFAULT_STEMS_ROOT)
}

pub fn is_inside_root(path: &str, root: &str) -> bool {
    let p = to_unc_path(path);
    let s = p.to_string_lossy();
    is_inside(&s, root)
}

/// Roots that must never be opened for writing.
pub fn read_only_roots() -> Vec<String> {
    vec![
        env_path("MUSIC_CORE_RAW_ROOT", DEFAULT_RAW_ROOT),
        env_path("MUSIC_CORE_CANONICAL_ROOT", DEFAULT_CANONICAL_ROOT),
    ]
}

/// Normalizes `D:\...` (or `D:/...`, `file:///D:/...`) into `\\?\D:\...`.
///
/// `\\?\` disables Win32 path normalization, so `.`/`..` segments and forward
/// slashes are resolved here first. UNC shares become `\\?\UNC\server\share\...`.
pub fn to_unc_path(input: &str) -> PathBuf {
    let mut s = input.trim().to_string();
    if let Some(rest) = s.strip_prefix("file:///") {
        s = percent_decode(rest);
    } else if let Some(rest) = s.strip_prefix("file://") {
        s = percent_decode(rest);
    }
    let s = s.replace('/', "\\");

    if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        return PathBuf::from(s);
    }
    if let Some(rest) = s.strip_prefix(r"\\") {
        return PathBuf::from(format!(r"\\?\UNC\{}", normalize_segments(rest)));
    }
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let drive = (b[0] as char).to_ascii_uppercase();
        let rest = s[2..].trim_start_matches('\\');
        let norm = normalize_segments(rest);
        return if norm.is_empty() {
            PathBuf::from(format!(r"\\?\{drive}:\"))
        } else {
            PathBuf::from(format!(r"\\?\{drive}:\{norm}"))
        };
    }
    PathBuf::from(s)
}

/// Strips the `\\?\` prefix for display / comparison purposes.
pub fn display_path(p: &str) -> String {
    p.strip_prefix(r"\\?\").unwrap_or(p).replace('/', "\\")
}

fn normalize_segments(rest: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in rest.split('\\') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("\\")
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_inside(path: &str, root: &str) -> bool {
    let p = display_path(path).to_ascii_lowercase();
    let r = root.to_ascii_lowercase();
    p == r || p.starts_with(&format!("{r}\\"))
}

/// True if `path` lives under the configured raw or canonical music roots.
pub fn is_read_only_root(path: &str) -> bool {
    let p = to_unc_path(path);
    let s = p.to_string_lossy();
    read_only_roots().iter().any(|r| is_inside(&s, r))
}

/// Refuses write targets inside the read-only media roots.
pub fn assert_writable(path: &str) -> Result<PathBuf, String> {
    if is_read_only_root(path) {
        return Err(format!("refusing to write inside read-only media root: {path}"));
    }
    Ok(to_unc_path(path))
}

/// Opens a file strictly for reading via its `\\?\` path.
pub fn open_read(path: &str) -> Result<File, String> {
    let unc = to_unc_path(path);
    File::open(&unc).map_err(|e| format!("open {}: {e}", unc.display()))
}

/// SQLite URI/path string for an index database (always `\\?\`).
pub fn sqlite_path(path: &str) -> PathBuf {
    to_unc_path(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_paths_become_extended() {
        assert_eq!(to_unc_path(r"D:\Music\a.flac"), PathBuf::from(r"\\?\D:\Music\a.flac"));
        assert_eq!(to_unc_path("d:/Music/./x/../a.flac"), PathBuf::from(r"\\?\D:\Music\a.flac"));
        assert_eq!(to_unc_path(r"\\?\D:\x"), PathBuf::from(r"\\?\D:\x"));
        assert_eq!(to_unc_path("file:///D:/Music/A%20B.flac"), PathBuf::from(r"\\?\D:\Music\A B.flac"));
        assert_eq!(to_unc_path(r"\\nas\share\a"), PathBuf::from(r"\\?\UNC\nas\share\a"));
    }

    #[test]
    fn read_only_roots() {
        assert!(is_read_only_root(r"D:\Music\x.flac"));
        assert!(is_read_only_root(r"d:/music_canonical/y"));
        assert!(!is_read_only_root(r"D:\Music_Index\telemetry.sqlite"));
        assert!(assert_writable(r"D:\Music\x").is_err());
    }
}
