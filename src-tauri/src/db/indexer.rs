//! Tier-1 standalone native Rust library indexer.
//!
//! Writes `catalog.sqlite` and local `covers/atlas_*.webp` sprite sheets strictly when
//! `music-deck` is in `CatalogMode::Standalone`. Every write target is validated through
//! [`crate::paths::assert_writable`] so configured music folders and `D:\Music*` stay
//! strictly read-only forever.
//!
//! `track_id` parity with `music-core/canonical/projector.py`:
//! * `.flac` / `.fla` with non-zero 16-byte `STREAMINFO` MD5 -> `flac_<md5_hex>`
//! * zero-MD5 FLAC or any other codec -> `b3_<blake3_raw_file_hex[..32]>`
//! * `.cue` slice -> `<base_tid>_cue_<track_num:02>_<start_sample>`

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use image::imageops::FilterType;
use image::{DynamicImage, GenericImage, ImageFormat, RgbaImage};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey};
use rusqlite::{params, Connection, OpenFlags};
use serde::Serialize;
use walkdir::WalkDir;

use crate::audio::decoder::TrackDecoder;
use crate::config::{self, CatalogMode};
use crate::paths;

static SCAN_RUNNING: AtomicBool = AtomicBool::new(false);

pub const AUDIO_EXTS: &[&str] = &[
    "flac", "fla", "mp3", "m4a", "mp4", "aac", "alac", "wav", "wave", "aif", "aiff", "ogg", "oga",
    "opus", "wv",
];

const COVER_FILENAMES: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
    "folder.jpg",
    "folder.jpeg",
    "folder.png",
    "front.jpg",
    "front.jpeg",
    "front.png",
    "album.jpg",
    "album.png",
];

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct ScanProgress {
    #[ts(type = "\"scanning\" | \"covers\" | \"done\" | \"error\"")]
    pub phase: String,
    pub scanned: usize,
    pub total: usize,
    pub added: usize,
    pub updated: usize,
    pub message: String,
}

