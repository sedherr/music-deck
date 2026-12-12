//! Failsafe "Move Files to Ingestion Folder" engine (foobar2000 File Operations style).
//!
//! Safety invariants (P0-2 & P0-3):
//! 1. Sources and undo always require general write permission. Only exclusive staging
//!    and no-replace publication may add files under the explicitly selected raw root.
//! 3. Destinations are NEVER overwritten: files are staged exclusively (`create_new(true)`) in the
//!    destination directory, streamed from a single open source handle, verified by exact byte
//!    length + `blake3` digest, `sync_all`'d, and published atomically without replace
//!    (`MoveFileExW(..., 0)` on Windows / `hard_link + unlink` on Unix).
//! 4. Every operation writes a durable per-file journal (`<index_root>/move_journals/<op_id>.json`)
//!    before irreversible steps. Undo accepts ONLY a server-issued `operation_id`, verifies file
//!    identity (`blake3` + length) before moving/deleting, and prunes only operation-created dirs.
//! 5. If a published file's source is locked, the operation journals `SourceLocked` (explicit
//!    recoverable state) rather than deleting the published copy or claiming a completed move.

use std::collections::{BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::Accessor;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::paths;

pub const DEFAULT_MOVE_TEMPLATE: &str = "{artist}/{album}/{track_num} - {title}";

const AUDIO_EXTS: &[&str] = &[
    "flac", "fla", "mp3", "m4a", "aac", "ogg", "opus", "wav", "aiff", "aif", "wv", "ape", "alac",
];

const COMPANION_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "cue", "log", "lrc", "txt", "nfo"];

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct MovePreviewItem {
    pub source: String,
    pub destination: String,
    pub is_companion: bool,
    pub size_bytes: u64,
    /// `"ready"` | `"conflict"` | `"blocked"` | `"error"`
    #[ts(type = "\"ready\" | \"conflict\" | \"blocked\" | \"error\"")]
    pub status: String,
    pub reason: Option<String>,
    /// Advisory-only catalog match (`"duplicate"` | `"upgrade"`). Never auto-skips on metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_match: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_match_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_codec: Option<String>,
    /// Source and destination share a volume (moving it needs no extra space beyond staging).
    #[serde(default)]
    pub same_volume: bool,
}

/// Largest integer a JS `number` holds exactly (`Number.MAX_SAFE_INTEGER`).
pub const JS_MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// Some mounts (no quota) report `u64::MAX` free bytes, which JS rounds to a different number.
/// Clamp on the wire only; Rust keeps the real value for its own checks (ipc-types-plan W3).
fn js_safe_bytes<S: serde::Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
    serde::Serialize::serialize(&v.map(|b| b.min(JS_MAX_SAFE_INTEGER)), s)
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct MovePreviewResult {
    pub destination_root: String,
    pub template: String,
    pub items: Vec<MovePreviewItem>,
    pub ready_count: usize,
    pub conflict_count: usize,
    pub blocked_count: usize,
    #[serde(default)]
    pub duplicate_count: usize,
    #[serde(default)]
    pub upgrade_count: usize,
    pub total_bytes: u64,
    /// Free bytes available to this user on the destination volume (`None` if unknown).
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "js_safe_bytes")]
    pub free_bytes: Option<u64>,
    /// True when every ready source sits on the destination volume. Moves stage-copy one file
    /// at a time and delete the source after verifying, so only the largest file needs headroom.
    #[serde(default)]
    pub same_volume: bool,
    /// Bytes the destination must have free for the ready set (see `same_volume`).
    #[serde(default)]
    pub required_bytes: u64,
    /// Pre-flight warning when `required_bytes` (+ headroom) exceeds `free_bytes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_warning: Option<String>,
}

/// Safety headroom kept free on the destination beyond the bytes a move needs.
pub const FREE_SPACE_HEADROOM_BYTES: u64 = 256 * 1024 * 1024;

