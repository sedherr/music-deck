//! Path helpers.
//!
//! Invariants enforced here:
//! * Every file open on `D:\` goes through [`to_unc_path`] so it uses the `\\?\`
//!   extended-length namespace (no MAX_PATH truncation, no Win32 name munging).
//! * General writes refuse all media roots. Only Move-to-Library may publish new files
//!   into the explicitly selected default raw root; canonical media stays read-only.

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

pub fn move_journals_dir() -> PathBuf {
    to_unc_path(&join_sub(&index_root(), "move_journals"))
}

/// Undo journals for in-place tag edits (auto-tagger), mirroring `move_journals`.
pub fn tag_journals_dir() -> PathBuf {
    to_unc_path(&join_sub(&index_root(), "tag_journals"))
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

/// Resolves a path to a canonical comparison key by canonicalizing the deepest existing
/// ancestor (resolving symlinks, Windows junctions, 8.3 aliases, and extended-path namespaces)
/// and re-attaching any non-existing tail segments.
fn resolve_identity_key(path: &str) -> String {
    let unc = to_unc_path(path);
    let mut tail: Vec<String> = Vec::new();
    let mut cur = unc.as_path();
    let base = loop {
        if let Ok(canon) = std::fs::canonicalize(cur) {
            break canon;
        }
        match cur.parent() {
            Some(parent) if parent != cur => {
                if let Some(name) = cur.file_name().and_then(|n| n.to_str()) {
                    tail.push(name.to_string());
                }
                cur = parent;
            }
            _ => break unc.clone(),
        }
    };
    let mut resolved = base;
    for seg in tail.into_iter().rev() {
        resolved.push(seg);
    }
    normalize_compare_key(&resolved.to_string_lossy())
}

/// `/`-separated, no trailing separator; case-folded on Windows with full Unicode folding
/// (NTFS treats `É`/`é` as the same name, so ASCII-only folding let `D:\MÚSICA` miss `D:\Música`).
fn normalize_compare_key(p: &str) -> String {
    let disp = display_path(p).replace('\\', "/");
    let trimmed = disp.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

fn key_is_inside(path_key: &str, root_key: &str) -> bool {
    if root_key.is_empty() || path_key.is_empty() {
        return false;
    }
    path_key == root_key || path_key.starts_with(&format!("{root_key}/"))
}

/// True if `path` resolves inside `root` using canonical filesystem identity
/// (protects against junctions, symlinks, and namespace differences).
pub fn is_inside_root(path: &str, root: &str) -> bool {
    if is_device_namespace(path) || is_device_namespace(root) {
        return false;
    }
    let pk = resolve_identity_key(path);
    let rk = resolve_identity_key(root);
    key_is_inside(&pk, &rk)
}

/// Win32 device / NT object namespaces (`\\.\pipe`, `\\?\GLOBALROOT`, `\??\`), checked on the raw input
/// **and** after `file://` decoding (so `file:////./pipe/x` cannot slip past).
fn is_device_namespace(path: &str) -> bool {
    let looks_device = |t: &str| {
        let t = t.trim().replace('/', "\\");
        let lower = t.to_ascii_lowercase();
        t.starts_with(r"\\.\") || lower.starts_with(r"\\?\globalroot") || t.starts_with(r"\??\")
    };
    looks_device(path) || looks_device(&to_unc_path(path).to_string_lossy())
}

/// The canonical lexical path key (`d:/music/a.flac`; Unicode case-folded on Windows): use it for
/// every path Map/Set and equality check. No filesystem access. `src/pathKey.ts` mirrors it
/// exactly; both are checked against `src-tauri/fixtures/path-keys.json`.
pub fn compare_key(path: &str) -> String {
    normalize_compare_key(&to_unc_path(path).to_string_lossy())
}

/// Comparison key after resolving junctions, symlinks and 8.3 names of the deepest existing ancestor.
pub fn identity_key(path: &str) -> String {
    resolve_identity_key(path)
}

/// True when `path` names an NTFS alternate data stream (`a.flac:stream`): any `:` after the
/// drive prefix. Windows only (`:` is an ordinary filename character elsewhere).
fn names_alternate_stream(path: &str) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let disp = display_path(&to_unc_path(path).to_string_lossy());
    let b = disp.as_bytes();
    let rest = if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() { &disp[2..] } else { &disp[..] };
    rest.contains(':')
}

/// `\\localhost\…`, `\\127.x.x.x\…`, `\\[::1]\…`, this machine's own name, or an administrative `X$`
/// share: aliases that reach local drives without matching the configured `D:\…` roots lexically
/// (and `fs::canonicalize` does not resolve them back to the drive letter).
fn is_loopback_or_admin_share(path: &str) -> bool {
    let disp = display_path(&to_unc_path(path).to_string_lossy());
    let Some(rest) = disp.strip_prefix(r"\\") else { return false };
    let mut parts = rest.split('\\');
    let host = parts.next().unwrap_or("").to_ascii_lowercase();
    let share = parts.next().unwrap_or("");
    let own = std::env::var("COMPUTERNAME").unwrap_or_default().to_ascii_lowercase();
    host == "localhost"
        || host.starts_with("127.")
        || host == "::1"
        || host == "[::1]"
        || host.starts_with("0:0:0:0:0:0:0:1")
        || (!own.is_empty() && (host == own || host.starts_with(&format!("{own}."))))
        || share.ends_with('$')
}

/// Roots that must never be opened for writing:
/// all configured user music library folders plus BOTH default raw/canonical archive roots
/// AND any env overrides (defaults are always retained alongside overrides).
pub fn read_only_roots() -> Vec<String> {
    let mut roots = Vec::new();
    let cfg = config::get();
    for f in cfg.library_folders {
        let t = f.trim().trim_end_matches(['\\', '/']).to_string();
        if !t.is_empty() {
            roots.push(t);
        }
    }
    roots.push(DEFAULT_RAW_ROOT.to_string());
    roots.push(DEFAULT_CANONICAL_ROOT.to_string());
    if let Some(raw) = env_override("MUSIC_CORE_RAW_ROOT") {
        if !roots.iter().any(|r| r.eq_ignore_ascii_case(&raw)) {
            roots.push(raw);
        }
    }
    if let Some(canon) = env_override("MUSIC_CORE_CANONICAL_ROOT") {
        if !roots.iter().any(|r| r.eq_ignore_ascii_case(&canon)) {
            roots.push(canon);
        }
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
        // `file://localhost/x` is local; `file://server/share/x` (RFC 8089) is a UNC path.
        let dec = percent_decode(rest);
        let is_drive = |d: &str| d.len() >= 2 && d.as_bytes()[1] == b':' && d.as_bytes()[0].is_ascii_alphabetic();
        s = if let Some(local) = dec.strip_prefix("localhost/") {
            if is_drive(local) { local.to_string() } else { format!("/{local}") }
        } else if is_drive(&dec) {
            dec
        } else {
            format!("//{dec}")
        };
    }

    #[cfg(not(windows))]
    {
        if !(s.len() >= 2 && s.as_bytes()[1] == b':' && s.as_bytes()[0].is_ascii_alphabetic())
            && !s.starts_with(r"\\")
        {
            let norm = normalize_posix(&s);
            return PathBuf::from(norm);
        }
    }

    let s = s.replace('/', "\\");

    // Already extended-length: still drop `.`/`..` and doubled separators, so the long and
    // short spellings of one path normalize alike. Other `\\?\` forms (volume GUIDs,
    // GLOBALROOT) and `\\.\` device paths are kept as given.
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\").or_else(|| s.strip_prefix(r"\\?\unc\")) {
        return PathBuf::from(format!(r"\\?\UNC\{}", normalize_segments(rest)));
    }
    let s = match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.len() >= 2 && rest.as_bytes()[1] == b':' && rest.as_bytes()[0].is_ascii_alphabetic() => {
            rest.to_string()
        }
        _ => s,
    };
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

/// Strips the `\\?\` prefix for display / comparison purposes, reconstructing
/// standard `\\server\share\...` UNC paths from `\\?\UNC\server\share\...`.
pub fn display_path(p: &str) -> String {
    if let Some(unc_rest) = p.strip_prefix(r"\\?\UNC\").or_else(|| p.strip_prefix(r"\\?\unc\")) {
        let norm = if cfg!(windows) {
            unc_rest.replace('/', "\\")
        } else {
            unc_rest.to_string()
        };
        return format!(r"\\{norm}");
    }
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
    let p = display_path(path).replace('\\', "/").to_lowercase();
    let r = display_path(root)
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase();
    if r.is_empty() {
        return false;
    }
    p == r || p.starts_with(&format!("{r}/"))
}

/// True if `path` lives under any configured library folder or raw/canonical archive root,
/// checked by both lexical normalization and resolved filesystem identity (catching junctions/symlinks).
pub fn is_read_only_root(path: &str) -> bool {
    if is_device_namespace(path) {
        return true;
    }
    let p = to_unc_path(path);
    let s = p.to_string_lossy();
    let resolved_p = resolve_identity_key(path);
    read_only_roots().iter().any(|r| {
        is_inside(&s, r) || key_is_inside(&resolved_p, &resolve_identity_key(r))
    })
}

/// Refuses write targets inside the read-only media roots or device namespaces.
pub fn assert_writable(path: &str) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err("refusing to write to empty path".into());
    }
    if is_device_namespace(path) {
        return Err(format!("refusing to write to Win32 device namespace: {path}"));
    }
    if names_alternate_stream(path) {
        return Err(format!("refusing to write to an alternate data stream: {path}"));
    }
    if is_read_only_root(path) {
        return Err(format!("refusing to write inside read-only media root: {path}"));
    }
    Ok(to_unc_path(path))
}