const CATALOG_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS labels (
    label_id TEXT PRIMARY KEY,
    name     TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS monikers (
    moniker_id           TEXT PRIMARY KEY,
    canonical_name       TEXT NOT NULL,
    script_variants_json TEXT
);

CREATE TABLE IF NOT EXISTS creators (
    creator_id   TEXT PRIMARY KEY,
    display_name TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS creator_monikers (
    creator_id TEXT NOT NULL,
    moniker_id TEXT NOT NULL,
    PRIMARY KEY (creator_id, moniker_id)
);

CREATE TABLE IF NOT EXISTS scenes (
    scene_id     TEXT PRIMARY KEY,
    display_name TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS scene_members (
    scene_id    TEXT NOT NULL,
    member_type TEXT NOT NULL,
    member_id   TEXT NOT NULL,
    PRIMARY KEY (scene_id, member_type, member_id)
);

CREATE TABLE IF NOT EXISTS releases (
    release_id         TEXT PRIMARY KEY,
    moniker_id         TEXT,
    title              TEXT NOT NULL,
    release_year       INTEGER,
    label_id           TEXT,
    cover_atlas_id     INTEGER,
    cover_atlas_uv     TEXT,
    catalog_number     TEXT,
    discogs_release_id INTEGER
);

CREATE TABLE IF NOT EXISTS tracks (
    track_id             TEXT PRIMARY KEY,
    release_id           TEXT,
    audio_md5            TEXT,
    raw_path             TEXT NOT NULL,
    canonical_path       TEXT NOT NULL,
    source_format        TEXT,
    is_cue_slice         INTEGER NOT NULL DEFAULT 0,
    start_sample         INTEGER NOT NULL DEFAULT 0,
    end_sample           INTEGER,
    sample_rate          INTEGER,
    bit_depth            INTEGER,
    duration_ms          INTEGER,
    acquired_at          TEXT,
    binge_cohort_date    TEXT,
    lufs_integrated      REAL,
    true_peak_dbtp       REAL,
    dynamic_range_dr     REAL,
    bpm                  REAL,
    downbeats_json       TEXT,
    camelot_key          TEXT,
    tuning_cents_offset  REAL,
    vocal_presence_curve BLOB,
    waveform_peaks       BLOB,
    taste_prior_score    REAL,
    nearest_neg_pole_sim REAL,
    genre                TEXT,
    raw_genre            TEXT,
    title                TEXT,
    track_number         INTEGER
);
CREATE INDEX IF NOT EXISTS idx_tracks_release ON tracks(release_id);
CREATE INDEX IF NOT EXISTS idx_tracks_raw_path ON tracks(raw_path);

CREATE TABLE IF NOT EXISTS track_files (
    raw_path       TEXT PRIMARY KEY,
    canonical_path TEXT NOT NULL,
    track_id       TEXT NOT NULL,
    release_id     TEXT
);

CREATE TABLE IF NOT EXISTS sync_state (
    raw_path   TEXT PRIMARY KEY,
    mtime_ns   INTEGER NOT NULL,
    size_bytes INTEGER NOT NULL,
    track_id   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS quarantine_anomalies (
    raw_path    TEXT PRIMARY KEY,
    reason      TEXT NOT NULL,
    detected_at TEXT NOT NULL
);
"#;

pub fn is_running() -> bool {
    SCAN_RUNNING.load(Ordering::Acquire)
}

fn stable_id(prefix: &str, key: &str) -> String {
    let h = blake3::hash(key.as_bytes()).to_hex();
    format!("{prefix}_{}", &h[..16])
}

/// Parses FLAC `STREAMINFO` block (block type 0, 34 bytes) directly from the file header.
/// Matches `music_core.canonical.projector._extract_flac_streaminfo_md5`.
pub fn extract_flac_streaminfo(path: &Path) -> Option<(String, u32, u32, Option<i64>)> {
    let mut f = File::open(path).ok()?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).ok()?;
    if &magic != b"fLaC" {
        return None;
    }
    loop {
        let mut hdr = [0u8; 4];
        if f.read_exact(&mut hdr).is_err() {
            break;
        }
        let is_last = (hdr[0] & 0x80) != 0;
        let blk_type = hdr[0] & 0x7F;
        let blk_len = ((hdr[1] as usize) << 16) | ((hdr[2] as usize) << 8) | (hdr[3] as usize);
        if blk_type == 0 && blk_len >= 34 {
            let mut si = [0u8; 34];
            f.read_exact(&mut si).ok()?;
            let val = u64::from_be_bytes([
                si[10], si[11], si[12], si[13], si[14], si[15], si[16], si[17],
            ]);
            let sr = ((val >> 44) & 0xFFFFF) as u32;
            let bps = (((val >> 36) & 0x1F) + 1) as u32;
            let total_samples = val & 0x000F_FFFF_FFFF;
            let mut md5_hex = String::with_capacity(32);
            for b in &si[18..34] {
                md5_hex.push_str(&format!("{b:02x}"));
            }
            let dur_ms = if sr > 0 && total_samples > 0 {
                Some(((total_samples as f64 * 1000.0) / sr as f64).round() as i64)
            } else {
                None
            };
            return Some((md5_hex, sr, bps, dur_ms));
        }
        if f.seek(SeekFrom::Current(blk_len as i64)).is_err() || is_last {
            break;
        }
    }
    None
}

/// Computes first 32 hex chars of raw-file BLAKE3 (matches `_fast_blake3_file`).
pub fn fast_blake3_file(path: &Path) -> Result<String, String> {
    let f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut reader = BufReader::with_capacity(1 << 20, f);
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 18];
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex()[..32].to_string())
}

/// Computes `music-core`-identical base `track_id` and optional `audio_md5` + FLAC header info.
pub fn compute_track_identity(
    path: &Path,
    ext_lower: &str,
) -> Result<(String, Option<String>, Option<u32>, Option<u32>, Option<i64>), String> {
    if ext_lower == "flac" || ext_lower == "fla" {
        if let Some((md5, sr, bps, dur_ms)) = extract_flac_streaminfo(path) {
            let tid = if md5.len() == 32 && md5.bytes().any(|b| b != b'0') {
                format!("flac_{md5}")
            } else {
                format!("b3_{}", fast_blake3_file(path)?)
            };
            return Ok((tid, Some(md5), Some(sr), Some(bps), dur_ms));
        }
    }
    let tid = format!("b3_{}", fast_blake3_file(path)?);
    Ok((tid, None, None, None, None))
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CueSlice {
    pub file_name: String,
    pub track_num: i64,
    pub title: Option<String>,
    pub performer: Option<String>,
    pub start_sample: i64,
    pub end_sample: Option<i64>,
}

fn parse_cue_time_samples(mmssff: &str, sample_rate: u32) -> Option<i64> {
    let parts: Vec<&str> = mmssff.trim().split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let mm: i64 = parts[0].parse().ok()?;
    let ss: i64 = parts[1].parse().ok()?;
    let ff: i64 = parts[2].parse().ok()?;
    let total_frames = (mm * 60 + ss) * 75 + ff;
    Some(((total_frames as i128 * sample_rate as i128) / 75) as i64)
}

fn strip_quotes(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

/// Parses a `.cue` sheet into per-file track slices with `start_sample` / `end_sample`.
pub fn parse_cue_sheet(text: &str, sample_rate: u32) -> HashMap<String, Vec<CueSlice>> {
    let mut by_file: HashMap<String, Vec<CueSlice>> = HashMap::new();
    let mut cur_file: Option<String> = None;
    let mut cur_track: Option<i64> = None;
    let mut cur_title: Option<String> = None;
    let mut cur_perf: Option<String> = None;
    let mut album_perf: Option<String> = None;

    for raw in text.lines() {
        let line = raw.trim();
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("FILE ") {
            if let Some(q1) = line.find('"') {
                if let Some(q2) = line[q1 + 1..].find('"') {
                    cur_file = Some(line[q1 + 1..q1 + 1 + q2].to_string());
                }
            } else {
                cur_file = line.split_whitespace().nth(1).map(|s| s.to_string());
            }
            cur_track = None;
        } else if upper.starts_with("TRACK ") {
            let num = line.split_whitespace().nth(1).and_then(|s| s.parse::<i64>().ok());
            cur_track = num;
            cur_title = None;
            cur_perf = None;
        } else if upper.starts_with("TITLE ") {
            if cur_track.is_some() {
                cur_title = Some(strip_quotes(&line[6..]));
            }
        } else if upper.starts_with("PERFORMER ") {
            let val = strip_quotes(&line[10..]);
            if cur_track.is_some() {
                cur_perf = Some(val);
            } else {
                album_perf = Some(val);
            }
        } else if upper.starts_with("INDEX 01 ") {
            if let (Some(fname), Some(tnum)) = (cur_file.as_ref(), cur_track) {
                let ts = line[9..].trim();
                if let Some(start_sample) = parse_cue_time_samples(ts, sample_rate) {
                    by_file.entry(fname.clone()).or_default().push(CueSlice {
                        file_name: fname.clone(),
                        track_num: tnum,
                        title: cur_title.clone(),
                        performer: cur_perf.clone().or_else(|| album_perf.clone()),
                        start_sample,
                        end_sample: None,
                    });
                }
            }
        }
    }

    for slices in by_file.values_mut() {
        slices.sort_by_key(|s| s.track_num);
        for i in 0..slices.len().saturating_sub(1) {
            let next_start = slices[i + 1].start_sample;
            slices[i].end_sample = Some(next_start);
        }
    }
    by_file
}

fn parse_year(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    for i in 0..bytes.len().saturating_sub(3) {
        if bytes[i..i + 4].iter().all(|b| b.is_ascii_digit()) {
            if let Ok(y) = std::str::from_utf8(&bytes[i..i + 4]).unwrap_or("").parse::<i64>() {
                if (1900..=2100).contains(&y) {
                    return Some(y);
                }
            }
        }
    }
    None
}

fn open_writer(db_path: &str) -> Result<Connection, String> {
    let writable = paths::assert_writable(db_path)?;
    if let Some(parent) = writable.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create index dir: {e}"))?;
    }
    let conn = Connection::open_with_flags(
        &writable,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("indexer open {}: {e}", writable.display()))?;
    conn.busy_timeout(Duration::from_millis(5000)).map_err(|e| e.to_string())?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;")
        .map_err(|e| e.to_string())?;
    conn.execute_batch(CATALOG_DDL).map_err(|e| format!("indexer ddl: {e}"))?;
    Ok(conn)
}

struct ScannedFile {
    path: PathBuf,
    display_path: String,
    ext: String,
    mtime_ns: i64,
    size_bytes: i64,
}

fn collect_audio_files(folders: &[String]) -> (Vec<ScannedFile>, HashMap<PathBuf, Vec<PathBuf>>) {
    let mut files = Vec::new();
    let mut cues_by_dir: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for folder in folders {
        let root = paths::to_unc_path(folder);
        if !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&root).follow_links(false).into_iter().filter_map(Result::ok) {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let Some(ext) = p.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()) else {
                continue;
            };
            if ext == "cue" {
                if let Some(dir) = p.parent() {
                    cues_by_dir.entry(dir.to_path_buf()).or_default().push(p.to_path_buf());
                }
                continue;
            }
            if !AUDIO_EXTS.contains(&ext.as_str()) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as i64)
                .unwrap_or(0);
            let display = paths::display_path(&p.to_string_lossy());
            files.push(ScannedFile {
                path: p.to_path_buf(),
                display_path: display,
                ext,
                mtime_ns,
                size_bytes: meta.len() as i64,
            });
        }
    }
    (files, cues_by_dir)
}

