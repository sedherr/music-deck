//! Failsafe "Move Files to Library" engine (foobar2000 File Operations style).
//!
//! Safety invariants:
//! 1. Sources MUST pass `paths::assert_writable(&src)` — existing files inside `D:\Music`,
//!    `D:\Music_Canonical`, or any configured library root are strictly blocked as sources.
//! 2. Destinations are never overwritten (`if dst.exists() => conflict / skip`).
//! 3. All `D:\` and long paths pass through `paths::to_unc_path(...)` (`\\?\`).
//! 4. Cross-drive safe move: copy -> verify exact byte length -> remove source -> prune empty dirs.

use std::collections::{BTreeSet, HashSet};
use std::fs;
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
    pub moved: usize,
    pub skipped: usize,
    pub failed: usize,
    pub pruned_dirs: usize,
    pub moved_pairs: Vec<MovedPair>,
    pub errors: Vec<String>,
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

        // Clean empty bracketed placeholders like `[] ` when year is missing.
        s = s.replace("[]", "").replace("()", "");
        // Clean dangling leading/trailing separators like ` - Title` when track_num is empty.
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

/// Computes a dry-run preview of moving `sources` into `destination_root` using `template`.
pub fn preview_move(
    sources: &[String],
    destination_root: &str,
    template: &str,
) -> Result<MovePreviewResult, String> {
    let dest_root_clean = paths::display_path(destination_root);
    if dest_root_clean.trim().is_empty() {
        return Err("Destination library folder is empty".into());
    }
    let dest_root_unc = paths::to_unc_path(&dest_root_clean);
    let tpl = if template.trim().is_empty() {
        DEFAULT_MOVE_TEMPLATE.to_string()
    } else {
        template.trim().to_string()
    };

    let (audio_files, companion_files) = collect_input_files(sources);
    let mut items = Vec::new();
    let mut planned_dests: HashSet<String> = HashSet::new();
    let mut folder_dest_map: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();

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
                folder_dest_map.entry(pkey).or_insert_with(|| dst_parent.to_path_buf());
            }
        }

        let (status, reason) = if paths::assert_writable(&src_disp).is_err() {
            ("blocked".into(), Some("Source is already inside a protected library root".into()))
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

    // Attach companion files (covers, .cue, .log, .lrc) to the destination album folder
    // of the audio files that shared the same source folder.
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
            ("blocked".into(), Some("Source is inside a protected library root".into()))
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
    let total_bytes = items.iter().filter(|i| i.status == "ready").map(|i| i.size_bytes).sum();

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

/// Executes a failsafe move for all `"ready"` items:
/// copy -> verify exact byte length -> remove source -> prune empty source folders.
pub fn execute_move(
    sources: &[String],
    destination_root: &str,
    template: &str,
) -> Result<MoveExecuteResult, String> {
    let preview = preview_move(sources, destination_root, template)?;
    let mut moved = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut moved_pairs = Vec::new();
    let mut errors = Vec::new();
    let mut candidate_dirs: BTreeSet<PathBuf> = BTreeSet::new();

    for item in &preview.items {
        if item.status != "ready" {
            skipped += 1;
            continue;
        }
        // Double-check source writability (enforces read-only media archive invariant).
        if let Err(e) = paths::assert_writable(&item.source) {
            skipped += 1;
            errors.push(format!("{}: {e}", item.source));
            continue;
        }
        let src_unc = paths::to_unc_path(&item.source);
        let dst_unc = paths::to_unc_path(&item.destination);

        if dst_unc.exists() {
            skipped += 1;
            errors.push(format!("{}: destination already exists", item.destination));
            continue;
        }
        if let Some(parent) = dst_unc.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                failed += 1;
                errors.push(format!("mkdir {}: {e}", item.destination));
                continue;
            }
        }

        let src_len = match fs::metadata(&src_unc) {
            Ok(m) => m.len(),
            Err(e) => {
                failed += 1;
                errors.push(format!("stat {}: {e}", item.source));
                continue;
            }
        };

        // Failsafe copy + byte-size verify before removing source.
        match fs::copy(&src_unc, &dst_unc) {
            Ok(copied) if copied == src_len => {
                let dst_len = fs::metadata(&dst_unc).map(|m| m.len()).unwrap_or(0);
                if dst_len != src_len {
                    failed += 1;
                    errors.push(format!(
                        "{}: byte-length mismatch after copy ({dst_len} != {src_len})",
                        item.source
                    ));
                    continue;
                }
                if let Err(e) = fs::remove_file(&src_unc) {
                    failed += 1;
                    errors.push(format!("remove source {}: {e}", item.source));
                    continue;
                }
                moved += 1;
                moved_pairs.push(MovedPair {
                    from: item.source.clone(),
                    to: item.destination.clone(),
                });
                if let Some(p) = src_unc.parent() {
                    candidate_dirs.insert(p.to_path_buf());
                }
            }
            Ok(copied) => {
                failed += 1;
                errors.push(format!(
                    "{}: incomplete copy ({copied} != {src_len})",
                    item.source
                ));
            }
            Err(e) => {
                failed += 1;
                errors.push(format!("copy {}: {e}", item.source));
            }
        }
    }

    // Prune empty source directories deepest-first (only if writable & actually empty).
    let mut dirs_vec: Vec<PathBuf> = candidate_dirs.into_iter().collect();
    dirs_vec.sort_by(|a, b| b.components().count().cmp(&a.components().count()));
    let mut pruned_dirs = 0usize;
    for dir in dirs_vec {
        let disp = paths::display_path(&dir.to_string_lossy());
        if paths::assert_writable(&disp).is_err() {
            continue;
        }
        // `fs::remove_dir` only succeeds if the directory is completely empty.
        if fs::remove_dir(&dir).is_ok() {
            pruned_dirs += 1;
        }
    }

    Ok(MoveExecuteResult {
        moved,
        skipped,
        failed,
        pruned_dirs,
        moved_pairs,
        errors,
    })
}