/// Canonical projection roots (NTFS hardlink farms owned by music-core). Tag writes must go
/// through the `D:\Music` original instead, so these are refused even for tagging.
pub fn canonical_roots() -> Vec<String> {
    let mut roots = vec![DEFAULT_CANONICAL_ROOT.to_string()];
    if let Some(canon) = env_override("MUSIC_CORE_CANONICAL_ROOT") {
        if !roots.iter().any(|r| r.eq_ignore_ascii_case(&canon)) {
            roots.push(canon);
        }
    }
    roots
}

/// Library originals: the read-only roots minus the canonical projection (configured library
/// folders, `D:\Music`, `MUSIC_CORE_RAW_ROOT`). The auto-tagger writes only inside these, or
/// in Incoming folders.
pub fn library_roots() -> Vec<String> {
    let canon: Vec<String> = canonical_roots().iter().map(|c| compare_key(c)).collect();
    read_only_roots().into_iter().filter(|r| !canon.contains(&compare_key(r))).collect()
}

/// Validates an Incoming folder: not a device path, and neither inside nor an ancestor of any
/// read-only archive root, library folder or the index root. (An Incoming root that encloses
/// the library would let the tagger treat library files as "incoming".)
pub fn validate_incoming_folder(folder: &str, library_folders: &[String]) -> Result<(), String> {
    let t = folder.trim();
    if t.is_empty() || is_device_namespace(t) || names_alternate_stream(t) {
        return Err(format!("Invalid Incoming folder: {t}"));
    }
    let mut guarded = read_only_roots();
    guarded.extend(library_folders.iter().cloned());
    guarded.push(index_root());
    for g in guarded.iter().filter(|g| !g.trim().is_empty()) {
        if is_inside_root(t, g) || is_inside(&to_unc_path(t).to_string_lossy(), g) {
            return Err(format!("Incoming folder cannot be inside {g}: {t}"));
        }
        if is_inside_root(g, t) || is_inside(&to_unc_path(g).to_string_lossy(), &to_unc_path(t).to_string_lossy()) {
            return Err(format!("Incoming folder ({t}) cannot contain {g}"));
        }
    }
    Ok(())
}