fn read_tags_and_props(path: &Path) -> (Option<String>, Option<String>, Option<String>, Option<String>, Option<i64>, Option<i64>, Option<String>, Option<String>, Option<f64>, Option<String>, Option<u32>, Option<u32>, Option<i64>) {
    let mut title = None;
    let mut artist = None;
    let mut album_artist = None;
    let mut album = None;
    let mut track_no = None;
    let mut year = None;
    let mut genre = None;
    let mut label = None;
    let mut bpm = None;
    let mut key = None;
    let mut sr = None;
    let mut bps = None;
    let mut dur_ms = None;

    if let Ok(tagged) = Probe::open(path).and_then(|p| p.read()) {
        let props = tagged.properties();
        sr = props.sample_rate();
        bps = props.bit_depth().map(|b| b as u32);
        let d = props.duration().as_millis() as i64;
        if d > 0 {
            dur_ms = Some(d);
        }
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            title = tag.title().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            artist = tag.artist().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            album = tag.album().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            track_no = tag.track().map(|n| n as i64);
            year = tag.year().map(|y| y as i64);
            genre = tag.genre().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            album_artist = tag
                .get_string(&ItemKey::AlbumArtist)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            label = tag
                .get_string(&ItemKey::Publisher)
                .or_else(|| tag.get_string(&ItemKey::Label))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if year.is_none() {
                if let Some(d) = tag
                    .get_string(&ItemKey::RecordingDate)
                    .or_else(|| tag.get_string(&ItemKey::ReleaseDate))
                {
                    year = parse_year(d);
                }
            }
            if let Some(b) = tag.get_string(&ItemKey::Bpm).or_else(|| tag.get_string(&ItemKey::IntegerBpm)) {
                bpm = b.trim().parse::<f64>().ok().filter(|v| *v > 20.0 && *v < 300.0);
            }
            key = tag
                .get_string(&ItemKey::InitialKey)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
    }

    (title, artist, album_artist, album, track_no, year, genre, label, bpm, key, sr, bps, dur_ms)
}