fn fmt_gib(bytes: u64) -> String {
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gib >= 10.0 {
        format!("{gib:.0} GB")
    } else if gib >= 0.1 {
        format!("{gib:.1} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Returns a warning when `required` bytes plus headroom do not fit into `free` bytes.
/// Space a move needs at the destination: every cross-volume file (all copied before their
/// sources go), plus the largest same-volume file (staged one at a time).
pub fn required_move_bytes(items: impl Iterator<Item = (u64, bool)>) -> u64 {
    let (cross, same_max) = items.fold((0u64, 0u64), |(c, m), (size, same)| {
        if same { (c, m.max(size)) } else { (c.saturating_add(size), m) }
    });
    cross.saturating_add(same_max)
}

pub fn free_space_warning(required: u64, free: Option<u64>) -> Option<String> {
    let free = free?;
    if required == 0 || required.saturating_add(FREE_SPACE_HEADROOM_BYTES) <= free {
        return None;
    }
    Some(format!(
        "Not enough free space on the destination drive: needs {} (plus {} headroom), {} free",
        fmt_gib(required),
        fmt_gib(FREE_SPACE_HEADROOM_BYTES),
        fmt_gib(free)
    ))
}

/// Nearest existing ancestor of `path` (the ingest root may not exist yet).
fn existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if p.exists() {
            return Some(p.to_path_buf());
        }
        cur = p.parent();
    }
    None
}

/// Free bytes available to the caller on the volume holding `path`.
#[cfg(windows)]
pub fn available_space(path: &Path) -> Option<u64> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let dir = existing_ancestor(path)?;
    let mut s = dir.to_string_lossy().to_string();
    if !s.ends_with('\\') {
        s.push('\\');
    }
    let mut free: u64 = 0;
    // SAFETY: valid NUL-terminated wide string; out-pointer lives for the call.
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(s), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

#[cfg(unix)]
pub fn available_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let dir = existing_ancestor(path)?;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` is a properly sized out-parameter.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

#[cfg(not(any(windows, unix)))]
pub fn available_space(_path: &Path) -> Option<u64> {
    None
}

/// Opaque volume identity for `path` (nearest existing ancestor), used to detect same-volume moves.
#[cfg(windows)]
fn volume_key(path: &Path) -> Option<String> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetVolumePathNameW;
    let dir = existing_ancestor(path)?;
    // Resolve directory junctions and SUBST drives to their backing volume, or a junctioned
    // library folder on another drive would look like a same-volume move.
    let dir = fs::canonicalize(&dir).unwrap_or(dir);
    let mut buf = [0u16; 1024];
    // SAFETY: buffer is writable and sized; input is a valid wide string.
    unsafe { GetVolumePathNameW(&HSTRING::from(dir.as_os_str()), &mut buf) }.ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(paths::display_path(&String::from_utf16_lossy(&buf[..len])).to_lowercase())
}

#[cfg(unix)]
fn volume_key(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let dir = existing_ancestor(path)?;
    fs::metadata(dir).ok().map(|m| m.dev().to_string())
}

#[cfg(not(any(windows, unix)))]
fn volume_key(_path: &Path) -> Option<String> {
    None
}

#[derive(Debug, Clone)]
pub struct CatalogTrackEntry {
    pub path: String,
    pub artist: String,
    pub album_artist: Option<String>,
    pub album: String,
    pub title: String,
    pub codec: Option<String>,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct CatalogDuplicateIndex {
    by_key: std::collections::HashMap<(String, String, String), Vec<CatalogTrackEntry>>,
}

fn norm_meta_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_lowercase();
        for c in lower {
            if c.is_alphanumeric() {
                out.push(c);
                prev_space = false;
            } else if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        }
    }
    out.trim().to_string()
}

fn is_clearly_lossy_codec(codec: &str) -> bool {
    let c = codec.trim().to_ascii_lowercase();
    matches!(c.as_str(), "mp3" | "mpeg" | "aac" | "ogg" | "vorbis" | "opus" | "wma")
}

fn is_clearly_lossless_codec_or_ext(codec_or_ext: &str) -> bool {
    let c = codec_or_ext.trim().to_ascii_lowercase();
    matches!(
        c.as_str(),
        "flac" | "fla" | "wav" | "aiff" | "aif" | "alac" | "wv" | "wavpack" | "ape"
    )
}

impl CatalogDuplicateIndex {
    pub fn from_entries(entries: Vec<CatalogTrackEntry>) -> Self {
        let mut by_key: std::collections::HashMap<(String, String, String), Vec<CatalogTrackEntry>> =
            std::collections::HashMap::new();
        for e in entries {
            let alb = norm_meta_key(&e.album);
            let tit = norm_meta_key(&e.title);
            if alb.is_empty() || tit.is_empty() {
                continue;
            }
            let art = norm_meta_key(&e.artist);
            if !art.is_empty() {
                by_key
                    .entry((art.clone(), alb.clone(), tit.clone()))
                    .or_default()
                    .push(e.clone());
            }
            if let Some(ref aa) = e.album_artist {
                let aa_n = norm_meta_key(aa);
                if !aa_n.is_empty() && aa_n != art {
                    by_key
                        .entry((aa_n, alb, tit))
                        .or_default()
                        .push(e);
                }
            }
        }
        Self { by_key }
    }

    /// Returns an advisory-only `(kind, detail, existing_path, existing_codec)` if and only if
    /// incoming metadata is non-placeholder and resolves to a unique, duration-compatible catalog entry.
    pub fn lookup_advisory(
        &self,
        artist: &str,
        album_artist: &str,
        album: &str,
        title: &str,
        duration_ms: Option<u64>,
        incoming_ext: &str,
    ) -> Option<(String, String, String, Option<String>)> {
        let alb = norm_meta_key(album);
        let tit = norm_meta_key(title);
        if alb.is_empty() || tit.is_empty() {
            return None;
        }
        let mut keys = Vec::new();
        let a1 = norm_meta_key(artist);
        if !a1.is_empty() {
            keys.push((a1.clone(), alb.clone(), tit.clone()));
        }
        let a2 = norm_meta_key(album_artist);
        if !a2.is_empty() && a2 != a1 {
            keys.push((a2, alb, tit));
        }
        let mut unique_paths: std::collections::HashMap<String, &CatalogTrackEntry> =
            std::collections::HashMap::new();
        for k in &keys {
            if let Some(cands) = self.by_key.get(k) {
                for c in cands {
                    // Require compatible duration (±4s) whenever both durations are known.
                    if let (Some(in_ms), Some(cat_ms)) = (duration_ms, c.duration_ms) {
                        if cat_ms > 0 && in_ms.abs_diff(cat_ms as u64) > 4_000 {
                            continue;
                        }
                    }
                    unique_paths.entry(c.path.to_lowercase()).or_insert(c);
                }
            }
        }
        // Only surface advisory match when there is a single unambiguous candidate.
        if unique_paths.len() != 1 {
            return None;
        }
        let existing = *unique_paths.values().next()?;
        let existing_codec = existing.codec.clone().filter(|s| !s.trim().is_empty());
        let existing_label = existing_codec
            .as_deref()
            .unwrap_or("unknown format")
            .to_ascii_uppercase();
        let incoming_label = incoming_ext.to_ascii_uppercase();

        // Treat .m4a as container-ambiguous: only flag lossy->lossless upgrade when the
        // existing catalog codec is explicitly lossy and incoming is explicitly lossless.
        if existing_codec.as_deref().is_some_and(is_clearly_lossy_codec)
            && is_clearly_lossless_codec_or_ext(incoming_ext)
        {
            Some((
                "upgrade".into(),
                format!("Lossy → {incoming_label} upgrade (existing: {existing_label})"),
                existing.path.clone(),
                existing_codec,
            ))
        } else {
            Some((
                "duplicate".into(),
                format!("Possible duplicate in library ({existing_label})"),
                existing.path.clone(),
                existing_codec,
            ))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct MovedPair {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct ApprovedMovePair {
    pub source: String,
    pub destination: String,
    #[serde(default)]
    // Input-only: the UI may omit it (serde defaults to false).
    #[ts(as = "Option<bool>", optional)]
    pub is_companion: bool,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub expected_size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct MoveExecuteResult {
    pub undo_available: bool,
    pub operation_id: String,
    pub moved: usize,
    pub skipped: usize,
    pub failed: usize,
    pub pruned_dirs: usize,
    pub moved_pairs: Vec<MovedPair>,
    pub locked_sources: Vec<MovedPair>,
    pub errors: Vec<String>,
    pub cancelled: bool,
    pub recovery_needed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct MoveProgress {
    /// `"planning"` | `"moving"` | `"pruning"` | `"undoing"` | `"done"` | `"cancelled"` | `"error"`
    pub phase: String,
    pub operation_id: Option<String>,
    pub current: usize,
    pub total: usize,
    pub moved: usize,
    pub skipped: usize,
    pub failed: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current_file: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalPhase {
    Planned,
    Published,
    Completed,
    SourceLocked,
    Skipped,
    Failed,
    Undone,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub from: String,
    pub to: String,
    pub is_companion: bool,
    pub size_bytes: u64,
    pub blake3: Option<String>,
    pub phase: JournalPhase,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveJournal {
    pub version: u32,
    pub operation_id: String,
    pub created_at: String,
    pub ingest_root: String,
    pub created_dirs: Vec<String>,
    pub entries: Vec<JournalEntry>,
}

#[derive(Debug, Clone, Default)]
struct TrackMeta {
    artist: String,
    album_artist: String,
    track_artist: String,
    album: String,
    title: String,
    year: String,
    genre: String,
    track_num: String,
    disc: String,
    disc_num: Option<u32>,
    filename: String,
    ext: String,
    has_artist_tag: bool,
    has_album_tag: bool,
    has_title_tag: bool,
    duration_ms: Option<u64>,
}

fn is_ext_in(path: &Path, list: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let low = e.to_ascii_lowercase();
            list.iter().any(|x| *x == low)
        })
        .unwrap_or(false)
}

/// Truncates `s` cleanly on a char boundary so its UTF-16 length never exceeds `max_u16`
/// (NTFS enforces a hard 255 UTF-16 code-unit limit per path component, even with `\\?\`).
fn truncate_utf16(s: &str, max_u16: usize) -> &str {
    let mut u16_len = 0usize;
    let mut last_ok = 0usize;
    for (idx, ch) in s.char_indices() {
        let w = ch.len_utf16();
        if u16_len + w > max_u16 {
            break;
        }
        u16_len += w;
        last_ok = idx + ch.len_utf8();
    }
    &s[..last_ok]
}

fn is_windows_reserved_name(s: &str) -> bool {
    let upper = s.trim_end_matches('.').to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn sanitize_segment(raw: &str) -> String {
    sanitize_segment_max_u16(raw, 180)
}

fn sanitize_segment_max_u16(raw: &str, max_u16: usize) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let capped = truncate_utf16(&out, max_u16);
    let trimmed = capped.trim().trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "_".to_string()
    } else if is_windows_reserved_name(trimmed) {
        format!("{trimmed}_")
    } else {
        trimmed.to_string()
    }
}

fn read_meta(path: &Path) -> TrackMeta {
    let filename = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Track")
        .to_string();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let fallback_album = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("Unknown Album")
        .to_string();

    let mut m = TrackMeta {
        artist: "Unknown Artist".into(),
        album_artist: String::new(),
        track_artist: String::new(),
        album: fallback_album,
        title: filename.clone(),
        year: String::new(),
        genre: "Unknown Genre".into(),
        track_num: String::new(),
        disc: String::new(),
        disc_num: None,
        filename,
        ext,
        has_artist_tag: false,
        has_album_tag: false,
        has_title_tag: false,
        duration_ms: None,
    };

    let unc = paths::to_unc_path(&path.to_string_lossy());
    if let Ok(tagged) = Probe::open(&unc).and_then(|p| p.read()) {
        let dur_ms = tagged.properties().duration().as_millis() as u64;
        if dur_ms > 0 {
            m.duration_ms = Some(dur_ms);
        }
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(t) = tag.title() {
                let s = t.trim();
                if !s.is_empty() {
                    m.title = s.to_string();
                    m.has_title_tag = true;
                }
            }
            if let Some(a) = tag.artist() {
                let s = a.trim();
                if !s.is_empty() {
                    m.track_artist = s.to_string();
                    m.artist = s.to_string();
                    m.has_artist_tag = true;
                }
            }
            if let Some(aa) = tag.get_string(&lofty::tag::ItemKey::AlbumArtist) {
                let s = aa.trim();
                if !s.is_empty() {
                    m.album_artist = s.to_string();
                    m.artist = s.to_string();
                    m.has_artist_tag = true;
                }
            }
            if let Some(al) = tag.album() {
                let s = al.trim();
                if !s.is_empty() {
                    m.album = s.to_string();
                    m.has_album_tag = true;
                }
            }
            if let Some(g) = tag.genre() {
                let s = g.trim();
                if !s.is_empty() {
                    m.genre = s.to_string();
                }
            }
            if let Some(y) = tag.year() {
                if y > 0 {
                    m.year = format!("{y:04}");
                }
            }
            if let Some(tr) = tag.track() {
                if tr > 0 {
                    m.track_num = format!("{tr:02}");
                }
            }
            if let Some(d) = tag.disk() {
                if d > 0 {
                    m.disc_num = Some(d);
                    if d > 1 {
                        m.disc = d.to_string();
                    }
                }
            }
        }
    }
    if m.album_artist.is_empty() {
        m.album_artist = m.artist.clone();
    }
    if m.track_artist.is_empty() {
        m.track_artist = m.artist.clone();
    }
    m
}

/// Renders a relative path (using `/` separators) from a template and track metadata.
fn render_template(template: &str, m: &TrackMeta) -> Vec<String> {
    let tpl = if template.trim().is_empty() {
        DEFAULT_MOVE_TEMPLATE
    } else {
        template.trim()
    };
    let raw_segs: Vec<&str> = tpl.split(['/', '\\']).filter(|s| !s.trim().is_empty()).collect();
    let mut out = Vec::with_capacity(raw_segs.len());
    for (idx, seg) in raw_segs.iter().enumerate() {
        let mut s = seg
            .replace("{artist}", &m.artist)
            .replace("{album_artist}", &m.album_artist)
            .replace("{track_artist}", &m.track_artist)
            .replace("{album}", &m.album)
            .replace("{title}", &m.title)
            .replace("{year}", &m.year)
            .replace("{genre}", &m.genre)
            .replace("{track_num}", &m.track_num)
            .replace("{disc}", &m.disc)
            .replace("{filename}", &m.filename);

        s = s.replace("[]", "").replace("()", "");
        let mut cleaned = s.trim().to_string();
        while cleaned.starts_with('-') || cleaned.starts_with('·') {
            cleaned = cleaned.trim_start_matches(['-', '·', ' ']).to_string();
        }
        while cleaned.ends_with('-') {
            cleaned = cleaned.trim_end_matches(['-', ' ']).to_string();
        }
        let mut final_seg = sanitize_segment(&cleaned);
        if idx + 1 == raw_segs.len() && !m.ext.is_empty() {
            final_seg = format!("{final_seg}.{}", m.ext);
        }
        out.push(final_seg);
    }
    if out.is_empty() {
        out.push(if m.ext.is_empty() {
            sanitize_segment(&m.filename)
        } else {
            format!("{}.{}", sanitize_segment(&m.filename), m.ext)
        });
    }
    out
}

/// Collects audio + companion files from `sources` (files and/or folders).
///
/// Individually listed audio files are "promoted" to their folder's companions (`.cue`, cover art,
/// `.log`, …) when **every** audio file directly inside that folder is part of the request, so a
/// whole-album selection behaves like moving the folder. Partial-folder selections stay file-only.
/// Folders listed in `no_promote_roots` (e.g. the configured Incoming roots, where unrelated loose
/// downloads may sit side by side) never donate companions this way.
fn collect_input_files_promoting(
    sources: &[String],
    no_promote_roots: &[String],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut audio = Vec::new();
    let mut companions = Vec::new();
    let mut seen = HashSet::new();
    // Parent folder key -> (folder path, explicitly requested audio basenames, lowercased).
    let mut loose_audio_by_folder: std::collections::BTreeMap<String, (PathBuf, HashSet<String>)> =
        std::collections::BTreeMap::new();

    for raw in sources {
        let unc = paths::to_unc_path(raw);
        if !unc.exists() {
            continue;
        }
        if unc.is_file() {
            // Inputs dedup by compare_key: case-distinct files on a case-sensitive POSIX volume
            // are both kept. Destination sets below stay case-folded (fail safe on case-insensitive
            // volumes: a false "duplicate target" refuses, a missed one could overwrite).
            let key = paths::compare_key(&unc.to_string_lossy());
            if seen.insert(key) {
                if is_ext_in(&unc, AUDIO_EXTS) {
                    if let (Some(parent), Some(name)) =
                        (unc.parent(), unc.file_name().and_then(|n| n.to_str()))
                    {
                        let pkey = paths::display_path(&parent.to_string_lossy()).to_lowercase();
                        loose_audio_by_folder
                            .entry(pkey)
                            .or_insert_with(|| (parent.to_path_buf(), HashSet::new()))
                            .1
                            .insert(name.to_lowercase());
                    }
                    audio.push(unc);
                } else if is_ext_in(&unc, COMPANION_EXTS) {
                    companions.push(unc);
                }
            }
        } else if unc.is_dir() {
            for entry in WalkDir::new(&unc).follow_links(false).into_iter().filter_map(|e| e.ok()) {
                if !entry.file_type().is_file() {
                    continue;
                }
                let p = entry.into_path();
                let key = paths::compare_key(&p.to_string_lossy());
                if !seen.insert(key) {
                    continue;
                }
                if is_ext_in(&p, AUDIO_EXTS) {
                    audio.push(p);
                } else if is_ext_in(&p, COMPANION_EXTS) {
                    companions.push(p);
                }
            }
        }
    }

    // Lexical and resolved keys, so a junction / 8.3 / `\\?\` spelling of an Incoming root
    // is still recognised.
    let excluded: HashSet<String> = no_promote_roots
        .iter()
        .filter(|r| !r.trim().is_empty())
        .flat_map(|r| [paths::compare_key(r), paths::identity_key(r)])
        .collect();
    for (folder, requested) in loose_audio_by_folder.values() {
        let folder_disp = paths::display_path(&folder.to_string_lossy());
        if excluded.contains(&paths::compare_key(&folder_disp)) || excluded.contains(&paths::identity_key(&folder_disp)) {
            continue;
        }
        let Ok(read) = fs::read_dir(folder) else { continue };
        let mut folder_companions = Vec::new();
        let mut fully_selected = true;
        for entry in read.filter_map(|e| e.ok()) {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let p = entry.path();
            if is_ext_in(&p, AUDIO_EXTS) {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if !requested.contains(&name) {
                    fully_selected = false;
                    break;
                }
            } else if is_ext_in(&p, COMPANION_EXTS) {
                folder_companions.push(p);
            }
        }
        if !fully_selected {
            continue;
        }
        for p in folder_companions {
            let key = paths::compare_key(&p.to_string_lossy());
            if seen.insert(key) {
                companions.push(p);
            }
        }
    }

    audio.sort();
    companions.sort();
    (audio, companions)
}

enum CueParseOutcome {
    /// Unambiguous same-folder quoted `FILE "..."` references (lowercased basenames).
    SameFolderRefs(Vec<String>),
    /// Unsupported relative, escaping, unquoted, or empty FILE directive.
    Unsupported(String),
}

fn parse_cue_same_folder_files(cue_path: &Path) -> CueParseOutcome {
    let raw = match fs::read(cue_path) {
        Ok(b) => b,
        Err(e) => return CueParseOutcome::Unsupported(format!("Could not read CUE sheet: {e}")),
    };
    let text = String::from_utf8_lossy(&raw);
    let mut refs = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start_matches('\u{feff}').trim();
        let Some(rest) = trimmed
            .strip_prefix("FILE ")
            .or_else(|| trimmed.strip_prefix("file "))
            .or_else(|| {
                if trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case("FILE ") {
                    Some(&trimmed[5..])
                } else {
                    None
                }
            })
        else {
            continue;
        };
        let rest = rest.trim();
        if !rest.starts_with('"') {
            return CueParseOutcome::Unsupported(
                "CUE sheet uses unquoted FILE directive (left unchanged)".into(),
            );
        }
        let after_open = &rest[1..];
        let Some(close_idx) = after_open.find('"') else {
            return CueParseOutcome::Unsupported(
                "CUE sheet has malformed FILE directive (left unchanged)".into(),
            );
        };
        let fname = after_open[..close_idx].trim();
        if fname.is_empty()
            || fname.contains('/')
            || fname.contains('\\')
            || fname.contains("..")
        {
            return CueParseOutcome::Unsupported(
                "CUE sheet references relative or external path (left unchanged)".into(),
            );
        }
        refs.push(fname.to_lowercase());
    }
    if refs.is_empty() {
        CueParseOutcome::Unsupported("CUE sheet contains no FILE directive".into())
    } else {
        CueParseOutcome::SameFolderRefs(refs)
    }
}

/// Computes a dry-run preview of moving `sources` into a validated `ingest_root` using `template`
/// (no catalog badges). Test-only: the app always previews with the catalog.
#[cfg(test)]
pub fn preview_move(
    sources: &[String],
    ingest_root: &str,
    template: &str,
) -> Result<MovePreviewResult, String> {
    preview_move_with_catalog(sources, ingest_root, template, None, &[])
}

/// Computes a dry-run preview with optional read-only catalog advisory duplicate/upgrade badges,
/// conservative same-folder CUE filename preservation, and consistent whole-album multi-disc prefixing.
pub fn preview_move_with_catalog(
    sources: &[String],
    ingest_root: &str,
    template: &str,
    catalog_index: Option<&CatalogDuplicateIndex>,
    no_promote_roots: &[String],
) -> Result<MovePreviewResult, String> {
    let dest_root_unc = paths::validate_ingest_root(ingest_root)?;
    let dest_root_clean = paths::display_path(&dest_root_unc.to_string_lossy());
    let tpl = if template.trim().is_empty() {
        DEFAULT_MOVE_TEMPLATE.to_string()
    } else {
        template.trim().to_string()
    };
    let tpl_has_disc = tpl.contains("{disc}");

    let (audio_files, companion_files) = collect_input_files_promoting(sources, no_promote_roots);

    // Pre-read metadata and index audio basenames per source folder for conservative CUE
    // validation and consistent whole-album multi-disc detection.
    let mut audio_metas: Vec<TrackMeta> = Vec::with_capacity(audio_files.len());
    let mut folder_audio_names: std::collections::HashMap<String, HashSet<String>> =
        std::collections::HashMap::new();
    let mut folder_discs: std::collections::HashMap<String, BTreeSet<u32>> =
        std::collections::HashMap::new();

    for src in &audio_files {
        let meta = read_meta(src);
        if let Some(parent) = src.parent() {
            let pkey = paths::display_path(&parent.to_string_lossy()).to_lowercase();
            if let Some(fname) = src.file_name().and_then(|n| n.to_str()) {
                folder_audio_names
                    .entry(pkey.clone())
                    .or_default()
                    .insert(fname.to_lowercase());
            }
            if let Some(d) = meta.disc_num {
                folder_discs.entry(pkey).or_default().insert(d);
            }
        }
        audio_metas.push(meta);
    }

    let multi_disc_folders: HashSet<String> = folder_discs
        .into_iter()
        .filter(|(_, discs)| discs.len() > 1 || discs.iter().any(|&d| d > 1))
        .map(|(k, _)| k)
        .collect();

    // Conservative CUE handling: only preserve filenames for unambiguous same-folder CUE sets
    // where every referenced audio file is present in the same source folder.
    let mut cue_preserved_by_folder: std::collections::HashMap<String, HashSet<String>> =
        std::collections::HashMap::new();
    let mut cue_warnings: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();

    for comp in &companion_files {
        let is_cue = comp
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cue"));
        if !is_cue {
            continue;
        }
        let Some(parent) = comp.parent() else { continue };
        let pkey = paths::display_path(&parent.to_string_lossy()).to_lowercase();
        let comp_key = paths::display_path(&comp.to_string_lossy()).to_lowercase();
        match parse_cue_same_folder_files(comp) {
            CueParseOutcome::SameFolderRefs(refs) => {
                let present = folder_audio_names.get(&pkey);
                let all_present = present
                    .is_some_and(|set| refs.iter().all(|r| set.contains(r)));
                if all_present {
                    let entry = cue_preserved_by_folder.entry(pkey).or_default();
                    for r in refs {
                        entry.insert(r);
                    }
                } else {
                    cue_warnings.insert(
                        comp_key,
                        "CUE sheet references missing audio file in this folder".into(),
                    );
                }
            }
            CueParseOutcome::Unsupported(msg) => {
                cue_warnings.insert(comp_key, msg);
            }
        }
    }

    let mut items = Vec::new();
    let mut planned_dests: HashSet<String> = HashSet::new();
    // Source folder -> every destination folder its audio goes to.
    let mut folder_dest_map: std::collections::HashMap<String, BTreeSet<PathBuf>> =
        std::collections::HashMap::new();

    for (src, mut meta) in audio_files.iter().zip(audio_metas.into_iter()) {
        let src_disp = paths::display_path(&src.to_string_lossy());
        let size_bytes = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
        let pkey = src
            .parent()
            .map(|p| paths::display_path(&p.to_string_lossy()).to_lowercase())
            .unwrap_or_default();
        let orig_fname = src
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let is_cue_preserved = cue_preserved_by_folder
            .get(&pkey)
            .is_some_and(|set| set.contains(&orig_fname.to_lowercase()));

        // Apply consistent whole-album multi-disc prefix (including disc 1) unless
        // CUE preservation takes precedence or the template already uses {disc}.
        if !is_cue_preserved
            && !tpl_has_disc
            && multi_disc_folders.contains(&pkey)
            && !meta.track_num.is_empty()
        {
            let d = meta.disc_num.unwrap_or(1);
            meta.track_num = format!("{d}-{}", meta.track_num);
        }

        let mut segs = render_template(&tpl, &meta);
        if is_cue_preserved && !orig_fname.is_empty() {
            if let Some(last) = segs.last_mut() {
                *last = sanitize_segment(&orig_fname);
            }
        }

        let mut dst = dest_root_unc.clone();
        for seg in &segs {
            dst.push(seg);
        }
        let dst_disp = paths::display_path(&dst.to_string_lossy());
        let dst_key = dst_disp.to_lowercase();

        if !pkey.is_empty() {
            if let Some(dst_parent) = dst.parent() {
                folder_dest_map.entry(pkey).or_default().insert(dst_parent.to_path_buf());
            }
        }

        let (status, reason) = if paths::assert_writable(&src_disp).is_err() {
            ("blocked".into(), Some("Source is inside a protected read-only archive".into()))
        } else if paths::assert_move_destination(&dst_disp, &dest_root_clean).is_err() {
            (
                "blocked".into(),
                Some("Destination resolves outside the approved ingestion folder".into()),
            )
        } else if dst.exists() {
            ("conflict".into(), Some("Target file already exists (will not overwrite)".into()))
        } else if !planned_dests.insert(dst_key) {
            ("conflict".into(), Some("Duplicate target path in this batch".into()))
        } else if is_cue_preserved {
            ("ready".into(), Some("CUE-linked filename preserved".into()))
        } else {
            ("ready".into(), None)
        };

        // Advisory-only catalog duplicate/upgrade lookup (requires non-placeholder tags).
        let (catalog_match, catalog_match_detail, existing_path, existing_codec) =
            if status == "ready"
                && meta.has_artist_tag
                && meta.has_album_tag
                && meta.has_title_tag
            {
                match catalog_index.and_then(|idx| {
                    idx.lookup_advisory(
                        &meta.artist,
                        &meta.album_artist,
                        &meta.album,
                        &meta.title,
                        meta.duration_ms,
                        &meta.ext,
                    )
                }) {
                    Some((kind, detail, path, codec)) => {
                        (Some(kind), Some(detail), Some(path), codec)
                    }
                    None => (None, None, None, None),
                }
            } else {
                (None, None, None, None)
            };

        items.push(MovePreviewItem {
            source: src_disp,
            destination: dst_disp,
            is_companion: false,
            size_bytes,
            status,
            reason,
            catalog_match,
            catalog_match_detail,
            existing_path,
            existing_codec,
            same_volume: false,
        });
    }

    for comp in &companion_files {
        let Some(parent) = comp.parent() else { continue };
        let pkey = paths::display_path(&parent.to_string_lossy()).to_lowercase();
        let Some(dst_dirs) = folder_dest_map.get(&pkey) else { continue };
        let Some(dst_dir) = dst_dirs.iter().next() else { continue };
        let Some(fname) = comp.file_name().and_then(|n| n.to_str()) else { continue };
        // Tracks of this folder go to several album folders (e.g. mixed artists without an
        // album artist): a CUE sheet or cover belongs to none of them alone. Leave it in place.
        let split = dst_dirs.len() > 1;

        let src_disp = paths::display_path(&comp.to_string_lossy());
        let src_key = src_disp.to_lowercase();
        let size_bytes = fs::metadata(comp).map(|m| m.len()).unwrap_or(0);
        let dst = dst_dir.join(sanitize_segment(fname));
        let dst_disp = paths::display_path(&dst.to_string_lossy());
        let dst_key = dst_disp.to_lowercase();

        let (status, reason) = if paths::assert_writable(&src_disp).is_err() {
            ("blocked".into(), Some("Source is inside a protected read-only archive".into()))
        } else if split {
            (
                "blocked".into(),
                Some(format!(
                    "Tracks from this folder go to {} album folders: companion left in place",
                    dst_dirs.len()
                )),
            )
        } else if paths::assert_move_destination(&dst_disp, &dest_root_clean).is_err() {
            (
                "blocked".into(),
                Some("Destination resolves outside the approved ingestion folder".into()),
            )
        } else if dst.exists() || !planned_dests.insert(dst_key) {
            ("conflict".into(), Some("Target companion file already exists".into()))
        } else if let Some(warn) = cue_warnings.get(&src_key) {
            ("ready".into(), Some(warn.clone()))
        } else {
            ("ready".into(), None)
        };

        items.push(MovePreviewItem {
            source: src_disp,
            destination: dst_disp,
            is_companion: true,
            size_bytes,
            status,
            reason,
            catalog_match: None,
            catalog_match_detail: None,
            existing_path: None,
            existing_codec: None,
            same_volume: false,
        });
    }

    let ready_count = items.iter().filter(|i| i.status == "ready").count();
    let conflict_count = items.iter().filter(|i| i.status == "conflict").count();
    let blocked_count = items.iter().filter(|i| i.status == "blocked").count();
    let duplicate_count = items
        .iter()
        .filter(|i| i.catalog_match.as_deref() == Some("duplicate"))
        .count();
    let upgrade_count = items
        .iter()
        .filter(|i| i.catalog_match.as_deref() == Some("upgrade"))
        .count();
    let total_bytes = items
        .iter()
        .filter(|i| i.status == "ready")
        .map(|i| i.size_bytes)
        .sum();

    // Pre-flight free-space check (advisory; the move itself still fails safely per file).
    let free_bytes = available_space(&dest_root_unc);
    let dest_volume = volume_key(&dest_root_unc);
    let mut vol_cache: std::collections::HashMap<PathBuf, Option<String>> = std::collections::HashMap::new();
    for it in items.iter_mut() {
        let src = paths::to_unc_path(&it.source);
        let dir = src.parent().map(Path::to_path_buf).unwrap_or(src);
        let vol = vol_cache.entry(dir.clone()).or_insert_with(|| volume_key(&dir)).clone();
        it.same_volume = dest_volume.is_some() && vol == dest_volume;
    }
    let ready = || items.iter().filter(|i| i.status == "ready");
    let same_volume = ready().all(|i| i.same_volume);
    let required_bytes = required_move_bytes(ready().map(|i| (i.size_bytes, i.same_volume)));
    let _ = total_bytes;
    let space_warning = free_space_warning(required_bytes, free_bytes);

    Ok(MovePreviewResult {
        destination_root: dest_root_clean,
        template: tpl,
        items,
        ready_count,
        conflict_count,
        blocked_count,
        duplicate_count,
        upgrade_count,
        total_bytes,
        free_bytes,
        same_volume,
        required_bytes,
        space_warning,
    })
}

fn persist_journal(journal_dir: &Path, journal: &MoveJournal) -> Result<(), String> {
    let dir_str = journal_dir.to_string_lossy().to_string();
    let dir_unc = paths::assert_writable(&dir_str)?;
    fs::create_dir_all(&dir_unc).map_err(|e| format!("create journal dir: {e}"))?;

    let final_path = dir_unc.join(format!("{}.json", journal.operation_id));
    let tmp_path = dir_unc.join(format!("{}.json.tmp", journal.operation_id));
    let final_unc = paths::assert_writable(&final_path.to_string_lossy())?;
    let tmp_unc = paths::assert_writable(&tmp_path.to_string_lossy())?;

    let payload =
        serde_json::to_vec_pretty(journal).map_err(|e| format!("serialize journal: {e}"))?;
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_unc)
            .map_err(|e| format!("open journal tmp: {e}"))?;
        f.write_all(&payload)
            .map_err(|e| format!("write journal tmp: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("sync journal tmp: {e}"))?;
    }
    fs::rename(&tmp_unc, &final_unc).map_err(|e| format!("commit journal: {e}"))?;
    Ok(())
}

fn load_journal(journal_dir: &Path, operation_id: &str) -> Result<MoveJournal, String> {
    let parsed_uuid = uuid::Uuid::parse_str(operation_id.trim())
        .map_err(|_| "Invalid move operation ID".to_string())?;
    let file_path = journal_dir.join(format!("{parsed_uuid}.json"));
    let raw = fs::read_to_string(&file_path)
        .map_err(|e| format!("Move journal not found for operation {parsed_uuid}: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("Corrupt move journal {parsed_uuid}: {e}"))
}

fn hash_file(path: &Path) -> Result<(u64, String), String> {
    let mut f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize().to_hex().to_string()))
}

/// Atomically publishes `stage_unc` to `dst_unc` WITHOUT overwriting an existing file.
fn publish_no_replace(stage_unc: &Path, dst_unc: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};

        let src_w: Vec<u16> = stage_unc
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst_w: Vec<u16> = dst_unc
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // Flags = 0 (NO MOVEFILE_REPLACE_EXISTING, NO MOVEFILE_COPY_ALLOWED):
        // atomic same-volume rename that fails with ERROR_ALREADY_EXISTS if dst exists.
        unsafe { MoveFileExW(PCWSTR(src_w.as_ptr()), PCWSTR(dst_w.as_ptr()), MOVE_FILE_FLAGS(0)) }
            .map_err(|e| format!("publish without overwrite failed: {e}"))?;
        Ok(())
    }

    #[cfg(not(windows))]
    {
        fs::hard_link(stage_unc, dst_unc)
            .map_err(|e| format!("publish without overwrite failed: {e}"))?;
        let _ = fs::remove_file(stage_unc);
        Ok(())
    }
}

/// Copies `src_unc` to an operation-owned exclusive staging file in `dst_unc.parent()`,
/// verifies byte length + `blake3`, `sync_all`s, and publishes atomically without replace.
/// On any failure before publish, removes ONLY the owned staging file.
#[cfg(test)]
fn stage_verify_and_publish(
    src_unc: &Path,
    dst_unc: &Path,
    op_short: &str,
    idx: usize,
    output_root: Option<&str>,
) -> Result<(u64, String), String> {
    stage_verify_and_publish_with_progress(src_unc, dst_unc, op_short, idx, output_root, |_| {})
}

fn stage_verify_and_publish_with_progress<F>(
    src_unc: &Path,
    dst_unc: &Path,
    op_short: &str,
    idx: usize,
    output_root: Option<&str>,
    mut on_bytes: F,
) -> Result<(u64, String), String>
where
    F: FnMut(u64),
{
    let dst_parent = dst_unc
        .parent()
        .ok_or_else(|| "destination has no parent directory".to_string())?;
    let stage_name = format!(".music-deck-stage-{op_short}-{idx}.tmp");
    let stage_unc = dst_parent.join(stage_name);
    let stage_disp = paths::display_path(&stage_unc.to_string_lossy());
    if let Some(root) = output_root {
        paths::assert_move_destination(&stage_disp, root)?;
        paths::assert_move_destination(&dst_unc.to_string_lossy(), root)?;
    } else {
        paths::assert_writable(&stage_disp)?;
    }

    let mut src_file = File::open(src_unc).map_err(|e| format!("open source: {e}"))?;
    let expected_len = src_file
        .metadata()
        .map_err(|e| format!("stat source: {e}"))?
        .len();

    let mut stage_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stage_unc)
        .map_err(|e| format!("create exclusive staging file: {e}"))?;

    let copy_result: Result<(u64, String), String> = (|| {
        let mut hasher = blake3::Hasher::new();
        let mut buf = [0u8; 64 * 1024];
        let mut copied = 0u64;
        let mut last_emit_bytes = 0u64;
        let mut last_emit_at = std::time::Instant::now();
        loop {
            let n = src_file
                .read(&mut buf)
                .map_err(|e| format!("read source: {e}"))?;
            if n == 0 {
                break;
            }
            stage_file
                .write_all(&buf[..n])
                .map_err(|e| format!("write staging: {e}"))?;
            hasher.update(&buf[..n]);
            copied += n as u64;
            if copied.saturating_sub(last_emit_bytes) >= 2 * 1024 * 1024
                && last_emit_at.elapsed() >= std::time::Duration::from_millis(80)
            {
                on_bytes(copied);
                last_emit_bytes = copied;
                last_emit_at = std::time::Instant::now();
            }
        }
        stage_file
            .sync_all()
            .map_err(|e| format!("sync staging: {e}"))?;
        let post_src_len = src_file
            .metadata()
            .map_err(|e| format!("re-stat source: {e}"))?
            .len();
        if copied != expected_len || post_src_len != expected_len {
            return Err(format!(
                "source changed during copy (copied={copied}, before={expected_len}, after={post_src_len})"
            ));
        }
        Ok((copied, hasher.finalize().to_hex().to_string()))
    })();

    drop(stage_file);
    drop(src_file);

    let (copied, expected_hash) = match copy_result {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&stage_unc);
            return Err(e);
        }
    };

    // Re-read staged file to confirm on-disk integrity before publishing.
    match hash_file(&stage_unc) {
        Ok((staged_len, staged_hash)) if staged_len == copied && staged_hash == expected_hash => {}
        Ok((staged_len, _)) => {
            let _ = fs::remove_file(&stage_unc);
            return Err(format!(
                "staged file integrity mismatch (len={staged_len}, expected={copied})"
            ));
        }
        Err(e) => {
            let _ = fs::remove_file(&stage_unc);
            return Err(format!("verify staged file: {e}"));
        }
    }

    if let Err(e) = publish_no_replace(&stage_unc, dst_unc) {
        let _ = fs::remove_file(&stage_unc);
        return Err(e);
    }

    Ok((copied, expected_hash))
}

/// Records any directories along `dst_parent` (up to `stop_root`) that do not exist yet,
/// then creates `dst_parent`, returning the newly created directories so Undo only prunes
/// verified operation-owned directories.
fn create_dirs_tracking_owned(
    dst_parent: &Path,
    stop_root: &Path,
    created_set: &mut BTreeSet<String>,
) -> Result<(), String> {
    let mut to_create = Vec::new();
    let mut cur = dst_parent;
    while !cur.exists() {
        let disp = paths::display_path(&cur.to_string_lossy());
        paths::assert_move_destination(&disp, &stop_root.to_string_lossy())?;
        to_create.push(disp);
        if cur == stop_root {
            break;
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => break,
        }
    }
    fs::create_dir_all(dst_parent).map_err(|e| format!("mkdir {}: {e}", dst_parent.display()))?;
    for d in to_create {
        created_set.insert(d);
    }
    Ok(())
}

fn short_file_label(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
        .to_string()
}

/// Test fixture: preview + execute every `ready` item in one call. Production goes through
/// `execute_approved_move_with_progress` with the pairs the user approved in the preview.
#[cfg(test)]
pub fn execute_move_with_journal_dir(
    sources: &[String],
    ingest_root: &str,
    template: &str,
    journal_dir: &Path,
) -> Result<MoveExecuteResult, String> {
    execute_move_with_journal_dir_progress(sources, ingest_root, template, journal_dir, |_| {})
}

#[cfg(test)]
pub fn execute_move_with_journal_dir_progress<F>(
    sources: &[String],
    ingest_root: &str,
    template: &str,
    journal_dir: &Path,
    mut on_progress: F,
) -> Result<MoveExecuteResult, String>
where
    F: FnMut(MoveProgress),
{
    let op_id = uuid::Uuid::new_v4().to_string();
    on_progress(MoveProgress {
        phase: "planning".into(),
        operation_id: Some(op_id.clone()),
        current: 0,
        total: 0,
        moved: 0,
        skipped: 0,
        failed: 0,
        bytes_done: 0,
        bytes_total: 0,
        current_file: None,
        message: "Scanning source files & building move plan…".into(),
    });

    let preview = preview_move(sources, ingest_root, template)?;
    let pre_skipped = preview.items.iter().filter(|it| it.status != "ready").count();
    let approved_pairs: Vec<ApprovedMovePair> = preview
        .items
        .into_iter()
        .filter(|it| it.status == "ready")
        .map(|it| ApprovedMovePair {
            source: it.source,
            destination: it.destination,
            is_companion: it.is_companion,
            expected_size_bytes: Some(it.size_bytes),
        })
        .collect();

    let mut res = execute_approved_move_with_journal_dir_progress(
        &approved_pairs,
        ingest_root,
        journal_dir,
        op_id,
        None,
        on_progress,
    )?;
    res.skipped += pre_skipped;
    Ok(res)
}

pub fn execute_approved_move_with_progress<F>(
    approved_pairs: &[ApprovedMovePair],
    ingest_root: &str,
    op_id: String,
    cancel: Option<&AtomicBool>,
    on_progress: F,
) -> Result<MoveExecuteResult, String>
where
    F: FnMut(MoveProgress),
{
    let journal_dir = paths::move_journals_dir();
    execute_approved_move_with_journal_dir_progress(
        approved_pairs,
        ingest_root,
        &journal_dir,
        op_id,
        cancel,
        on_progress,
    )
}

pub fn execute_approved_move_with_journal_dir_progress<F>(
    approved_pairs: &[ApprovedMovePair],
    ingest_root: &str,
    journal_dir: &Path,
    op_id: String,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<MoveExecuteResult, String>
where
    F: FnMut(MoveProgress),
{
    let dest_root_unc = paths::validate_ingest_root(ingest_root)?;
    let dest_root_clean = paths::display_path(&dest_root_unc.to_string_lossy());
    let op_short = &op_id[..8.min(op_id.len())];

    on_progress(MoveProgress {
        phase: "planning".into(),
        operation_id: Some(op_id.clone()),
        current: 0,
        total: approved_pairs.len(),
        moved: 0,
        skipped: 0,
        failed: 0,
        bytes_done: 0,
        bytes_total: 0,
        current_file: None,
        message: "Validating approved move plan…".into(),
    });

    // Validate every approved source/destination pair strictly against the approved plan
    // without replanning or scanning unapproved files.
    let mut entries = Vec::with_capacity(approved_pairs.len());
    let mut seen_sources: HashSet<String> = HashSet::new();
    let mut seen_dests: HashSet<String> = HashSet::new();
    let mut total_ready = 0usize;
    let mut bytes_total = 0u64;

    for pair in approved_pairs {
        let from_disp = paths::display_path(&pair.source);
        let to_disp = paths::display_path(&pair.destination);
        let src_key = paths::compare_key(&from_disp);
        let dst_key = to_disp.to_lowercase(); // case-folded on every OS: see collect_input_files_promoting
        let src_unc = paths::to_unc_path(&from_disp);
        let dst_unc = paths::to_unc_path(&to_disp);

        let (phase, detail, size_bytes) = if !seen_sources.insert(src_key) {
            (
                JournalPhase::Skipped,
                Some("Duplicate source entry in approved batch".into()),
                0,
            )
        } else if !seen_dests.insert(dst_key) {
            (
                JournalPhase::Skipped,
                Some("Duplicate target path in approved batch".into()),
                0,
            )
        } else if let Err(e) = paths::assert_writable(&from_disp) {
            (JournalPhase::Skipped, Some(e), 0)
        } else if let Err(e) = paths::assert_move_destination(&to_disp, &dest_root_clean) {
            (JournalPhase::Skipped, Some(e), 0)
        } else if !paths::is_inside_root(&to_disp, &dest_root_clean) {
            (
                JournalPhase::Skipped,
                Some("Destination escaped ingestion root".into()),
                0,
            )
        } else if !src_unc.exists() || !src_unc.is_file() {
            (
                JournalPhase::Skipped,
                Some("Source file no longer exists since preview".into()),
                0,
            )
        } else if dst_unc.exists() {
            (
                JournalPhase::Skipped,
                Some("Target file already exists (will not overwrite)".into()),
                0,
            )
        } else {
            match fs::metadata(&src_unc) {
                Ok(meta) => {
                    let cur_len = meta.len();
                    if let Some(exp) = pair.expected_size_bytes {
                        if cur_len != exp {
                            (
                                JournalPhase::Skipped,
                                Some("Source file size changed since preview".into()),
                                cur_len,
                            )
                        } else {
                            total_ready += 1;
                            bytes_total = bytes_total.saturating_add(cur_len);
                            (JournalPhase::Planned, None, cur_len)
                        }
                    } else {
                        total_ready += 1;
                        bytes_total = bytes_total.saturating_add(cur_len);
                        (JournalPhase::Planned, None, cur_len)
                    }
                }
                Err(e) => (
                    JournalPhase::Skipped,
                    Some(format!("Could not stat source file: {e}")),
                    0,
                ),
            }
        };

        entries.push(JournalEntry {
            from: from_disp,
            to: to_disp,
            is_companion: pair.is_companion,
            size_bytes,
            blake3: None,
            phase,
            detail,
        });
    }

    let mut journal = MoveJournal {
        version: 1,
        operation_id: op_id.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
        ingest_root: dest_root_clean.clone(),
        created_dirs: Vec::new(),
        entries,
    };
    persist_journal(journal_dir, &journal)?;

    let mut moved = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut processed_ready = 0usize;
    let mut bytes_completed = 0u64;
    let mut moved_pairs = Vec::new();
    let mut locked_sources = Vec::new();
    let mut errors = Vec::new();
    let mut candidate_src_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut owned_dst_dirs: BTreeSet<String> = BTreeSet::new();
    let mut cancelled = false;
    let mut recovery_needed = false;

    for idx in 0..journal.entries.len() {
        if journal.entries[idx].phase != JournalPhase::Planned {
            skipped += 1;
            if let Some(ref reason) = journal.entries[idx].detail {
                errors.push(format!("{}: {reason}", journal.entries[idx].from));
            }
            continue;
        }

        // Safe between-file cancel: check ONLY before starting the next file so no
        // publish/unlink pair is ever interrupted mid-flight.
        if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            cancelled = true;
            for rem in idx..journal.entries.len() {
                if journal.entries[rem].phase == JournalPhase::Planned {
                    journal.entries[rem].phase = JournalPhase::Skipped;
                    journal.entries[rem].detail = Some("Cancelled by user".into());
                    skipped += 1;
                } else if journal.entries[rem].phase == JournalPhase::Skipped {
                    skipped += 1;
                }
            }
            if let Err(e) = persist_journal(journal_dir, &journal) {
                recovery_needed = true;
                errors.push(format!("journal write failed during cancel: {e}"));
            }
            break;
        }

        processed_ready += 1;
        let from_str = journal.entries[idx].from.clone();
        let to_str = journal.entries[idx].to.clone();
        let planned_size = journal.entries[idx].size_bytes;
        let file_label = short_file_label(&from_str);

        on_progress(MoveProgress {
            phase: "moving".into(),
            operation_id: Some(op_id.clone()),
            current: processed_ready,
            total: total_ready,
            moved,
            skipped,
            failed,
            bytes_done: bytes_completed,
            bytes_total,
            current_file: Some(file_label.clone()),
            message: format!("Moving {processed_ready}/{total_ready}: {file_label}"),
        });

        // Re-verify BOTH source and destination boundaries at execution time.
        if let Err(e) = paths::assert_writable(&from_str) {
            journal.entries[idx].phase = JournalPhase::Skipped;
            journal.entries[idx].detail = Some(e.clone());
            skipped += 1;
            bytes_completed = bytes_completed.saturating_add(planned_size).min(bytes_total);
            errors.push(format!("{from_str}: {e}"));
            if let Err(je) = persist_journal(journal_dir, &journal) {
                recovery_needed = true;
                errors.push(format!("journal write failed for {from_str}: {je}"));
                break;
            }
            continue;
        }
        if let Err(e) = paths::assert_move_destination(&to_str, &dest_root_clean) {
            journal.entries[idx].phase = JournalPhase::Skipped;
            journal.entries[idx].detail = Some(e.clone());
            skipped += 1;
            bytes_completed = bytes_completed.saturating_add(planned_size).min(bytes_total);
            errors.push(format!("{to_str}: {e}"));
            if let Err(je) = persist_journal(journal_dir, &journal) {
                recovery_needed = true;
                errors.push(format!("journal write failed for {to_str}: {je}"));
                break;
            }
            continue;
        }
        if !paths::is_inside_root(&to_str, &dest_root_clean) {
            let msg = "destination escaped ingestion root".to_string();
            journal.entries[idx].phase = JournalPhase::Skipped;
            journal.entries[idx].detail = Some(msg.clone());
            skipped += 1;
            bytes_completed = bytes_completed.saturating_add(planned_size).min(bytes_total);
            errors.push(format!("{to_str}: {msg}"));
            if let Err(je) = persist_journal(journal_dir, &journal) {
                recovery_needed = true;
                errors.push(format!("journal write failed for {to_str}: {je}"));
                break;
            }
            continue;
        }

        let src_unc = paths::to_unc_path(&from_str);
        let dst_unc = paths::to_unc_path(&to_str);

        if let Some(parent) = dst_unc.parent() {
            if let Err(e) = create_dirs_tracking_owned(parent, &dest_root_unc, &mut owned_dst_dirs)
            {
                journal.entries[idx].phase = JournalPhase::Failed;
                journal.entries[idx].detail = Some(e.clone());
                failed += 1;
                bytes_completed = bytes_completed.saturating_add(planned_size).min(bytes_total);
                errors.push(format!("mkdir {to_str}: {e}"));
                if let Err(je) = persist_journal(journal_dir, &journal) {
                    recovery_needed = true;
                    errors.push(format!("journal write failed after mkdir error: {je}"));
                    break;
                }
                continue;
            }
            journal.created_dirs = owned_dst_dirs.iter().cloned().collect();
        }

        let (verified_len, digest) = match stage_verify_and_publish_with_progress(
            &src_unc,
            &dst_unc,
            op_short,
            idx,
            Some(ingest_root),
            |copied_in_file| {
                on_progress(MoveProgress {
                    phase: "moving".into(),
                    operation_id: Some(op_id.clone()),
                    current: processed_ready,
                    total: total_ready,
                    moved,
                    skipped,
                    failed,
                    bytes_done: bytes_completed.saturating_add(copied_in_file).min(bytes_total),
                    bytes_total,
                    current_file: Some(file_label.clone()),
                    message: format!("Copying {processed_ready}/{total_ready}: {file_label}"),
                });
            },
        ) {
            Ok(v) => v,
            Err(e) => {
                journal.entries[idx].phase = JournalPhase::Failed;
                journal.entries[idx].detail = Some(e.clone());
                failed += 1;
                bytes_completed = bytes_completed.saturating_add(planned_size).min(bytes_total);
                errors.push(format!("{from_str}: {e}"));
                if let Err(je) = persist_journal(journal_dir, &journal) {
                    recovery_needed = true;
                    errors.push(format!("journal write failed after publish error: {je}"));
                    break;
                }
                continue;
            }
        };

        // Journal Published durably BEFORE unlinking the source!
        journal.entries[idx].size_bytes = verified_len;
        journal.entries[idx].blake3 = Some(digest);
        journal.entries[idx].phase = JournalPhase::Published;
        journal.entries[idx].detail = None;
        if let Err(e) = persist_journal(journal_dir, &journal) {
            recovery_needed = true;
            failed += 1;
            bytes_completed = bytes_completed.saturating_add(planned_size).min(bytes_total);
            errors.push(format!(
                "journal write failed after publish for {to_str} (source left intact; recovery needed): {e}"
            ));
            break;
        }

        // Remove verified source. If locked, record explicit recoverable SourceLocked state.
        if let Err(e) = fs::remove_file(&src_unc) {
            let msg = format!("copy published safely, but source is locked/unremovable: {e}");
            journal.entries[idx].phase = JournalPhase::SourceLocked;
            journal.entries[idx].detail = Some(msg.clone());
            failed += 1;
            bytes_completed = bytes_completed.saturating_add(planned_size).min(bytes_total);
            locked_sources.push(MovedPair {
                from: from_str.clone(),
                to: to_str.clone(),
            });
            errors.push(format!("{from_str}: {msg}"));
            if let Err(je) = persist_journal(journal_dir, &journal) {
                recovery_needed = true;
                errors.push(format!(
                    "journal write failed after SourceLocked for {to_str} (recovery needed): {je}"
                ));
                break;
            }
            continue;
        }

        journal.entries[idx].phase = JournalPhase::Completed;
        moved += 1;
        bytes_completed = bytes_completed.saturating_add(planned_size).min(bytes_total);
        moved_pairs.push(MovedPair {
            from: from_str,
            to: to_str.clone(),
        });
        if let Some(p) = src_unc.parent() {
            candidate_src_dirs.insert(p.to_path_buf());
        }
        if let Err(je) = persist_journal(journal_dir, &journal) {
            recovery_needed = true;
            errors.push(format!(
                "journal write failed after completing {to_str} (recovery needed): {je}"
            ));
            break;
        }

        on_progress(MoveProgress {
            phase: "moving".into(),
            operation_id: Some(op_id.clone()),
            current: processed_ready,
            total: total_ready,
            moved,
            skipped,
            failed,
            bytes_done: bytes_completed,
            bytes_total,
            current_file: Some(file_label),
            message: format!("Moved {moved}/{total_ready} files"),
        });
    }

    // Prune empty source directories deepest-first (only if writable & actually empty).
    if !candidate_src_dirs.is_empty() {
        on_progress(MoveProgress {
            phase: "pruning".into(),
            operation_id: Some(op_id.clone()),
            current: processed_ready,
            total: total_ready,
            moved,
            skipped,
            failed,
            bytes_done: bytes_completed,
            bytes_total,
            current_file: None,
            message: "Cleaning up empty source folders…".into(),
        });
    }
    let mut dirs_vec: Vec<PathBuf> = candidate_src_dirs.into_iter().collect();
    dirs_vec.sort_by(|a, b| b.components().count().cmp(&a.components().count()));
    let mut pruned_dirs = 0usize;
    for dir in dirs_vec {
        let disp = paths::display_path(&dir.to_string_lossy());
        if paths::assert_writable(&disp).is_err() {
            continue;
        }
        if fs::remove_dir(&dir).is_ok() {
            pruned_dirs += 1;
        }
    }

    // Emit exactly one terminal progress event AFTER final journal persistence & pruning.
    let (terminal_phase, terminal_msg) = if recovery_needed {
        (
            "error",
            format!(
                "Stopped due to journal error after moving {moved} file{} (recovery needed)",
                if moved == 1 { "" } else { "s" }
            ),
        )
    } else if cancelled {
        (
            "cancelled",
            format!(
                "Cancelled after moving {moved} file{} ({skipped} skipped, {failed} failed)",
                if moved == 1 { "" } else { "s" }
            ),
        )
    } else {
        (
            "done",
            format!(
                "Moved {moved} file{} ({skipped} skipped, {failed} failed)",
                if moved == 1 { "" } else { "s" }
            ),
        )
    };

    on_progress(MoveProgress {
        phase: terminal_phase.into(),
        operation_id: Some(op_id.clone()),
        current: processed_ready,
        total: total_ready,
        moved,
        skipped,
        failed,
        bytes_done: bytes_completed,
        bytes_total,
        current_file: None,
        message: terminal_msg,
    });

    Ok(MoveExecuteResult {
        undo_available: !paths::is_read_only_root(ingest_root) && moved > 0,
        operation_id: op_id,
        moved,
        skipped,
        failed,
        pruned_dirs,
        moved_pairs,
        locked_sources,
        errors,
        cancelled,
        recovery_needed,
    })
}

/// Reverses a previous move operation strictly by its server-issued `operation_id`.
/// Verifies recorded `blake3` + byte length before restoring each file and prunes only
/// verified operation-created directories.
pub fn undo_move_by_id_with_progress<F>(
    operation_id: &str,
    on_progress: F,
) -> Result<MoveExecuteResult, String>
where
    F: FnMut(MoveProgress),
{
    let journal_dir = paths::move_journals_dir();
    undo_move_by_id_with_journal_dir_progress(operation_id, &journal_dir, on_progress)
}

#[cfg(test)]
pub fn undo_move_by_id_with_journal_dir(
    operation_id: &str,
    journal_dir: &Path,
) -> Result<MoveExecuteResult, String> {
    undo_move_by_id_with_journal_dir_progress(operation_id, journal_dir, |_| {})
}

pub fn undo_move_by_id_with_journal_dir_progress<F>(
    operation_id: &str,
    journal_dir: &Path,
    mut on_progress: F,
) -> Result<MoveExecuteResult, String>
where
    F: FnMut(MoveProgress),
{
    let mut journal = load_journal(journal_dir, operation_id)?;
    let op_short = &journal.operation_id[..8.min(journal.operation_id.len())];

    let total_undo = journal
        .entries
        .iter()
        .filter(|e| e.phase == JournalPhase::Completed)
        .count();
    let bytes_total: u64 = journal
        .entries
        .iter()
        .filter(|e| e.phase == JournalPhase::Completed)
        .map(|e| e.size_bytes)
        .sum();

    let mut moved = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut processed = 0usize;
    let mut bytes_completed = 0u64;
    let mut moved_pairs = Vec::new();
    let mut locked_sources = Vec::new();
    let mut errors = Vec::new();

    for idx in (0..journal.entries.len()).rev() {
        if journal.entries[idx].phase != JournalPhase::Completed {
            continue;
        }
        processed += 1;
        let from_str = journal.entries[idx].from.clone();
        let to_str = journal.entries[idx].to.clone();
        let expected_len = journal.entries[idx].size_bytes;
        let expected_hash = journal.entries[idx].blake3.clone();
        let file_label = short_file_label(&to_str);

        on_progress(MoveProgress {
            phase: "undoing".into(),
            operation_id: Some(journal.operation_id.clone()),
            current: processed,
            total: total_undo,
            moved,
            skipped,
            failed,
            bytes_done: bytes_completed,
            bytes_total,
            current_file: Some(file_label.clone()),
            message: format!("Restoring {processed}/{total_undo}: {file_label}"),
        });

        // Both original source and moved destination MUST be writable (never touch read-only archives).
        if let Err(e) = paths::assert_writable(&from_str) {
            skipped += 1;
            bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
            errors.push(format!("{from_str}: {e}"));
            continue;
        }
        if let Err(e) = paths::assert_writable(&to_str) {
            skipped += 1;
            bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
            errors.push(format!("{to_str}: {e}"));
            continue;
        }
        if !paths::is_inside_root(&to_str, &journal.ingest_root) {
            skipped += 1;
            bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
            errors.push(format!("{to_str}: outside recorded ingestion root"));
            continue;
        }

        let from_unc = paths::to_unc_path(&from_str);
        let to_unc = paths::to_unc_path(&to_str);

        if !to_unc.exists() {
            skipped += 1;
            bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
            errors.push(format!("{to_str}: file no longer exists"));
            continue;
        }
        if from_unc.exists() {
            skipped += 1;
            bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
            errors.push(format!("{from_str}: original path already occupied"));
            continue;
        }

        // Verify recorded file identity (blake3 + size) before moving or deleting anything.
        match hash_file(&to_unc) {
            Ok((actual_len, actual_hash)) => {
                if actual_len != expected_len
                    || expected_hash.as_deref() != Some(actual_hash.as_str())
                {
                    skipped += 1;
                    bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
                    errors.push(format!(
                        "{to_str}: file content changed since move (refusing to undo)"
                    ));
                    continue;
                }
            }
            Err(e) => {
                failed += 1;
                bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
                errors.push(format!("verify {to_str}: {e}"));
                continue;
            }
        }

        if let Some(parent) = from_unc.parent() {
            let p_disp = paths::display_path(&parent.to_string_lossy());
            if let Err(e) = paths::assert_writable(&p_disp) {
                skipped += 1;
                bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
                errors.push(format!("{from_str}: {e}"));
                continue;
            }
            if let Err(e) = fs::create_dir_all(parent) {
                failed += 1;
                bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
                errors.push(format!("mkdir {from_str}: {e}"));
                continue;
            }
        }

        if let Err(e) = stage_verify_and_publish_with_progress(
            &to_unc,
            &from_unc,
            op_short,
            idx,
            None,
            |copied_in_file| {
                on_progress(MoveProgress {
                    phase: "undoing".into(),
                    operation_id: Some(journal.operation_id.clone()),
                    current: processed,
                    total: total_undo,
                    moved,
                    skipped,
                    failed,
                    bytes_done: bytes_completed.saturating_add(copied_in_file).min(bytes_total),
                    bytes_total,
                    current_file: Some(file_label.clone()),
                    message: format!("Restoring {processed}/{total_undo}: {file_label}"),
                });
            },
        ) {
            failed += 1;
            bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
            errors.push(format!("restore {from_str}: {e}"));
            continue;
        }

        if let Err(e) = fs::remove_file(&to_unc) {
            failed += 1;
            bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
            locked_sources.push(MovedPair {
                from: to_str.clone(),
                to: from_str.clone(),
            });
            errors.push(format!("remove {to_str}: {e}"));
            continue;
        }

        journal.entries[idx].phase = JournalPhase::Undone;
        let _ = persist_journal(journal_dir, &journal);
        moved += 1;
        bytes_completed = bytes_completed.saturating_add(expected_len).min(bytes_total);
        moved_pairs.push(MovedPair {
            from: to_str,
            to: from_str,
        });
    }

    // Prune ONLY verified directories created by this operation (deepest-first).
    let mut owned_dirs: Vec<PathBuf> = journal
        .created_dirs
        .iter()
        .map(|d| paths::to_unc_path(d))
        .collect();
    owned_dirs.sort_by(|a, b| b.components().count().cmp(&a.components().count()));
    let mut pruned_dirs = 0usize;
    for dir in owned_dirs {
        let disp = paths::display_path(&dir.to_string_lossy());
        if paths::assert_writable(&disp).is_err()
            || !paths::is_inside_root(&disp, &journal.ingest_root)
        {
            continue;
        }
        if fs::remove_dir(&dir).is_ok() {
            pruned_dirs += 1;
        }
    }

    on_progress(MoveProgress {
        phase: "done".into(),
        operation_id: Some(journal.operation_id.clone()),
        current: total_undo,
        total: total_undo,
        moved,
        skipped,
        failed,
        bytes_done: bytes_total,
        bytes_total,
        current_file: None,
        message: format!("Restored {moved} file{}", if moved == 1 { "" } else { "s" }),
    });

    Ok(MoveExecuteResult {
        undo_available: false,
        operation_id: journal.operation_id,
        moved,
        skipped,
        failed,
        pruned_dirs,
        moved_pairs,
        locked_sources,
        errors,
        cancelled: false,
        recovery_needed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("music_deck_{label}_{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn template_renders_clean_paths_and_sanitizes() {
        let m = TrackMeta {
            artist: "2814".into(),
            album_artist: "2814".into(),
            track_artist: "2814".into(),
            album: "Rain: Temple?".into(),
            title: "Recovery".into(),
            year: "".into(),
            genre: "Ambient".into(),
            track_num: "01".into(),
            disc: "".into(),
            filename: "01 Recovery".into(),
            ext: "flac".into(),
            ..TrackMeta::default()
        };
        let segs = render_template(DEFAULT_MOVE_TEMPLATE, &m);
        assert_eq!(segs, vec!["2814", "Rain_ Temple_", "01 - Recovery.flac"]);

        let segs_year = render_template("{artist}/[{year}] {album}/{track_num} - {title}", &m);
        assert_eq!(segs_year, vec!["2814", "Rain_ Temple_", "01 - Recovery.flac"]);

        // NTFS 255 UTF-16 code-unit component limit & Windows reserved device names.
        let zalgo = format!("A{}", "\u{0301}".repeat(300));
        let sanitized = sanitize_segment(&zalgo);
        assert!(sanitized.encode_utf16().count() <= 180);
        assert_eq!(sanitize_segment("CON"), "CON_");
        assert_eq!(sanitize_segment("nul."), "nul_");
    }

    #[test]
    fn failsafe_move_journals_verifies_and_undoes_by_operation_id() {
        let root = test_root("move_journal");
        let src_dir = root.join("Soulseek").join("NewAlbum");
        let ingest_dir = root.join("Ingest");
        let journal_dir = root.join("Journals");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();

        let src_audio = src_dir.join("01 Intro.flac");
        let src_cover = src_dir.join("cover.jpg");
        fs::write(&src_audio, b"fake-flac-bytes-12345").unwrap();
        fs::write(&src_cover, b"fake-jpg").unwrap();

        let preview = preview_move(
            &[src_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
        )
        .unwrap();
        assert_eq!(preview.ready_count, 2);
        assert_eq!(preview.conflict_count, 0);

        let res = execute_move_with_journal_dir(
            &[src_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
            &journal_dir,
        )
        .unwrap();
        assert_eq!(res.moved, 2);
        assert_eq!(res.failed, 0);
        assert_eq!(res.pruned_dirs, 1);
        assert_eq!(res.moved_pairs.len(), 2);
        assert!(res.locked_sources.is_empty());
        assert!(!src_audio.exists());
        assert!(!src_dir.exists());

        // Undo strictly by operation_id restores both files and prunes created dirs.
        let undone = undo_move_by_id_with_journal_dir(&res.operation_id, &journal_dir).unwrap();
        assert_eq!(undone.moved, 2);
        assert_eq!(undone.failed, 0);
        assert!(undone.pruned_dirs >= 1);
        assert!(src_audio.exists());
        assert!(src_cover.exists());
        assert_eq!(fs::read(&src_audio).unwrap(), b"fake-flac-bytes-12345");

        // Second undo on the same operation_id is a safe no-op.
        let undone_again = undo_move_by_id_with_journal_dir(&res.operation_id, &journal_dir).unwrap();
        assert_eq!(undone_again.moved, 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn companions_stay_put_when_a_folder_splits_across_album_folders() {
        let root = test_root("companion_split");
        let src = root.join("Mixed");
        let ingest_dir = root.join("Ingest");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();
        fs::write(src.join("01 Alpha.wav"), b"one").unwrap();
        fs::write(src.join("02 Beta.wav"), b"two").unwrap();
        fs::write(src.join("album.cue"), "FILE \"01 Alpha.wav\" WAVE\n").unwrap();
        fs::write(src.join("cover.jpg"), b"jpg").unwrap();
        let prev = preview_move_with_catalog(
            &[src.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            "{title}/{filename}",
            None,
            &[],
        )
        .unwrap();
        let audio_dirs: HashSet<_> = prev
            .items
            .iter()
            .filter(|i| !i.is_companion)
            .map(|i| Path::new(&i.destination).parent().unwrap().to_path_buf())
            .collect();
        assert_eq!(audio_dirs.len(), 2, "fixture must split: {:?}", prev.items);
        let comps: Vec<_> = prev.items.iter().filter(|i| i.is_companion).collect();
        assert_eq!(comps.len(), 2);
        assert!(comps.iter().all(|c| c.status == "blocked"), "{comps:?}");
        assert!(comps[0].reason.as_deref().unwrap().contains("left in place"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn whole_folder_file_selection_carries_companions_and_preserves_cue_names() {
        let root = test_root("companion_promotion");
        let incoming = root.join("Incoming");
        let album = incoming.join("Cue Album");
        let ingest_dir = root.join("Ingest");
        let journal_dir = root.join("Journals");
        fs::create_dir_all(&album).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();

        let a1 = album.join("01 - Cue Song 1.wav");
        let a2 = album.join("02 - Cue Song 2.wav");
        fs::write(&a1, b"fake-wav-one").unwrap();
        fs::write(&a2, b"fake-wav-two").unwrap();
        fs::write(
            album.join("album.cue"),
            "FILE \"01 - Cue Song 1.wav\" WAVE\n  TRACK 01 AUDIO\nFILE \"02 - Cue Song 2.wav\" WAVE\n  TRACK 02 AUDIO\n",
        )
        .unwrap();
        fs::write(album.join("cover.jpg"), b"fake-jpg").unwrap();
        fs::write(album.join("rip.log"), b"fake-log").unwrap();
        // A loose download sitting in the Incoming root must never be swept along.
        fs::write(incoming.join("loose.mp3"), b"fake-mp3").unwrap();
        fs::write(incoming.join("readme.txt"), b"unrelated").unwrap();

        let ingest = ingest_dir.to_string_lossy().to_string();
        let roots = vec![incoming.to_string_lossy().to_string()];

        // Partial selection stays file-only.
        let partial = preview_move_with_catalog(
            &[a1.to_string_lossy().to_string()],
            &ingest,
            DEFAULT_MOVE_TEMPLATE,
            None,
            &roots,
        )
        .unwrap();
        assert!(partial.items.iter().all(|i| !i.is_companion));

        // Loose files in an excluded Incoming root do not donate companions.
        let loose = preview_move_with_catalog(
            &[incoming.join("loose.mp3").to_string_lossy().to_string()],
            &ingest,
            DEFAULT_MOVE_TEMPLATE,
            None,
            &roots,
        )
        .unwrap();
        assert!(loose.items.iter().all(|i| !i.is_companion));

        // Every audio file selected individually -> companions follow, CUE names preserved.
        let sources = vec![a1.to_string_lossy().to_string(), a2.to_string_lossy().to_string()];
        let preview =
            preview_move_with_catalog(&sources, &ingest, DEFAULT_MOVE_TEMPLATE, None, &roots)
                .unwrap();
        let companions: Vec<_> = preview.items.iter().filter(|i| i.is_companion).collect();
        assert_eq!(companions.len(), 3, "cue + cover + log expected: {:?}", preview.items);
        for audio in preview.items.iter().filter(|i| !i.is_companion) {
            assert_eq!(audio.reason.as_deref(), Some("CUE-linked filename preserved"));
            assert!(audio.destination.ends_with(".wav"));
            assert!(audio.destination.contains("Cue Song"), "got {}", audio.destination);
        }
        assert_eq!(preview.ready_count, 5);

        let pairs: Vec<ApprovedMovePair> = preview
            .items
            .iter()
            .filter(|i| i.status == "ready")
            .map(|i| ApprovedMovePair {
                source: i.source.clone(),
                destination: i.destination.clone(),
                is_companion: i.is_companion,
                expected_size_bytes: Some(i.size_bytes),
            })
            .collect();
        let res = execute_approved_move_with_journal_dir_progress(
            &pairs,
            &ingest,
            &journal_dir,
            uuid::Uuid::new_v4().to_string(),
            None,
            |_| {},
        )
        .unwrap();
        assert_eq!(res.moved, 5);
        assert!(!album.exists(), "emptied download folder must be pruned");
        assert!(incoming.join("readme.txt").exists());

        let undone = undo_move_by_id_with_journal_dir(&res.operation_id, &journal_dir).unwrap();
        assert_eq!(undone.moved, 5);
        assert!(album.join("album.cue").exists());
        assert!(a1.exists() && a2.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn free_space_warning_respects_headroom_and_preview_reports_space() {
        let gib = 1024 * 1024 * 1024u64;
        assert_eq!(free_space_warning(gib, None), None, "unknown free space never warns");
        assert_eq!(free_space_warning(0, Some(0)), None);
        assert_eq!(free_space_warning(gib, Some(10 * gib)), None);
        let w = free_space_warning(5 * gib, Some(2 * gib)).unwrap();
        assert!(w.contains("5.0 GB") && w.contains("2.0 GB"), "{w}");
        // Fits exactly, but not with headroom.
        assert!(free_space_warning(gib, Some(gib + 1)).is_some());

        let root = test_root("free_space");
        let src = root.join("Src");
        let ingest = root.join("Ingest").join("NotYetCreated");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.flac"), vec![0u8; 4096]).unwrap();
        fs::write(src.join("b.flac"), vec![0u8; 1024]).unwrap();
        assert!(available_space(&ingest).is_some_and(|b| b > 0));
        let prev = preview_move(
            &[src.to_string_lossy().to_string()],
            &ingest.to_string_lossy(),
            "{filename}",
        )
        .unwrap();
        assert!(prev.free_bytes.is_some());
        assert!(prev.same_volume, "temp src and ingest share a volume");
        assert_eq!(prev.required_bytes, 4096, "same volume needs only the largest file");
        assert!(prev.items.iter().all(|i| i.same_volume));
        assert_eq!(prev.space_warning, None);
        // Mixed batch: one small cross-volume file must not make 50 GB of same-volume files count.
        let gb = 1u64 << 30;
        assert_eq!(required_move_bytes([(50 * gb, true), (10 << 20, false), (gb, true)].into_iter()), 50 * gb + (10 << 20));
        assert_eq!(required_move_bytes([(gb, false), (gb, false)].into_iter()), 2 * gb);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refuses_read_only_archive_as_destination_or_ancestor() {
        #[cfg(windows)]
        assert!(preview_move(&[], r"D:\Music", DEFAULT_MOVE_TEMPLATE).is_ok());
        #[cfg(not(windows))]
        assert!(preview_move(&[], r"D:\Music", DEFAULT_MOVE_TEMPLATE).is_err());
        assert!(preview_move(&[], r"D:\Music\Sub", DEFAULT_MOVE_TEMPLATE).is_err());
        assert!(preview_move(&[], r"D:\Music_Canonical", DEFAULT_MOVE_TEMPLATE).is_err());
        assert!(preview_move(&[], r"D:\", DEFAULT_MOVE_TEMPLATE).is_err());
    }

    #[test]
    fn publish_no_replace_never_overwrites_existing_target() {
        let root = test_root("no_overwrite");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let src = src_dir.join("track.flac");
        let dst = dst_dir.join("track.flac");
        fs::write(&src, b"new-content").unwrap();
        fs::write(&dst, b"existing-precious-content").unwrap();

        let err = stage_verify_and_publish(&src, &dst, "deadbeef", 0, None);
        assert!(err.is_err(), "publish_no_replace must fail when dst exists");
        assert_eq!(fs::read(&dst).unwrap(), b"existing-precious-content");
        assert_eq!(fs::read(&src).unwrap(), b"new-content");
        // Owned staging file must be cleaned up.
        assert!(!dst_dir.join(".music-deck-stage-deadbeef-0.tmp").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_refuses_tampered_file_identity_mismatch() {
        let root = test_root("undo_tamper");
        let src_dir = root.join("Soulseek").join("Album");
        let ingest_dir = root.join("Ingest");
        let journal_dir = root.join("Journals");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();

        let src_audio = src_dir.join("01 Track.flac");
        fs::write(&src_audio, b"original-bytes-abc").unwrap();

        let res = execute_move_with_journal_dir(
            &[src_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
            &journal_dir,
        )
        .unwrap();
        assert_eq!(res.moved, 1);

        // Mutate the moved file on disk — undo must detect blake3 mismatch and skip it.
        let moved_to = paths::to_unc_path(&res.moved_pairs[0].to);
        fs::write(&moved_to, b"tampered-bytes-xyz").unwrap();

        let undone = undo_move_by_id_with_journal_dir(&res.operation_id, &journal_dir).unwrap();
        assert_eq!(undone.moved, 0);
        assert_eq!(undone.skipped, 1);
        assert!(moved_to.exists());
        assert!(!src_audio.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unicode_cjk_emoji_and_long_paths_move_and_undo() {
        let root = test_root("unicode_long");
        let src_dir = root.join("ダウンロード_🎵").join("東京_Album");
        let ingest_dir = root.join("Ingest_音楽").join(&"a".repeat(80)).join(&"b".repeat(80));
        let journal_dir = root.join("Journals");
        fs::create_dir_all(paths::to_unc_path(&src_dir.to_string_lossy())).unwrap();
        fs::create_dir_all(paths::to_unc_path(&ingest_dir.to_string_lossy())).unwrap();

        let src_audio = src_dir.join("01 夜明け_🌅.flac");
        fs::write(paths::to_unc_path(&src_audio.to_string_lossy()), b"unicode-audio-bytes").unwrap();

        let res = execute_move_with_journal_dir(
            &[src_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            "{album}/{filename}",
            &journal_dir,
        )
        .unwrap();
        assert_eq!(res.moved, 1, "errors: {:?}", res.errors);
        assert_eq!(res.failed, 0);

        let undone = undo_move_by_id_with_journal_dir(&res.operation_id, &journal_dir).unwrap();
        assert_eq!(undone.moved, 1, "errors: {:?}", undone.errors);
        assert!(paths::to_unc_path(&src_audio.to_string_lossy()).exists());

        let _ = fs::remove_dir_all(paths::to_unc_path(&root.to_string_lossy()));
    }

    #[cfg(windows)]
    #[test]
    fn locked_source_publishes_and_journals_recoverable_state() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x0000_0001;

        let root = test_root("locked_src");
        let src_dir = root.join("Incoming").join("LockedAlbum");
        let ingest_dir = root.join("Ingest");
        let journal_dir = root.join("Journals");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();

        let src_audio = src_dir.join("01 Playing.flac");
        fs::write(&src_audio, b"currently-playing-bytes").unwrap();

        // Hold an open handle with FILE_SHARE_READ only (no FILE_SHARE_DELETE),
        // simulating an active audio decoder holding the source file open on Windows.
        let _lock = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&src_audio)
            .unwrap();

        let res = execute_move_with_journal_dir(
            &[src_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
            &journal_dir,
        )
        .unwrap();
        assert_eq!(res.moved, 0);
        assert_eq!(res.failed, 1);
        assert!(!res.undo_available, "locked-only move must not advertise undo");
        assert_eq!(res.locked_sources.len(), 1);
        // Both published copy and locked source must remain intact!
        assert!(src_audio.exists());
        assert!(paths::to_unc_path(&res.locked_sources[0].to).exists());

        let journal = load_journal(&journal_dir, &res.operation_id).unwrap();
        assert_eq!(journal.entries[0].phase, JournalPhase::SourceLocked);

        drop(_lock);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_and_undo_emit_progress_updates() {
        let root = test_root("move_progress");
        let src_dir = root.join("Incoming").join("Album");
        let ingest_dir = root.join("Ingest");
        let journal_dir = root.join("Journals");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();

        fs::write(src_dir.join("01 Track A.flac"), b"aaaa-12345").unwrap();
        fs::write(src_dir.join("02 Track B.flac"), b"bbbb-67890-extra").unwrap();

        let mut events = Vec::new();
        let res = execute_move_with_journal_dir_progress(
            &[src_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
            &journal_dir,
            |p| events.push(p),
        )
        .unwrap();
        assert_eq!(res.moved, 2);
        assert!(events.iter().any(|e| e.phase == "planning"));
        assert!(events.iter().any(|e| e.phase == "moving" && e.total == 2));
        let last = events.last().unwrap();
        assert_eq!(last.phase, "done");
        assert_eq!(last.moved, 2);
        assert_eq!(last.bytes_done, last.bytes_total);
        assert!(last.bytes_total > 0);

        let mut undo_events = Vec::new();
        let undone = undo_move_by_id_with_journal_dir_progress(
            &res.operation_id,
            &journal_dir,
            |p| undo_events.push(p),
        )
        .unwrap();
        assert_eq!(undone.moved, 2);
        assert!(undo_events.iter().any(|e| e.phase == "undoing" && e.total == 2));
        assert_eq!(undo_events.last().unwrap().phase, "done");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_before_first_moves_nothing_and_disables_undo() {
        let root = test_root("cancel_before_first");
        let src_dir = root.join("Incoming").join("Album");
        let ingest_dir = root.join("Ingest");
        let journal_dir = root.join("Journals");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();

        let src_a = src_dir.join("01 A.flac");
        let src_b = src_dir.join("02 B.flac");
        fs::write(&src_a, b"aaaa").unwrap();
        fs::write(&src_b, b"bbbb").unwrap();

        let preview = preview_move(
            &[src_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
        )
        .unwrap();
        let pairs: Vec<ApprovedMovePair> = preview
            .items
            .iter()
            .filter(|i| i.status == "ready")
            .map(|i| ApprovedMovePair {
                source: i.source.clone(),
                destination: i.destination.clone(),
                is_companion: i.is_companion,
                expected_size_bytes: Some(i.size_bytes),
            })
            .collect();

        let cancel = AtomicBool::new(true);
        let mut events = Vec::new();
        let res = execute_approved_move_with_journal_dir_progress(
            &pairs,
            &ingest_dir.to_string_lossy(),
            &journal_dir,
            uuid::Uuid::new_v4().to_string(),
            Some(&cancel),
            |p| events.push(p),
        )
        .unwrap();

        assert!(res.cancelled);
        assert!(!res.recovery_needed);
        assert_eq!(res.moved, 0);
        assert_eq!(res.skipped, 2);
        assert!(!res.undo_available);
        assert!(src_a.exists() && src_b.exists());
        assert_eq!(events.last().unwrap().phase, "cancelled");
        let terminal_count = events
            .iter()
            .filter(|e| matches!(e.phase.as_str(), "done" | "cancelled" | "error"))
            .count();
        assert_eq!(terminal_count, 1);

        let journal = load_journal(&journal_dir, &res.operation_id).unwrap();
        assert!(journal.entries.iter().all(|e| e.phase == JournalPhase::Skipped));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_mid_batch_preserves_partial_journal_and_allows_undo() {
        let root = test_root("cancel_mid_batch");
        let src_dir = root.join("Incoming").join("Album");
        let ingest_dir = root.join("Ingest");
        let journal_dir = root.join("Journals");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();

        let src_a = src_dir.join("01 A.flac");
        let src_b = src_dir.join("02 B.flac");
        fs::write(&src_a, b"track-one-bytes").unwrap();
        fs::write(&src_b, b"track-two-bytes").unwrap();

        let preview = preview_move(
            &[src_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
        )
        .unwrap();
        let pairs: Vec<ApprovedMovePair> = preview
            .items
            .iter()
            .filter(|i| i.status == "ready")
            .map(|i| ApprovedMovePair {
                source: i.source.clone(),
                destination: i.destination.clone(),
                is_companion: i.is_companion,
                expected_size_bytes: Some(i.size_bytes),
            })
            .collect();

        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let res = execute_approved_move_with_journal_dir_progress(
            &pairs,
            &ingest_dir.to_string_lossy(),
            &journal_dir,
            uuid::Uuid::new_v4().to_string(),
            Some(&cancel),
            |p| {
                if p.moved == 1 {
                    cancel.store(true, Ordering::SeqCst);
                }
                events.push(p);
            },
        )
        .unwrap();

        assert!(res.cancelled);
        assert!(!res.recovery_needed);
        assert_eq!(res.moved, 1);
        assert_eq!(res.skipped, 1);
        assert!(res.undo_available);
        assert!(!src_a.exists());
        assert!(src_b.exists());
        assert!(src_dir.exists(), "non-empty source dir must not be pruned");
        assert_eq!(events.last().unwrap().phase, "cancelled");

        let journal = load_journal(&journal_dir, &res.operation_id).unwrap();
        assert_eq!(journal.entries[0].phase, JournalPhase::Completed);
        assert_eq!(journal.entries[1].phase, JournalPhase::Skipped);

        // Undo must restore the 1 completed file cleanly without touching the untouched 2nd file.
        let undone = undo_move_by_id_with_journal_dir(&res.operation_id, &journal_dir).unwrap();
        assert_eq!(undone.moved, 1);
        assert!(src_a.exists());
        assert!(src_b.exists());
        assert_eq!(fs::read(&src_a).unwrap(), b"track-one-bytes");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn approved_pairs_ignore_unapproved_new_files_and_skip_stale_size() {
        let root = test_root("approved_parity");
        let src_dir = root.join("Incoming").join("Album");
        let ingest_dir = root.join("Ingest");
        let journal_dir = root.join("Journals");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();

        let src_a = src_dir.join("01 A.flac");
        let src_b = src_dir.join("02 B.flac");
        fs::write(&src_a, b"good-bytes").unwrap();
        fs::write(&src_b, b"stale-bytes").unwrap();

        let preview = preview_move(
            &[src_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
        )
        .unwrap();
        let pairs: Vec<ApprovedMovePair> = preview
            .items
            .iter()
            .filter(|i| i.status == "ready")
            .map(|i| ApprovedMovePair {
                source: i.source.clone(),
                destination: i.destination.clone(),
                is_companion: i.is_companion,
                expected_size_bytes: Some(i.size_bytes),
            })
            .collect();

        // After preview: a new unapproved file appears AND src_b changes size.
        let unapproved = src_dir.join("03 Surprise.flac");
        fs::write(&unapproved, b"not-approved").unwrap();
        fs::write(&src_b, b"mutated-longer-bytes-after-preview").unwrap();

        let res = execute_approved_move_with_journal_dir_progress(
            &pairs,
            &ingest_dir.to_string_lossy(),
            &journal_dir,
            uuid::Uuid::new_v4().to_string(),
            None,
            |_| {},
        )
        .unwrap();

        assert_eq!(res.moved, 1);
        assert_eq!(res.skipped, 1);
        assert!(!src_a.exists());
        assert!(src_b.exists(), "stale file whose size changed must be skipped");
        assert!(unapproved.exists(), "unapproved file added after preview must not be moved");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn journal_write_failure_after_publish_stops_and_flags_recovery_needed() {
        let root = test_root("journal_fail");
        let src_dir = root.join("Incoming").join("Album");
        let ingest_dir = root.join("Ingest");
        let journal_dir = root.join("Journals");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();

        let src_a = src_dir.join("01 A.flac");
        let src_b = src_dir.join("02 B.flac");
        fs::write(&src_a, b"first-bytes").unwrap();
        fs::write(&src_b, b"second-bytes").unwrap();

        let preview = preview_move(
            &[src_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
        )
        .unwrap();
        let pairs: Vec<ApprovedMovePair> = preview
            .items
            .iter()
            .filter(|i| i.status == "ready")
            .map(|i| ApprovedMovePair {
                source: i.source.clone(),
                destination: i.destination.clone(),
                is_companion: i.is_companion,
                expected_size_bytes: Some(i.size_bytes),
            })
            .collect();

        // Replace journal_dir with a regular file after the initial planning write so the
        // post-publish journal write fails deterministically.
        let mut broke_journal = false;
        let journal_dir_clone = journal_dir.clone();
        let mut events = Vec::new();
        let res = execute_approved_move_with_journal_dir_progress(
            &pairs,
            &ingest_dir.to_string_lossy(),
            &journal_dir,
            uuid::Uuid::new_v4().to_string(),
            None,
            |p| {
                if !broke_journal && p.phase == "moving" && p.current == 1 {
                    broke_journal = true;
                    let _ = fs::remove_dir_all(&journal_dir_clone);
                    let _ = fs::write(&journal_dir_clone, b"not-a-dir");
                }
                events.push(p);
            },
        )
        .unwrap();

        assert!(res.recovery_needed);
        assert_eq!(res.failed, 1);
        assert!(src_a.exists(), "source must remain intact when Published journal fails");
        assert!(src_b.exists(), "loop must halt before touching remaining files");
        assert_eq!(events.last().unwrap().phase, "error");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn catalog_advisory_distinguishes_duplicate_upgrade_m4a_ambiguity_and_duration() {
        let idx = CatalogDuplicateIndex::from_entries(vec![
            CatalogTrackEntry {
                path: r"D:\Music\Artist\Album\01 Track.mp3".into(),
                artist: "Artist".into(),
                album_artist: None,
                album: "Album".into(),
                title: "Track One".into(),
                codec: Some("mp3".into()),
                duration_ms: Some(180_000),
            },
            CatalogTrackEntry {
                path: r"D:\Music\Artist\Album\02 Track.flac".into(),
                artist: "Artist".into(),
                album_artist: None,
                album: "Album".into(),
                title: "Track Two".into(),
                codec: Some("flac".into()),
                duration_ms: Some(200_000),
            },
            CatalogTrackEntry {
                path: r"D:\Music\Artist\Album\03 Track.m4a".into(),
                artist: "Artist".into(),
                album_artist: None,
                album: "Album".into(),
                title: "Track Three".into(),
                codec: Some("m4a".into()),
                duration_ms: Some(210_000),
            },
            // Ambiguous: two different paths for same metadata.
            CatalogTrackEntry {
                path: r"D:\Music\Artist\Dup\01 Intro.flac".into(),
                artist: "Artist".into(),
                album_artist: None,
                album: "Dup".into(),
                title: "Intro".into(),
                codec: Some("flac".into()),
                duration_ms: Some(60_000),
            },
            CatalogTrackEntry {
                path: r"D:\Music\Artist\Dup Deluxe\01 Intro.flac".into(),
                artist: "Artist".into(),
                album_artist: None,
                album: "Dup".into(),
                title: "Intro".into(),
                codec: Some("flac".into()),
                duration_ms: Some(60_000),
            },
        ]);

        // Lossy MP3 -> FLAC is flagged as advisory upgrade.
        let up = idx
            .lookup_advisory("Artist", "Artist", "Album", "Track One", Some(181_500), "flac")
            .expect("should match MP3 -> FLAC upgrade");
        assert_eq!(up.0, "upgrade");

        // Same-quality FLAC -> FLAC is flagged as advisory duplicate.
        let dup = idx
            .lookup_advisory("Artist", "Artist", "Album", "Track Two", Some(200_000), "flac")
            .expect("should match FLAC duplicate");
        assert_eq!(dup.0, "duplicate");

        // .m4a container is ambiguous (could be ALAC) -> never blindly flagged as lossy->FLAC upgrade.
        let m4a = idx
            .lookup_advisory("Artist", "Artist", "Album", "Track Three", Some(210_000), "flac")
            .expect("should match .m4a entry");
        assert_eq!(m4a.0, "duplicate");

        // Duration mismatch (>4s) must NOT match.
        assert!(idx
            .lookup_advisory("Artist", "Artist", "Album", "Track One", Some(195_000), "flac")
            .is_none());

        // Ambiguous >1 distinct catalog entries must NOT match.
        assert!(idx
            .lookup_advisory("Artist", "Artist", "Dup", "Intro", Some(60_000), "flac")
            .is_none());
    }

    #[test]
    fn cue_same_folder_preserves_audio_filename_and_flags_unsupported_relative_cue() {
        let root = test_root("cue_preserve");
        let ok_dir = root.join("GoodCue");
        let bad_dir = root.join("BadCue");
        let ingest_dir = root.join("Ingest");
        fs::create_dir_all(&ok_dir).unwrap();
        fs::create_dir_all(&bad_dir).unwrap();
        fs::create_dir_all(&ingest_dir).unwrap();

        fs::write(ok_dir.join("AlbumImage.flac"), b"fake-image-flac").unwrap();
        fs::write(
            ok_dir.join("AlbumImage.cue"),
            "PERFORMER \"Test\"\nFILE \"AlbumImage.flac\" WAVE\n  TRACK 01 AUDIO\n",
        )
        .unwrap();

        fs::write(bad_dir.join("image.flac"), b"fake-bad-flac").unwrap();
        fs::write(
            bad_dir.join("bad.cue"),
            "FILE \"CD1\\image.flac\" WAVE\n  TRACK 01 AUDIO\n",
        )
        .unwrap();

        let prev_ok = preview_move(
            &[ok_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            "{artist}/{album}/{track_num} - {title}",
        )
        .unwrap();
        let audio_ok = prev_ok.items.iter().find(|i| !i.is_companion).unwrap();
        assert!(
            audio_ok.destination.ends_with("AlbumImage.flac"),
            "CUE-linked audio must preserve original filename, got {}",
            audio_ok.destination
        );
        assert_eq!(audio_ok.reason.as_deref(), Some("CUE-linked filename preserved"));

        let prev_bad = preview_move(
            &[bad_dir.to_string_lossy().to_string()],
            &ingest_dir.to_string_lossy(),
            "{artist}/{album}/{track_num} - {title}",
        )
        .unwrap();
        let cue_bad = prev_bad.items.iter().find(|i| i.is_companion).unwrap();
        assert!(
            cue_bad
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("relative or external path")),
            "unsupported CUE directive must surface warning, got {:?}",
            cue_bad.reason
        );

        let _ = fs::remove_dir_all(&root);
    }
}