/// Reverses a previous `execute_move` batch by moving each file back from `to` -> `from`
/// with copy + byte-size verify + delete, and pruning empty destination folders created by the move.
pub fn undo_move(pairs: &[MovedPair]) -> Result<MoveExecuteResult, String> {
    let mut moved = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut moved_pairs = Vec::new();
    let mut errors = Vec::new();
    let mut candidate_dirs: BTreeSet<PathBuf> = BTreeSet::new();

    for pair in pairs {
        // Original source must still be outside protected library roots.
        if let Err(e) = paths::assert_writable(&pair.from) {
            skipped += 1;
            errors.push(format!("{}: {e}", pair.from));
            continue;
        }
        let from_unc = paths::to_unc_path(&pair.from);
        let to_unc = paths::to_unc_path(&pair.to);
        if !to_unc.exists() {
            skipped += 1;
            errors.push(format!("{}: file no longer exists", pair.to));
            continue;
        }
        if from_unc.exists() {
            skipped += 1;
            errors.push(format!("{}: original path already occupied", pair.from));
            continue;
        }
        if let Some(parent) = from_unc.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                failed += 1;
                errors.push(format!("mkdir {}: {e}", pair.from));
                continue;
            }
        }
        let to_len = match fs::metadata(&to_unc) {
            Ok(m) => m.len(),
            Err(e) => {
                failed += 1;
                errors.push(format!("stat {}: {e}", pair.to));
                continue;
            }
        };
        match fs::copy(&to_unc, &from_unc) {
            Ok(copied) if copied == to_len => {
                let from_len = fs::metadata(&from_unc).map(|m| m.len()).unwrap_or(0);
                if from_len != to_len {
                    failed += 1;
                    errors.push(format!("{}: byte-length mismatch on undo", pair.to));
                    continue;
                }
                if let Err(e) = fs::remove_file(&to_unc) {
                    failed += 1;
                    errors.push(format!("remove {}: {e}", pair.to));
                    continue;
                }
                moved += 1;
                moved_pairs.push(MovedPair {
                    from: pair.to.clone(),
                    to: pair.from.clone(),
                });
                if let Some(p) = to_unc.parent() {
                    candidate_dirs.insert(p.to_path_buf());
                }
            }
            Ok(copied) => {
                failed += 1;
                errors.push(format!("{}: incomplete copy on undo ({copied} != {to_len})", pair.to));
            }
            Err(e) => {
                failed += 1;
                errors.push(format!("copy {}: {e}", pair.to));
            }
        }
    }

    // Prune empty album/artist folders left behind by the undone move.
    let mut dirs_vec: Vec<PathBuf> = candidate_dirs.into_iter().collect();
    dirs_vec.sort_by(|a, b| b.components().count().cmp(&a.components().count()));
    let mut pruned_dirs = 0usize;
    for dir in dirs_vec {
        if fs::remove_dir(&dir).is_ok() {
            pruned_dirs += 1;
        }
    }

    Ok(MoveExecuteResult {
        moved,
        skipped,
        failed,
        pruned_dirs,
        moved_pairs,
        errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn failsafe_move_copies_verifies_deletes_and_prunes_empty_dir() {
        let root = std::env::temp_dir().join(format!("music_deck_move_test_{}", uuid::Uuid::new_v4()));
        let src_dir = root.join("Soulseek").join("NewAlbum");
        let dst_dir = root.join("TargetLibrary");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let src_audio = src_dir.join("01 Intro.flac");
        let src_cover = src_dir.join("cover.jpg");
        fs::write(&src_audio, b"fake-flac-bytes-12345").unwrap();
        fs::write(&src_cover, b"fake-jpg").unwrap();

        let preview = preview_move(
            &[src_dir.to_string_lossy().to_string()],
            &dst_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
        )
        .unwrap();
        assert_eq!(preview.ready_count, 2);
        assert_eq!(preview.conflict_count, 0);

        let res = execute_move(
            &[src_dir.to_string_lossy().to_string()],
            &dst_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
        )
        .unwrap();
        assert_eq!(res.moved, 2);
        assert_eq!(res.failed, 0);
        assert_eq!(res.pruned_dirs, 1);
        assert_eq!(res.moved_pairs.len(), 2);
        assert!(!src_audio.exists());
        assert!(!src_dir.exists());

        // Undo restores both files cleanly back to their original source folder.
        let undone = undo_move(&res.moved_pairs).unwrap();
        assert_eq!(undone.moved, 2);
        assert_eq!(undone.failed, 0);
        assert!(src_audio.exists());
        assert!(src_cover.exists());

        // Re-move so we can verify conflict detection when a duplicate appears.
        let res2 = execute_move(
            &[src_dir.to_string_lossy().to_string()],
            &dst_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
        )
        .unwrap();
        assert_eq!(res2.moved, 2);

        // Re-running if a duplicate file is created must detect conflict and never overwrite.
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(&src_audio, b"different-bytes").unwrap();
        let preview2 = preview_move(
            &[src_dir.to_string_lossy().to_string()],
            &dst_dir.to_string_lossy(),
            DEFAULT_MOVE_TEMPLATE,
        )
        .unwrap();
        assert_eq!(preview2.conflict_count, 1);
        assert_eq!(preview2.ready_count, 0);

        let _ = fs::remove_dir_all(&root);
    }
}