fn load_release_cover(track_path: &Path) -> Option<DynamicImage> {
    // 1. Embedded artwork in audio tags.
    if let Ok(tagged) = Probe::open(track_path).and_then(|p| p.read()) {
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(pic) = tag.pictures().first() {
                if let Ok(img) = image::load_from_memory(pic.data()) {
                    return Some(img);
                }
            }
        }
    }
    // 2. Folder cover file (cover.jpg, folder.jpg, front.png, ...).
    if let Some(dir) = track_path.parent() {
        for cand in COVER_FILENAMES {
            let p = dir.join(cand);
            if p.is_file() {
                if let Ok(img) = image::open(&p) {
                    return Some(img);
                }
            }
        }
    }
    None
}

fn build_cover_atlases(
    conn: &mut Connection,
    covers_dir: &str,
    mut on_progress: impl FnMut(ScanProgress),
) -> Result<usize, String> {
    let mut releases: Vec<(String, String)> = Vec::new();
    {
        let mut st = conn
            .prepare(
                "SELECT r.release_id, MIN(t.raw_path)
                 FROM releases r
                 JOIN tracks t ON t.release_id = r.release_id
                 WHERE r.cover_atlas_id IS NULL
                 GROUP BY r.release_id",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        for r in rows.flatten() {
            releases.push(r);
        }
    }
    if releases.is_empty() {
        return Ok(0);
    }

    let next_atlas_start: i64 = conn
        .query_row("SELECT COALESCE(MAX(cover_atlas_id) + 1, 0) FROM releases", [], |r| r.get(0))
        .unwrap_or(0);

    let covers_writable = paths::assert_writable(covers_dir)?;
    fs::create_dir_all(&covers_writable).map_err(|e| format!("create covers dir: {e}"))?;

    const GRID: u32 = 8;
    const TILE: u32 = 256;
    const SLOTS: usize = (GRID * GRID) as usize;

    let total = releases.len();
    let mut atlas_id = next_atlas_start;
    let mut slot = 0usize;
    let mut sheet = RgbaImage::new(GRID * TILE, GRID * TILE);
    let mut pending_updates: Vec<(String, i64, String)> = Vec::new();
    let mut packed = 0usize;

    let flush_sheet = |conn: &mut Connection,
                       atlas_id: i64,
                       sheet: &RgbaImage,
                       updates: &mut Vec<(String, i64, String)>|
     -> Result<(), String> {
        if updates.is_empty() {
            return Ok(());
        }
        let dyn_img = DynamicImage::ImageRgba8(sheet.clone());
        let p0 = paths::assert_writable(&covers_writable.join(format!("atlas_{atlas_id}.webp")).to_string_lossy())?;
        let p1 = paths::assert_writable(&covers_writable.join(format!("mip1_atlas_{atlas_id}.webp")).to_string_lossy())?;
        let p2 = paths::assert_writable(&covers_writable.join(format!("mip2_atlas_{atlas_id}.webp")).to_string_lossy())?;

        dyn_img.save_with_format(&p0, ImageFormat::WebP).map_err(|e| format!("save atlas_{atlas_id}: {e}"))?;
        dyn_img
            .resize_exact(1024, 1024, FilterType::Triangle)
            .save_with_format(&p1, ImageFormat::WebP)
            .map_err(|e| format!("save mip1_{atlas_id}: {e}"))?;
        dyn_img
            .resize_exact(512, 512, FilterType::Triangle)
            .save_with_format(&p2, ImageFormat::WebP)
            .map_err(|e| format!("save mip2_{atlas_id}: {e}"))?;

        let tx = conn.transaction().map_err(|e| e.to_string())?;
        for (rel_id, aid, uv) in updates.drain(..) {
            tx.execute(
                "UPDATE releases SET cover_atlas_id = ?1, cover_atlas_uv = ?2 WHERE release_id = ?3",
                params![aid, uv, rel_id],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    };

    for (idx, (rel_id, raw_path)) in releases.into_iter().enumerate() {
        let p = paths::to_unc_path(&raw_path);
        if let Some(img) = load_release_cover(&p) {
            let thumb = img.resize_to_fill(TILE, TILE, FilterType::Triangle).to_rgba8();
            let gx = (slot as u32) % GRID;
            let gy = (slot as u32) / GRID;
            let _ = sheet.copy_from(&thumb, gx * TILE, gy * TILE);
            let u0 = gx as f64 / GRID as f64;
            let v0 = gy as f64 / GRID as f64;
            let u1 = (gx + 1) as f64 / GRID as f64;
            let v1 = (gy + 1) as f64 / GRID as f64;
            let uv = format!("[{u0:.6},{v0:.6},{u1:.6},{v1:.6}]");
            pending_updates.push((rel_id, atlas_id, uv));
            slot += 1;
            packed += 1;
            if slot >= SLOTS {
                flush_sheet(conn, atlas_id, &sheet, &mut pending_updates)?;
                atlas_id += 1;
                slot = 0;
                sheet = RgbaImage::new(GRID * TILE, GRID * TILE);
            }
        }
        if idx % 16 == 0 || idx + 1 == total {
            on_progress(ScanProgress {
                phase: "covers".into(),
                scanned: idx + 1,
                total,
                added: packed,
                updated: 0,
                message: format!("Extracting cover art ({}/{})", idx + 1, total),
            });
        }
    }
    flush_sheet(conn, atlas_id, &sheet, &mut pending_updates)?;
    Ok(packed)
}

/// Runs a full 2-pass standalone library scan for `folders` writing into `catalog_path` and `covers_dir`.
pub fn index_folders_at(
    folders: &[String],
    catalog_path: &str,
    covers_dir: &str,
    mut on_batch: impl FnMut(ScanProgress),
) -> Result<ScanProgress, String> {
    let mut conn = open_writer(catalog_path)?;
    let (files, cues_by_dir) = collect_audio_files(folders);
    let total = files.len();

    // Load incremental sync cache: raw_path -> (mtime_ns, size_bytes, track_id)
    let mut sync_cache: HashMap<String, (i64, i64, String)> = HashMap::new();
    {
        let mut st = conn
            .prepare("SELECT raw_path, mtime_ns, size_bytes, track_id FROM sync_state")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for r in rows.flatten() {
            sync_cache.insert(r.0, (r.1, r.2, r.3));
        }
    }

    // Parse any .cue sheets grouped by directory.
    let mut parsed_cues: HashMap<PathBuf, HashMap<String, Vec<CueSlice>>> = HashMap::new();
    for (dir, cue_files) in cues_by_dir {
        let mut dir_map: HashMap<String, Vec<CueSlice>> = HashMap::new();
        for cf in cue_files {
            if let Ok(raw) = fs::read(&cf) {
                let text = String::from_utf8_lossy(&raw);
                for (fname, slices) in parse_cue_sheet(&text, 44_100) {
                    dir_map.insert(fname.to_ascii_lowercase(), slices);
                }
            }
        }
        if !dir_map.is_empty() {
            parsed_cues.insert(dir, dir_map);
        }
    }

    let now_iso = chrono::Utc::now().to_rfc3339();
    let cohort = now_iso[..10].to_string();
    let mut seen_paths: HashSet<String> = HashSet::with_capacity(total);
    let mut added = 0usize;
    let mut updated = 0usize;

    on_batch(ScanProgress {
        phase: "scanning".into(),
        scanned: 0,
        total,
        added: 0,
        updated: 0,
        message: format!("Scanning {total} audio files…"),
    });

    const BATCH: usize = 200;
    for chunk_start in (0..total).step_by(BATCH) {
        let chunk_end = (chunk_start + BATCH).min(total);
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        for sf in &files[chunk_start..chunk_end] {
            seen_paths.insert(sf.display_path.clone());
            if let Some((prev_m, prev_s, _)) = sync_cache.get(&sf.display_path) {
                if *prev_m == sf.mtime_ns && *prev_s == sf.size_bytes {
                    continue;
                }
            }

            let Ok((base_tid, audio_md5, flac_sr, flac_bps, flac_dur)) =
                compute_track_identity(&sf.path, &sf.ext)
            else {
                let _ = tx.execute(
                    "INSERT OR REPLACE INTO quarantine_anomalies (raw_path, reason, detected_at) VALUES (?1, ?2, ?3)",
                    params![sf.display_path, "unreadable audio file", now_iso],
                );
                continue;
            };

            let (
                tag_title,
                tag_artist,
                tag_album_artist,
                tag_album,
                tag_track_no,
                tag_year,
                tag_genre,
                tag_label,
                tag_bpm,
                tag_key,
                lofty_sr,
                lofty_bps,
                lofty_dur,
            ) = read_tags_and_props(&sf.path);

            let sr = flac_sr.or(lofty_sr);
            let bps = flac_bps.or(lofty_bps);
            let dur_ms = flac_dur.or(lofty_dur);

            let fallback_title = sf
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "Untitled".into());
            let fallback_album = sf
                .path
                .parent()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "Unknown Album".into());

            let artist_name = tag_album_artist
                .or(tag_artist)
                .unwrap_or_else(|| "Unknown Artist".into());
            let album_title = tag_album.unwrap_or(fallback_album);

            let moniker_id = stable_id("mon", &artist_name.to_ascii_lowercase());
            let creator_id = stable_id("cre", &artist_name.to_ascii_lowercase());
            let label_id = tag_label
                .as_ref()
                .map(|l| stable_id("lbl", &l.to_ascii_lowercase()));
            let release_key = format!(
                "{}|{}|{}",
                moniker_id,
                album_title.to_ascii_lowercase(),
                sf.path
                    .parent()
                    .map(|p| p.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default()
            );
            let release_id = stable_id("rel", &release_key);

            tx.execute(
                "INSERT OR IGNORE INTO monikers (moniker_id, canonical_name) VALUES (?1, ?2)",
                params![moniker_id, artist_name],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT OR IGNORE INTO creators (creator_id, display_name) VALUES (?1, ?2)",
                params![creator_id, artist_name],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT OR IGNORE INTO creator_monikers (creator_id, moniker_id) VALUES (?1, ?2)",
                params![creator_id, moniker_id],
            )
            .map_err(|e| e.to_string())?;
            if let (Some(lid), Some(lname)) = (&label_id, &tag_label) {
                tx.execute(
                    "INSERT OR IGNORE INTO labels (label_id, name) VALUES (?1, ?2)",
                    params![lid, lname],
                )
                .map_err(|e| e.to_string())?;
            }
            tx.execute(
                "INSERT INTO releases (release_id, moniker_id, title, release_year, label_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(release_id) DO UPDATE SET
                   release_year = COALESCE(excluded.release_year, releases.release_year),
                   label_id = COALESCE(excluded.label_id, releases.label_id)",
                params![release_id, moniker_id, album_title, tag_year, label_id],
            )
            .map_err(|e| e.to_string())?;

            // Check if a .cue sheet slices this audio file.
            let cue_slices = sf
                .path
                .parent()
                .and_then(|d| parsed_cues.get(d))
                .and_then(|m| {
                    sf.path
                        .file_name()
                        .and_then(|f| m.get(&f.to_string_lossy().to_ascii_lowercase()))
                });

            if let Some(slices) = cue_slices {
                let sr_val = sr.unwrap_or(44_100) as f64;
                let total_samples = dur_ms.map(|d| ((d as f64 * sr_val) / 1000.0).round() as i64).unwrap_or(0);
                for sl in slices {
                    // Re-scale cue samples if audio sample rate differs from 44.1 kHz CD-DA.
                    let start_s = if sr.unwrap_or(44_100) == 44_100 {
                        sl.start_sample
                    } else {
                        ((sl.start_sample as i128 * sr.unwrap_or(44_100) as i128) / 44_100) as i64
                    };
                    let end_s = sl.end_sample.map(|es| {
                        if sr.unwrap_or(44_100) == 44_100 {
                            es
                        } else {
                            ((es as i128 * sr.unwrap_or(44_100) as i128) / 44_100) as i64
                        }
                    });
                    let tid = format!("{base_tid}_cue_{:02}_{start_s}", sl.track_num);
                    let eff_end = end_s.unwrap_or(total_samples);
                    let slice_dur = if eff_end > start_s && sr_val > 0.0 {
                        Some((((eff_end - start_s) as f64 * 1000.0) / sr_val).round() as i64)
                    } else {
                        dur_ms
                    };
                    let t_title = sl.title.clone().or_else(|| tag_title.clone()).unwrap_or_else(|| fallback_title.clone());
                    tx.execute(
                        "INSERT INTO tracks (
                            track_id, release_id, audio_md5, raw_path, canonical_path, source_format,
                            is_cue_slice, start_sample, end_sample, sample_rate, bit_depth, duration_ms,
                            acquired_at, binge_cohort_date, bpm, camelot_key, genre, raw_genre, title, track_number
                         ) VALUES (?1, ?2, ?3, ?4, ?4, ?5, 1, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15, ?16, ?17)
                         ON CONFLICT(track_id) DO UPDATE SET
                            canonical_path = excluded.canonical_path,
                            raw_path = excluded.raw_path,
                            release_id = excluded.release_id,
                            title = COALESCE(excluded.title, tracks.title),
                            genre = excluded.genre,
                            raw_genre = excluded.raw_genre,
                            track_number = excluded.track_number",
                        params![
                            tid,
                            release_id,
                            audio_md5,
                            sf.display_path,
                            sf.ext,
                            start_s,
                            end_s,
                            sr.map(|v| v as i64),
                            bps.map(|v| v as i64),
                            slice_dur,
                            now_iso,
                            cohort,
                            tag_bpm,
                            tag_key,
                            tag_genre,
                            t_title,
                            sl.track_num,
                        ],
                    )
                    .map_err(|e| e.to_string())?;
                    added += 1;
                }
            } else {
                let t_title = tag_title.unwrap_or(fallback_title);
                let is_update = sync_cache.contains_key(&sf.display_path);
                tx.execute(
                    "INSERT INTO tracks (
                        track_id, release_id, audio_md5, raw_path, canonical_path, source_format,
                        is_cue_slice, start_sample, end_sample, sample_rate, bit_depth, duration_ms,
                        acquired_at, binge_cohort_date, bpm, camelot_key, genre, raw_genre, title, track_number
                     ) VALUES (?1, ?2, ?3, ?4, ?4, ?5, 0, 0, NULL, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13, ?14, ?15)
                     ON CONFLICT(track_id) DO UPDATE SET
                        canonical_path = excluded.canonical_path,
                        raw_path = excluded.raw_path,
                        release_id = excluded.release_id,
                        sample_rate = COALESCE(excluded.sample_rate, tracks.sample_rate),
                        bit_depth = COALESCE(excluded.bit_depth, tracks.bit_depth),
                        duration_ms = COALESCE(excluded.duration_ms, tracks.duration_ms),
                        bpm = COALESCE(excluded.bpm, tracks.bpm),
                        camelot_key = COALESCE(excluded.camelot_key, tracks.camelot_key),
                        genre = excluded.genre,
                        raw_genre = excluded.raw_genre,
                        title = COALESCE(excluded.title, tracks.title),
                        track_number = excluded.track_number",
                    params![
                        base_tid,
                        release_id,
                        audio_md5,
                        sf.display_path,
                        sf.ext,
                        sr.map(|v| v as i64),
                        bps.map(|v| v as i64),
                        dur_ms,
                        now_iso,
                        cohort,
                        tag_bpm,
                        tag_key,
                        tag_genre,
                        t_title,
                        tag_track_no,
                    ],
                )
                .map_err(|e| e.to_string())?;
                tx.execute(
                    "INSERT OR REPLACE INTO track_files (raw_path, canonical_path, track_id, release_id) VALUES (?1, ?1, ?2, ?3)",
                    params![sf.display_path, base_tid, release_id],
                )
                .map_err(|e| e.to_string())?;
                if is_update {
                    updated += 1;
                } else {
                    added += 1;
                }
            }

            tx.execute(
                "INSERT OR REPLACE INTO sync_state (raw_path, mtime_ns, size_bytes, track_id) VALUES (?1, ?2, ?3, ?4)",
                params![sf.display_path, sf.mtime_ns, sf.size_bytes, base_tid],
            )
            .map_err(|e| e.to_string())?;
        }

        tx.commit().map_err(|e| e.to_string())?;
        on_batch(ScanProgress {
            phase: "scanning".into(),
            scanned: chunk_end,
            total,
            added,
            updated,
            message: format!("Indexed {chunk_end} / {total} files"),
        });
    }

    // Prune tracks whose files were removed from configured folders.
    let stale: Vec<String> = sync_cache
        .keys()
        .filter(|p| !seen_paths.contains(*p))
        .cloned()
        .collect();
    if !stale.is_empty() {
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        for raw_p in &stale {
            let _ = tx.execute("DELETE FROM tracks WHERE raw_path = ?1", params![raw_p]);
            let _ = tx.execute("DELETE FROM track_files WHERE raw_path = ?1", params![raw_p]);
            let _ = tx.execute("DELETE FROM sync_state WHERE raw_path = ?1", params![raw_p]);
        }
        tx.commit().map_err(|e| e.to_string())?;
    }

    // Pass 2: Extract cover art into local 8x8 WebP sprite atlases.
    let packed = build_cover_atlases(&mut conn, covers_dir, &mut on_batch)?;

    let done = ScanProgress {
        phase: "done".into(),
        scanned: total,
        total,
        added,
        updated,
        message: format!("Library ready ({total} files, {packed} covers packed)"),
    };
    on_batch(done.clone());
    Ok(done)
}

