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

use lofty::file::TaggedFileExt;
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MovePreviewItem {
    pub source: String,
    pub destination: String,
    pub is_companion: bool,
    pub size_bytes: u64,
    /// `"ready"` | `"conflict"` | `"blocked"` | `"error"`
    pub status: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MovePreviewResult {
    pub destination_root: String,
    pub template: String,
    pub items: Vec<MovePreviewItem>,
    pub ready_count: usize,
    pub conflict_count: usize,
    pub blocked_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MovedPair {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    filename: String,
    ext: String,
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

pub fn sanitize_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim().trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "_".to_string()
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
        filename,
        ext,
    };

    let unc = paths::to_unc_path(&path.to_string_lossy());
    if let Ok(tagged) = Probe::open(&unc).and_then(|p| p.read()) {
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(t) = tag.title() {
                let s = t.trim();
                if !s.is_empty() {
                    m.title = s.to_string();
                }
            }
            if let Some(a) = tag.artist() {
                let s = a.trim();
                if !s.is_empty() {
                    m.track_artist = s.to_string();
                    m.artist = s.to_string();
                }
            }
            if let Some(aa) = tag.get_string(&lofty::tag::ItemKey::AlbumArtist) {
                let s = aa.trim();
                if !s.is_empty() {
                    m.album_artist = s.to_string();
                    m.artist = s.to_string();
                }
            }
            if let Some(al) = tag.album() {
                let s = al.trim();
                if !s.is_empty() {
                    m.album = s.to_string();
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
                if d > 1 {
                    m.disc = d.to_string();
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

fn collect_input_files(sources: &[String]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut audio = Vec::new();
    let mut companions = Vec::new();
    let mut seen = HashSet::new();

    for raw in sources {
        let unc = paths::to_unc_path(raw);
        if !unc.exists() {
            continue;
        }
        if unc.is_file() {
            let key = paths::display_path(&unc.to_string_lossy()).to_lowercase();
            if seen.insert(key) {
                if is_ext_in(&unc, AUDIO_EXTS) {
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
                let key = paths::display_path(&p.to_string_lossy()).to_lowercase();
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
    audio.sort();
    companions.sort();
    (audio, companions)
}

/// Computes a dry-run preview of moving `sources` into a validated `ingest_root` using `template`.
pub fn preview_move(
    sources: &[String],
    ingest_root: &str,
    template: &str,
) -> Result<MovePreviewResult, String> {
    let dest_root_unc = paths::validate_ingest_root(ingest_root)?;
    let dest_root_clean = paths::display_path(&dest_root_unc.to_string_lossy());
    let tpl = if template.trim().is_empty() {
        DEFAULT_MOVE_TEMPLATE.to_string()
    } else {
        template.trim().to_string()
    };

    let (audio_files, companion_files) = collect_input_files(sources);
    let mut items = Vec::new();
    let mut planned_dests: HashSet<String> = HashSet::new();
    let mut folder_dest_map: std::collections::HashMap<String, PathBuf> =
        std::collections::HashMap::new();

    for src in &audio_files {
        let src_disp = paths::display_path(&src.to_string_lossy());
        let size_bytes = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
        let meta = read_meta(src);
        let segs = render_template(&tpl, &meta);

        let mut dst = dest_root_unc.clone();
        for seg in &segs {
            dst.push(seg);
        }
        let dst_disp = paths::display_path(&dst.to_string_lossy());
        let dst_key = dst_disp.to_lowercase();

        if let Some(parent) = src.parent() {
            let pkey = paths::display_path(&parent.to_string_lossy()).to_lowercase();
            if let Some(dst_parent) = dst.parent() {
                folder_dest_map
                    .entry(pkey)
                    .or_insert_with(|| dst_parent.to_path_buf());
            }
        }

        let (status, reason) = if paths::assert_writable(&src_disp).is_err() {
            ("blocked".into(), Some("Source is inside a protected read-only archive".into()))
        } else if paths::assert_move_destination(&dst_disp, &dest_root_clean).is_err()
        {
            (
                "blocked".into(),
                Some("Destination resolves outside the approved ingestion folder".into()),
            )
        } else if dst.exists() {
            ("conflict".into(), Some("Target file already exists (will not overwrite)".into()))
        } else if !planned_dests.insert(dst_key) {
            ("conflict".into(), Some("Duplicate target path in this batch".into()))
        } else {
            ("ready".into(), None)
        };

        items.push(MovePreviewItem {
            source: src_disp,
            destination: dst_disp,
            is_companion: false,
            size_bytes,
            status,
            reason,
        });
    }

    for comp in &companion_files {
        let Some(parent) = comp.parent() else { continue };
        let pkey = paths::display_path(&parent.to_string_lossy()).to_lowercase();
        let Some(dst_dir) = folder_dest_map.get(&pkey) else { continue };
        let Some(fname) = comp.file_name().and_then(|n| n.to_str()) else { continue };

        let src_disp = paths::display_path(&comp.to_string_lossy());
        let size_bytes = fs::metadata(comp).map(|m| m.len()).unwrap_or(0);
        let dst = dst_dir.join(sanitize_segment(fname));
        let dst_disp = paths::display_path(&dst.to_string_lossy());
        let dst_key = dst_disp.to_lowercase();

        let (status, reason) = if paths::assert_writable(&src_disp).is_err() {
            ("blocked".into(), Some("Source is inside a protected read-only archive".into()))
        } else if paths::assert_move_destination(&dst_disp, &dest_root_clean).is_err()
        {
            (
                "blocked".into(),
                Some("Destination resolves outside the approved ingestion folder".into()),
            )
        } else if dst.exists() || !planned_dests.insert(dst_key) {
            ("conflict".into(), Some("Target companion file already exists".into()))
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
        });
    }

    let ready_count = items.iter().filter(|i| i.status == "ready").count();
    let conflict_count = items.iter().filter(|i| i.status == "conflict").count();
    let blocked_count = items.iter().filter(|i| i.status == "blocked").count();
    let total_bytes = items
        .iter()
        .filter(|i| i.status == "ready")
        .map(|i| i.size_bytes)
        .sum();

    Ok(MovePreviewResult {
        destination_root: dest_root_clean,
        template: tpl,
        items,
        ready_count,
        conflict_count,
        blocked_count,
        total_bytes,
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
fn stage_verify_and_publish(
    src_unc: &Path,
    dst_unc: &Path,
    op_short: &str,
    idx: usize,
    output_root: Option<&str>,
) -> Result<(u64, String), String> {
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

/// Executes a failsafe, journaled move into the validated `ingest_root`.
pub fn execute_move(
    sources: &[String],
    ingest_root: &str,
    template: &str,
) -> Result<MoveExecuteResult, String> {
    let journal_dir = paths::move_journals_dir();
    execute_move_with_journal_dir(sources, ingest_root, template, &journal_dir)
}

pub fn execute_move_with_journal_dir(
    sources: &[String],
    ingest_root: &str,
    template: &str,
    journal_dir: &Path,
) -> Result<MoveExecuteResult, String> {
    let preview = preview_move(sources, ingest_root, template)?;
    let dest_root_unc = paths::validate_ingest_root(ingest_root)?;
    let op_id = uuid::Uuid::new_v4().to_string();
    let op_short = &op_id[..8];

    let mut journal = MoveJournal {
        version: 1,
        operation_id: op_id.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
        ingest_root: preview.destination_root.clone(),
        created_dirs: Vec::new(),
        entries: preview
            .items
            .iter()
            .map(|it| JournalEntry {
                from: it.source.clone(),
                to: it.destination.clone(),
                is_companion: it.is_companion,
                size_bytes: it.size_bytes,
                blake3: None,
                phase: if it.status == "ready" {
                    JournalPhase::Planned
                } else {
                    JournalPhase::Skipped
                },
                detail: it.reason.clone(),
            })
            .collect(),
    };
    persist_journal(journal_dir, &journal)?;

    let mut moved = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut moved_pairs = Vec::new();
    let mut locked_sources = Vec::new();
    let mut errors = Vec::new();
    let mut candidate_src_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut owned_dst_dirs: BTreeSet<String> = BTreeSet::new();

    for idx in 0..journal.entries.len() {
        if journal.entries[idx].phase != JournalPhase::Planned {
            skipped += 1;
            continue;
        }
        let from_str = journal.entries[idx].from.clone();
        let to_str = journal.entries[idx].to.clone();

        // Re-verify BOTH source and destination boundaries at execution time.
        if let Err(e) = paths::assert_writable(&from_str) {
            journal.entries[idx].phase = JournalPhase::Skipped;
            journal.entries[idx].detail = Some(e.clone());
            skipped += 1;
            errors.push(format!("{from_str}: {e}"));
            let _ = persist_journal(journal_dir, &journal);
            continue;
        }
        if let Err(e) = paths::assert_move_destination(&to_str, &preview.destination_root) {
            journal.entries[idx].phase = JournalPhase::Skipped;
            journal.entries[idx].detail = Some(e.clone());
            skipped += 1;
            errors.push(format!("{to_str}: {e}"));
            let _ = persist_journal(journal_dir, &journal);
            continue;
        }
        if !paths::is_inside_root(&to_str, &preview.destination_root) {
            let msg = "destination escaped ingestion root".to_string();
            journal.entries[idx].phase = JournalPhase::Skipped;
            journal.entries[idx].detail = Some(msg.clone());
            skipped += 1;
            errors.push(format!("{to_str}: {msg}"));
            let _ = persist_journal(journal_dir, &journal);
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
                errors.push(format!("mkdir {to_str}: {e}"));
                let _ = persist_journal(journal_dir, &journal);
                continue;
            }
            journal.created_dirs = owned_dst_dirs.iter().cloned().collect();
        }

        let (verified_len, digest) = match stage_verify_and_publish(&src_unc, &dst_unc, op_short, idx, Some(ingest_root))
        {
            Ok(v) => v,
            Err(e) => {
                journal.entries[idx].phase = JournalPhase::Failed;
                journal.entries[idx].detail = Some(e.clone());
                failed += 1;
                errors.push(format!("{from_str}: {e}"));
                let _ = persist_journal(journal_dir, &journal);
                continue;
            }
        };

        // Journal Published durably BEFORE unlinking the source!
        journal.entries[idx].size_bytes = verified_len;
        journal.entries[idx].blake3 = Some(digest);
        journal.entries[idx].phase = JournalPhase::Published;
        journal.entries[idx].detail = None;
        if let Err(e) = persist_journal(journal_dir, &journal) {
            failed += 1;
            errors.push(format!("journal write failed after publish for {to_str}: {e}"));
            continue;
        }

        // Remove verified source. If locked, record explicit recoverable SourceLocked state.
        if let Err(e) = fs::remove_file(&src_unc) {
            let msg = format!("copy published safely, but source is locked/unremovable: {e}");
            journal.entries[idx].phase = JournalPhase::SourceLocked;
            journal.entries[idx].detail = Some(msg.clone());
            failed += 1;
            locked_sources.push(MovedPair {
                from: from_str.clone(),
                to: to_str.clone(),
            });
            errors.push(format!("{from_str}: {msg}"));
            let _ = persist_journal(journal_dir, &journal);
            continue;
        }

        journal.entries[idx].phase = JournalPhase::Completed;
        let _ = persist_journal(journal_dir, &journal);

        moved += 1;
        moved_pairs.push(MovedPair {
            from: from_str,
            to: to_str,
        });
        if let Some(p) = src_unc.parent() {
            candidate_src_dirs.insert(p.to_path_buf());
        }
    }

    // Prune empty source directories deepest-first (only if writable & actually empty).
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

    Ok(MoveExecuteResult {
        undo_available: !paths::is_read_only_root(ingest_root),
        operation_id: op_id,
        moved,
        skipped,
        failed,
        pruned_dirs,
        moved_pairs,
        locked_sources,
        errors,
    })
}

/// Reverses a previous `execute_move` operation strictly by its server-issued `operation_id`.
/// Verifies recorded `blake3` + byte length before restoring each file and prunes only
/// verified operation-created directories.
pub fn undo_move_by_id(operation_id: &str) -> Result<MoveExecuteResult, String> {
    let journal_dir = paths::move_journals_dir();
    undo_move_by_id_with_journal_dir(operation_id, &journal_dir)
}

pub fn undo_move_by_id_with_journal_dir(
    operation_id: &str,
    journal_dir: &Path,
) -> Result<MoveExecuteResult, String> {
    let mut journal = load_journal(journal_dir, operation_id)?;
    let op_short = &journal.operation_id[..8.min(journal.operation_id.len())];

    let mut moved = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut moved_pairs = Vec::new();
    let mut locked_sources = Vec::new();
    let mut errors = Vec::new();

    for idx in (0..journal.entries.len()).rev() {
        if journal.entries[idx].phase != JournalPhase::Completed {
            continue;
        }
        let from_str = journal.entries[idx].from.clone();
        let to_str = journal.entries[idx].to.clone();
        let expected_len = journal.entries[idx].size_bytes;
        let expected_hash = journal.entries[idx].blake3.clone();

        // Both original source and moved destination MUST be writable (never touch read-only archives).
        if let Err(e) = paths::assert_writable(&from_str) {
            skipped += 1;
            errors.push(format!("{from_str}: {e}"));
            continue;
        }
        if let Err(e) = paths::assert_writable(&to_str) {
            skipped += 1;
            errors.push(format!("{to_str}: {e}"));
            continue;
        }
        if !paths::is_inside_root(&to_str, &journal.ingest_root) {
            skipped += 1;
            errors.push(format!("{to_str}: outside recorded ingestion root"));
            continue;
        }

        let from_unc = paths::to_unc_path(&from_str);
        let to_unc = paths::to_unc_path(&to_str);

        if !to_unc.exists() {
            skipped += 1;
            errors.push(format!("{to_str}: file no longer exists"));
            continue;
        }
        if from_unc.exists() {
            skipped += 1;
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
                    errors.push(format!(
                        "{to_str}: file content changed since move (refusing to undo)"
                    ));
                    continue;
                }
            }
            Err(e) => {
                failed += 1;
                errors.push(format!("verify {to_str}: {e}"));
                continue;
            }
        }

        if let Some(parent) = from_unc.parent() {
            let p_disp = paths::display_path(&parent.to_string_lossy());
            if let Err(e) = paths::assert_writable(&p_disp) {
                skipped += 1;
                errors.push(format!("{from_str}: {e}"));
                continue;
            }
            if let Err(e) = fs::create_dir_all(parent) {
                failed += 1;
                errors.push(format!("mkdir {from_str}: {e}"));
                continue;
            }
        }

        if let Err(e) = stage_verify_and_publish(&to_unc, &from_unc, op_short, idx, None) {
            failed += 1;
            errors.push(format!("restore {from_str}: {e}"));
            continue;
        }

        if let Err(e) = fs::remove_file(&to_unc) {
            failed += 1;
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
        };
        let segs = render_template(DEFAULT_MOVE_TEMPLATE, &m);
        assert_eq!(segs, vec!["2814", "Rain_ Temple_", "01 - Recovery.flac"]);

        let segs_year = render_template("{artist}/[{year}] {album}/{track_num} - {title}", &m);
        assert_eq!(segs_year, vec!["2814", "Rain_ Temple_", "01 - Recovery.flac"]);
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
        assert_eq!(res.locked_sources.len(), 1);
        // Both published copy and locked source must remain intact!
        assert!(src_audio.exists());
        assert!(paths::to_unc_path(&res.locked_sources[0].to).exists());

        let journal = load_journal(&journal_dir, &res.operation_id).unwrap();
        assert_eq!(journal.entries[0].phase, JournalPhase::SourceLocked);

        drop(_lock);
        let _ = fs::remove_dir_all(&root);
    }
}