/// Narrow guard for **in-place tag edits** (auto-tagger, user decision 2026-12-11).
///
/// Unlike [`assert_writable`] (file operations: create/rename/move/delete), this allows editing
/// tags of existing files inside the library roots. It still refuses empty paths, Win32 device
/// namespaces, the canonical hardlink projection (writing through it is fine for the bytes but
/// hides which original changed and confuses Core's projector), the index root, and anything
/// that is not an existing regular file. The caller applies the stable-`track_id` gate.
pub fn assert_tag_writable(path: &str) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err("refusing to tag an empty path".into());
    }
    if is_device_namespace(path) {
        return Err(format!("refusing to tag a Win32 device namespace path: {path}"));
    }
    if names_alternate_stream(path) {
        return Err(format!("refusing to tag an alternate data stream: {path}"));
    }
    if is_loopback_or_admin_share(path) {
        return Err(format!("refusing to tag through a loopback or administrative share: {path}"));
    }
    let unc = to_unc_path(path);
    let lexical = unc.to_string_lossy().to_string();
    let mut forbidden = canonical_roots();
    forbidden.push(index_root());
    let refuse = |root: &str| {
        Err(format!("refusing to tag inside {root}: edit the original library file instead"))
    };
    // Lexical first (no filesystem access), then resolved identity (junctions, symlinks, 8.3).
    if let Some(root) = forbidden.iter().find(|r| is_inside(&lexical, r)) {
        return refuse(root);
    }
    let resolved = resolve_identity_key(path);
    if let Some(root) = forbidden
        .iter()
        .find(|r| key_is_inside(&resolved, &resolve_identity_key(r)))
    {
        return refuse(root);
    }
    match std::fs::symlink_metadata(&unc) {
        Ok(m) if m.file_type().is_file() => Ok(unc),
        Ok(_) => Err(format!("refusing to tag a non-regular file (link or folder): {path}")),
        Err(e) => Err(format!("cannot tag {path}: {e}")),
    }
}