/// Runs a guarded standalone scan using the active `AppConfig`.
pub fn run_standalone_scan(on_batch: impl FnMut(ScanProgress)) -> Result<ScanProgress, String> {
    let cfg = config::get();
    if cfg.mode == CatalogMode::ExternalCore {
        return Err("Standalone indexer disabled in ExternalCore mode (music-core owns catalog.sqlite)".into());
    }
    if cfg.library_folders.is_empty() {
        return Err("No library folders configured".into());
    }
    if SCAN_RUNNING.swap(true, Ordering::AcqRel) {
        return Err("A library scan is already running".into());
    }
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            SCAN_RUNNING.store(false, Ordering::Release);
        }
    }
    let _guard = ResetGuard;
    index_folders_at(&cfg.library_folders, &paths::catalog_db(), &paths::covers_dir(), on_batch)
}

/// On-demand waveform peak generator for Standalone mode (160 normalized u8 buckets).
/// Decodes strictly read-only via `TrackDecoder` and caches into `tracks.waveform_peaks`
/// ONLY when `CatalogMode::Standalone`.
pub fn compute_and_cache_waveform(
    track_id: &str,
    path: &str,
    cue_start: Option<u64>,
    cue_end: Option<u64>,
) -> Result<Vec<u8>, String> {
    const BUCKETS: usize = 160;
    let mut dec = TrackDecoder::open(path, cue_start, cue_end, None)?;
    let mut peaks_all: Vec<f32> = Vec::with_capacity(4096);
    let mut chunk = Vec::with_capacity(8192);
    let _ch = dec.channels.max(1);

    loop {
        chunk.clear();
        let frames = dec.read(&mut chunk, 4096)?;
        if frames == 0 {
            break;
        }
        let mut max_abs = 0.0f32;
        for s in &chunk {
            let v = (*s as f32 / 2_147_483_648.0).abs();
            if v > max_abs {
                max_abs = v;
            }
        }
        peaks_all.push(max_abs);
        // Cap work for ultra-long single-file mixes (>2h) to keep UI snappy.
        if peaks_all.len() > 24_000 {
            break;
        }
    }

    if peaks_all.is_empty() {
        return Ok(Vec::new());
    }

    let mut out = vec![0u8; BUCKETS];
    let step = peaks_all.len() as f64 / BUCKETS as f64;
    let mut global_max = 0.001f32;
    let mut raw_bins = [0.0f32; BUCKETS];
    for (i, bin) in raw_bins.iter_mut().enumerate() {
        let a = (i as f64 * step).floor() as usize;
        let b = (((i + 1) as f64 * step).ceil() as usize).max(a + 1).min(peaks_all.len());
        let m = peaks_all[a..b].iter().copied().fold(0.0f32, f32::max);
        *bin = m;
        if m > global_max {
            global_max = m;
        }
    }
    for i in 0..BUCKETS {
        out[i] = ((raw_bins[i] / global_max).clamp(0.0, 1.0) * 255.0).round() as u8;
    }

    // Cache into standalone catalog.sqlite ONLY when in Standalone mode.
    if config::get().mode == CatalogMode::Standalone {
        if let Ok(conn) = open_writer(&paths::catalog_db()) {
            let _ = conn.execute(
                "UPDATE tracks SET waveform_peaks = ?1 WHERE track_id = ?2",
                params![out, track_id],
            );
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cue_sheet_parser_matches_cd_frames() {
        let cue = r#"
PERFORMER "Test Artist"
TITLE "Test Album"
FILE "album.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Intro"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Second"
    INDEX 01 01:00:00
"#;
        let m = parse_cue_sheet(cue, 44_100);
        let slices = m.get("album.flac").expect("album.flac slices");
        assert_eq!(slices.len(), 2);
        assert_eq!(slices[0].start_sample, 0);
        assert_eq!(slices[0].end_sample, Some(60 * 44_100));
        assert_eq!(slices[1].start_sample, 60 * 44_100);
        assert_eq!(slices[1].end_sample, None);
    }

    #[test]
    fn track_id_matches_music_core_flac_and_blake3_contract() {
        let dir = std::env::temp_dir().join(format!("music_deck_idx_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        // 1. Minimal FLAC header with non-zero STREAMINFO MD5 -> flac_<md5>
        let flac_p = dir.join("sample.flac");
        let mut flac_bytes = Vec::new();
        flac_bytes.extend_from_slice(b"fLaC");
        flac_bytes.extend_from_slice(&[0x80, 0x00, 0x00, 34]); // last=1, type=0, len=34
        let mut si = [0u8; 34];
        // sr=44100 (0x0AC44), ch=2 (1), bps=16 (15), total_samples=44100
        let packed: u64 = (44_100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 44_100u64;
        si[10..18].copy_from_slice(&packed.to_be_bytes());
        si[18..34].copy_from_slice(&[0xab; 16]);
        flac_bytes.extend_from_slice(&si);
        fs::write(&flac_p, &flac_bytes).unwrap();

        let (tid, md5, sr, bps, dur) = compute_track_identity(&flac_p, "flac").unwrap();
        assert_eq!(tid, format!("flac_{}", "ab".repeat(16)));
        assert_eq!(md5.as_deref(), Some("abababababababababababababababab"));
        assert_eq!(sr, Some(44_100));
        assert_eq!(bps, Some(16));
        assert_eq!(dur, Some(1000));

        // 2. Non-FLAC file -> b3_<32-hex>
        let mp3_p = dir.join("track.mp3");
        let payload = b"synthetic audio payload";
        fs::write(&mp3_p, payload).unwrap();
        let expected_b3 = format!("b3_{}", &blake3::hash(payload).to_hex()[..32]);
        let (mp3_tid, _, _, _, _) = compute_track_identity(&mp3_p, "mp3").unwrap();
        assert_eq!(mp3_tid, expected_b3);

        let _ = fs::remove_dir_all(&dir);
    }
}
