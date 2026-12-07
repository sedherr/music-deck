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

use crate::config::{self, CatalogMode};

pub const DEFAULT_INDEX_ROOT: &str = r"D:\Music_Index";
pub const DEFAULT_RAW_ROOT: &str = r"D:\Music";
pub const DEFAULT_CANONICAL_ROOT: &str = r"D:\Music_Canonical";
pub const DEFAULT_PACKS_ROOT: &str = r"D:\Ableton_Roulette_Packs";
pub const DEFAULT_STEMS_ROOT: &str = r"D:\Music_Stems";

fn env_override(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().trim_end_matches(['\\', '/']).to_string())
        .filter(|s| !s.is_empty())
}

fn join_sub(base: &str, child: &str) -> String {
    let sep = if cfg!(windows) && !base.starts_with('/') { '\\' } else { '/' };
    let trimmed = base.trim_end_matches(['\\', '/']);
    format!("{trimmed}{sep}{child}")
}

pub fn index_root() -> String {
    if let Some(v) = env_override("MUSIC_CORE_INDEX_ROOT") {
        return v;
    }
    let cfg = config::get();
    if cfg.mode == CatalogMode::ExternalCore {
        if let Some(ext) = cfg.external_index_root.filter(|s| !s.trim().is_empty()) {
            return ext.trim_end_matches(['\\', '/']).to_string();
        }
    }
    config::local_data_dir()
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_string()
}

pub fn catalog_db() -> String {
    join_sub(&index_root(), "catalog.sqlite")
}

pub fn telemetry_db() -> String {
    join_sub(&index_root(), "telemetry.sqlite")
}

pub fn covers_dir() -> String {
    join_sub(&index_root(), "covers")
}

pub fn packs_root() -> String {
    if let Some(v) = env_override("ABLETON_ROULETTE_PACKS") {
        return v;
    }
    let cfg = config::get();
    if let Some(p) = cfg.packs_root.filter(|s| !s.trim().is_empty()) {
        return p.trim_end_matches(['\\', '/']).to_string();
    }
    if cfg!(windows) && cfg.mode == CatalogMode::ExternalCore {
        DEFAULT_PACKS_ROOT.to_string()
    } else {
        join_sub(&index_root(), "packs")
    }
}

pub fn stems_root() -> String {
    if let Some(v) = env_override("MUSIC_STEMS_ROOT") {
        return v;
    }
    let cfg = config::get();
    if let Some(s) = cfg.stems_root.filter(|s| !s.trim().is_empty()) {
        return s.trim_end_matches(['\\', '/']).to_string();
    }
    if cfg!(windows) && cfg.mode == CatalogMode::ExternalCore {
        DEFAULT_STEMS_ROOT.to_string()
    } else {
        join_sub(&index_root(), "stems")
    }
}

pub fn is_inside_root(path: &str, root: &str) -> bool {
    let p = to_unc_path(path);
    let s = p.to_string_lossy();
    is_inside(&s, root)
}

/// Roots that must never be opened for writing:
/// all configured user music library folders plus legacy/env raw & canonical archive roots.
pub fn read_only_roots() -> Vec<String> {
    let mut roots = Vec::new();
    let cfg = config::get();
    for f in cfg.library_folders {
        let t = f.trim().trim_end_matches(['\\', '/']).to_string();
        if !t.is_empty() {
            roots.push(t);
        }
    }
    if let Some(raw) = env_override("MUSIC_CORE_RAW_ROOT") {
        roots.push(raw);
    } else if cfg!(windows) {
        roots.push(DEFAULT_RAW_ROOT.to_string());
    }
    if let Some(canon) = env_override("MUSIC_CORE_CANONICAL_ROOT") {
        roots.push(canon);
    } else if cfg!(windows) {
        roots.push(DEFAULT_CANONICAL_ROOT.to_string());
    }
    roots
}

/// Normalizes paths: on Windows converts `D:\...` (or `file:///D:/...`) into `\\?\D:\...`
/// extended-length namespace so MAX_PATH truncation never occurs. On macOS/Linux normalizes
/// `file://` URLs and `.`/`..` segments cleanly.
pub fn to_unc_path(input: &str) -> PathBuf {
    let mut s = input.trim().to_string();
    if let Some(rest) = s.strip_prefix("file:///") {
        let dec = percent_decode(rest);
        if cfg!(windows) || (dec.len() >= 2 && dec.as_bytes()[1] == b':') {
            s = dec;
        } else {
            s = format!("/{dec}");
        }
    } else if let Some(rest) = s.strip_prefix("file://") {
        s = percent_decode(rest);
    }

    #[cfg(not(windows))]
    {
        if !(s.len() >= 2 && s.as_bytes()[1] == b':' && s.as_bytes()[0].is_ascii_alphabetic())
            && !s.starts_with(r"\\?\")
            && !s.starts_with(r"\\.\")
        {
            let norm = normalize_posix(&s);
            return PathBuf::from(norm);
        }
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

#[cfg(not(windows))]
fn normalize_posix(p: &str) -> String {
    let leading = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    if leading {
        format!("/{}", out.join("/"))
    } else {
        out.join("/")
    }
}

/// Strips the `\\?\` prefix for display / comparison purposes.
pub fn display_path(p: &str) -> String {
    let stripped = p.strip_prefix(r"\\?\").unwrap_or(p);
    if cfg!(windows) {
        stripped.replace('/', "\\")
    } else {
        stripped.to_string()
    }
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
    let p = display_path(path).replace('\\', "/").to_ascii_lowercase();
    let r = display_path(root)
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if r.is_empty() {
        return false;
    }
    p == r || p.starts_with(&format!("{r}/"))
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