fn explicit_raw_output(root: &str) -> bool {
    let raw = normalize_compare_key(DEFAULT_RAW_ROOT);
    cfg!(windows) && normalize_compare_key(&to_unc_path(root).to_string_lossy()) == raw
        && resolve_identity_key(root) == raw
}

/// Only for exclusive staging / no-replace publication and destination directories.
/// Never use for source removal, general writes, journals, or undo.
pub fn assert_move_destination(path: &str, root: &str) -> Result<PathBuf, String> {
    validate_ingest_root(root)?;
    if !is_inside_root(path, root) || !is_inside(&to_unc_path(path).to_string_lossy(), root) {
        return Err(format!("Destination escapes output folder: {path}"));
    }
    if explicit_raw_output(root) { Ok(to_unc_path(path)) } else { assert_writable(path) }
}

/// Validates a dedicated writable ingestion root:
/// - must be an absolute, non-device path
/// - must not be inside or equal to any read-only archive root (lexical or resolved identity)
/// - must not be an ancestor of any read-only archive root (e.g. `D:\` containing `D:\Music`)
pub fn validate_ingest_root(root: &str) -> Result<PathBuf, String> {
    let trimmed = root.trim();
    if trimmed.is_empty() {
        return Err("Ingestion folder is not configured".into());
    }
    if is_device_namespace(trimmed) {
        return Err(format!("Ingestion folder cannot use device namespace: {trimmed}"));
    }
    let unc = to_unc_path(trimmed);
    if !unc.is_absolute() {
        return Err(format!("Ingestion folder must be an absolute path: {trimmed}"));
    }
    let raw_output = explicit_raw_output(trimmed);
    if !raw_output && is_read_only_root(trimmed) {
        return Err(format!(
            "Ingestion folder cannot be inside a read-only archive root: {trimmed}"
        ));
    }
    let root_lex = normalize_compare_key(&unc.to_string_lossy());
    let root_res = resolve_identity_key(trimmed);
    for ro in read_only_roots() {
        let ro_lex = normalize_compare_key(&to_unc_path(&ro).to_string_lossy());
        let ro_res = resolve_identity_key(&ro);
        if raw_output && ro_lex == root_lex && ro_res == root_res
            && !env_override("MUSIC_CORE_CANONICAL_ROOT").is_some_and(|r| resolve_identity_key(&r) == root_res)
        { continue; }
        if key_is_inside(&ro_lex, &root_lex) || key_is_inside(&ro_res, &root_res)
            || key_is_inside(&root_res, &ro_res) || key_is_inside(&root_lex, &ro_lex) {
            return Err(format!(
                "Ingestion folder ({trimmed}) cannot contain read-only archive root ({ro})"
            ));
        }
    }
    Ok(unc)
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

    /// Shared with `node --test` (src/pathKey.ts), so the TS and Rust keys can never drift.
    #[test]
    fn compare_key_matches_shared_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/path-keys.json")).expect("path-keys.json parses");
        let os = if cfg!(windows) { "windows" } else { "posix" };
        let rows: Vec<&serde_json::Value> =
            fixture["rows"].as_array().unwrap().iter().filter(|r| r["os"] == os).collect();
        assert!(rows.len() >= 5, "fixture has rows for {os}");
        for r in rows {
            let input = r["input"].as_str().unwrap();
            assert_eq!(compare_key(input), r["key"].as_str().unwrap(), "compare_key({input:?})");
        }
    }

    #[test]
    fn lexical_inside_folds_non_ascii_case() {
        // A protected root with a non-ASCII name must still contain its case variants.
        assert!(is_inside(r"D:\MÚSICA\x.flac", r"D:\Música"));
        assert!(is_inside(r"\\?\D:\ÉTOILE\a\b.flac", r"d:\étoile\"));
        assert!(!is_inside(r"D:\Músicas\x.flac", r"D:\Música"));
    }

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
        assert!(assert_writable(r"\\.\PhysicalDrive0").is_err());
    }

    #[test]
    fn tag_writable_allows_plain_files_but_refuses_canonical_index_and_devices() {
        assert!(assert_tag_writable("").is_err());
        assert!(assert_tag_writable(r"\\.\PhysicalDrive0").is_err());
        let canon = assert_tag_writable(r"D:\Music_Canonical\A\B\01.flac").unwrap_err();
        assert!(canon.contains("Music_Canonical"), "{canon}");
        assert!(assert_tag_writable(r"d:/music_canonical/x.flac").is_err());

        let dir = std::env::temp_dir().join(format!("music_deck_tagw_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("song.flac");
        std::fs::write(&f, b"x").unwrap();
        let fs_path = f.to_string_lossy().to_string();
        assert!(assert_tag_writable(&fs_path).is_ok(), "regular file outside protected roots");
        assert!(assert_tag_writable(&dir.to_string_lossy()).is_err(), "folders are not taggable");
        assert!(assert_tag_writable(&dir.join("missing.flac").to_string_lossy()).is_err());

        // Aliases that dodge lexical root checks (verified: canonicalize keeps \\?\UNC\localhost\C$\…).
        assert!(assert_tag_writable("file:////./pipe/foo").is_err());
        assert!(assert_tag_writable(r"\\?\GLOBALROOT\Device\HarddiskVolume1\x.flac").is_err());
        #[cfg(windows)]
        {
            assert!(assert_tag_writable(&format!("{fs_path}:evil")).is_err(), "alternate data stream");
            assert!(assert_writable(r"C:\Temp\x.txt:stream").is_err());
            let drive = &fs_path[..1];
            let rest = &fs_path[2..];
            for host in ["localhost", "127.0.0.1", "[::1]"] {
                let alias = format!(r"\\{host}\{drive}${rest}");
                assert!(assert_tag_writable(&alias).is_err(), "{alias}");
            }
            assert!(assert_tag_writable(r"\\127.0.0.1\D$\Music_Canonical\x.flac").is_err());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incoming_folders_must_not_overlap_library_roots() {
        let lib = vec![r"D:\Music".to_string(), r"E:\Lib".to_string()];
        assert!(validate_incoming_folder(r"D:\", &lib).is_err(), "ancestor of the library");
        assert!(validate_incoming_folder(r"D:\Music\Incoming", &lib).is_err(), "inside the library");
        assert!(validate_incoming_folder(r"E:\", &lib).is_err(), "ancestor of a library folder");
        assert!(validate_incoming_folder(r"D:\Music_Canonical\x", &lib).is_err());
        assert!(validate_incoming_folder(r"\\.\pipe\x", &lib).is_err());
        let tmp = std::env::temp_dir().join("music_deck_incoming_ok");
        assert!(validate_incoming_folder(&tmp.to_string_lossy(), &lib).is_ok());
        assert!(library_roots().iter().all(|r| !compare_key(r).contains("music_canonical")));
    }

    #[test]
    fn unc_display_and_ingest_root_validation() {
        assert_eq!(display_path(r"\\?\UNC\nas\share\a.flac"), r"\\nas\share\a.flac");
        #[cfg(windows)]
        assert!(validate_ingest_root(r"D:\Music").is_ok());
        #[cfg(not(windows))]
        assert!(validate_ingest_root(r"D:\Music").is_err());
        assert!(validate_ingest_root(r"D:\Music\Sub").is_err());
        assert!(validate_ingest_root(r"D:\Music_Canonical").is_err());
        assert!(validate_ingest_root(r"D:\").is_err());
        assert!(validate_ingest_root(r"\\.\pipe\foo").is_err());
        #[cfg(windows)]
        assert!(validate_ingest_root(r"D:\Music_Ingest").is_ok());
        #[cfg(not(windows))]
        assert!(validate_ingest_root("/tmp/music_deck_ingest").is_ok());
    }
}
