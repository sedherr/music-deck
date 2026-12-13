//! Rust-owned library projection, binary paged window encoder (`MDPG` v1), and packed `u32`
//! bulk-selection codec for 150k-track zero-JSON IPC (`RFC_001` §6).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::db::catalog::Track;
use crate::db::smart_crate::{SidecarSlotBridge, SmartCrateFilter, SmartCrateIndex};
use crate::db::playlists::PlaylistItemInput;

pub const MDPG_MAGIC: [u8; 4] = *b"MDPG";
pub const MDPG_VERSION: u16 = 1;
pub const MDPG_HEADER_BYTES: usize = 16;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[serde(default)]
pub struct ProjectionQuery {
    #[ts(optional = nullable)]
    pub search: Option<String>,
    #[ts(optional = nullable)]
    pub genre: Option<String>,
    #[ts(optional = nullable)]
    pub scene: Option<String>,
    #[ts(optional = nullable)]
    pub artist: Option<String>,
    #[ts(optional = nullable)]
    pub album: Option<String>,
    #[ts(optional = nullable)]
    pub musical_key: Option<String>,
    #[ts(optional = nullable)]
    pub min_rating: Option<f64>,
    #[ts(optional = nullable)]
    pub min_bpm: Option<f64>,
    #[ts(optional = nullable)]
    pub max_bpm: Option<f64>,
    pub unplayed_only: bool,
    #[ts(optional = nullable)]
    pub sort_key: Option<String>,
    pub sort_desc: bool,
}

#[derive(Debug, Clone, Copy, Serialize, ts_rs::TS)]
pub struct ProjectionMeta {
    pub projection_id: u64,
    pub total_rows: u32,
    pub catalog_size: u32,
}

#[derive(Debug, Clone, Copy, Serialize, ts_rs::TS)]
pub struct BulkSelectionSummary {
    pub requested: u32,
    pub resolved: u32,
    pub invalid: u32,
    pub total_duration_ms: u64,
    pub unique_artists: u32,
    pub unique_albums: u32,
}

/// Rust-owned dense track store + filtered/sorted projection.
#[derive(Default)]
pub struct LibraryProjection {
    tracks: Vec<Track>,
    id_to_dense: HashMap<String, u32>,
    loaded: bool,
    last_query: Option<ProjectionQuery>,
    projected: Vec<u32>,
    projection_id: u64,
    smart_crate: SmartCrateIndex,
    sidecar_bridge: Option<SidecarSlotBridge>,
    sidecar_ids: Vec<[u8; 16]>,
}

impl LibraryProjection {
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn invalidate(&mut self) {
        self.loaded = false;
        self.tracks.clear();
        self.id_to_dense.clear();
        self.projected.clear();
        self.last_query = None;
        self.smart_crate.clear();
        self.sidecar_bridge = None;
    }

    pub fn load_tracks(&mut self, tracks: Vec<Track>) {
        self.id_to_dense.clear();
        self.id_to_dense.reserve(tracks.len());
        for (i, t) in tracks.iter().enumerate() {
            if let Ok(dense) = u32::try_from(i) {
                self.id_to_dense.insert(t.id.clone(), dense);
            }
        }
        self.smart_crate.rebuild(&tracks);
        self.tracks = tracks;
        if !self.sidecar_ids.is_empty() {
            self.sidecar_bridge = Some(SidecarSlotBridge::build(&self.tracks, &self.sidecar_ids));
        } else {
            self.sidecar_bridge = None;
        }
        self.loaded = true;
        self.last_query = None;
        self.projected = (0..self.tracks.len() as u32).collect();
        self.projection_id = self.projection_id.wrapping_add(1).max(1);
    }

    pub fn update_rating(&mut self, track_id: &str, stars: Option<f64>) {
        if let Some(&idx) = self.id_to_dense.get(track_id) {
            if let Some(t) = self.tracks.get_mut(idx as usize) {
                let old = t.rating;
                t.rating = stars;
                self.smart_crate.on_rating_changed(idx, old, stars);
                self.last_query = None;
            }
        }
    }

    pub fn increment_play_count(&mut self, track_id: &str) {
        if let Some(&idx) = self.id_to_dense.get(track_id) {
            if let Some(t) = self.tracks.get_mut(idx as usize) {
                t.play_count = t.play_count.saturating_add(1);
                self.smart_crate.on_play_count_incremented(idx, t.play_count);
                self.last_query = None;
            }
        }
    }

    #[allow(dead_code)]
    pub fn smart_crate(&self) -> &SmartCrateIndex {
        &self.smart_crate
    }

    #[allow(dead_code)]
    pub fn evaluate_smart_crate(&self, filter: &SmartCrateFilter) -> roaring::RoaringBitmap {
        self.smart_crate.evaluate(filter)
    }

    pub fn bind_sidecar_ids(&mut self, sidecar_ids: Vec<[u8; 16]>) {
        self.sidecar_ids = sidecar_ids;
        if self.loaded && !self.sidecar_ids.is_empty() {
            self.sidecar_bridge = Some(SidecarSlotBridge::build(&self.tracks, &self.sidecar_ids));
        } else {
            self.sidecar_bridge = None;
        }
    }

    pub fn sidecar_bridge(&self) -> Option<&SidecarSlotBridge> {
        self.sidecar_bridge.as_ref()
    }

    pub fn track_by_dense(&self, dense_id: u32) -> Option<&Track> {
        self.tracks.get(dense_id as usize)
    }

    pub fn dense_id(&self, track_id: &str) -> Option<u32> {
        self.id_to_dense.get(track_id).copied()
    }

    pub fn query(&mut self, q: ProjectionQuery) -> ProjectionMeta {
        if self.last_query.as_ref() == Some(&q) {
            return ProjectionMeta {
                projection_id: self.projection_id,
                total_rows: self.projected.len() as u32,
                catalog_size: self.tracks.len() as u32,
            };
        }

        let search_lc = q
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let genre_lc = norm_filter(q.genre.as_deref());
        let scene_lc = norm_filter(q.scene.as_deref());
        let artist_lc = norm_filter(q.artist.as_deref());
        let album_lc = norm_filter(q.album.as_deref());
        let key_lc = norm_filter(q.musical_key.as_deref());

        self.projected.clear();
        self.projected.reserve(self.tracks.len());

        for (i, t) in self.tracks.iter().enumerate() {
            if q.unplayed_only && t.play_count > 0 {
                continue;
            }
            if let Some(min_r) = q.min_rating {
                if t.rating.unwrap_or(-1.0) < min_r {
                    continue;
                }
            }
            if let Some(min_b) = q.min_bpm {
                if t.bpm.map_or(true, |b| b < min_b) {
                    continue;
                }
            }
            if let Some(max_b) = q.max_bpm {
                if t.bpm.map_or(true, |b| b > max_b) {
                    continue;
                }
            }
            if let Some(ref g) = genre_lc {
                if t.genre.as_deref().map_or(true, |v| !v.eq_ignore_ascii_case(g)) {
                    continue;
                }
            }
            if let Some(ref s) = scene_lc {
                if t.scene.as_deref().map_or(true, |v| !v.eq_ignore_ascii_case(s)) {
                    continue;
                }
            }
            if let Some(ref a) = artist_lc {
                if !t.artist.eq_ignore_ascii_case(a) {
                    continue;
                }
            }
            if let Some(ref al) = album_lc {
                if !t.album.eq_ignore_ascii_case(al) {
                    continue;
                }
            }
            if let Some(ref k) = key_lc {
                if t.musical_key.as_deref().map_or(true, |v| !v.eq_ignore_ascii_case(k)) {
                    continue;
                }
            }
            if let Some(ref needle) = search_lc {
                let matched = contains_ci(&t.title, needle)
                    || contains_ci(&t.artist, needle)
                    || contains_ci(&t.album, needle)
                    || t.genre.as_deref().is_some_and(|v| contains_ci(v, needle))
                    || t.label.as_deref().is_some_and(|v| contains_ci(v, needle));
                if !matched {
                    continue;
                }
            }
            self.projected.push(i as u32);
        }

        let sort_key = q.sort_key.as_deref().unwrap_or("default");
        let desc = q.sort_desc;
        if sort_key != "default" {
            let tracks = &self.tracks;
            self.projected.sort_by(|&a, &b| {
                let ta = &tracks[a as usize];
                let tb = &tracks[b as usize];
                let ord = cmp_tracks(ta, tb, sort_key);
                let ord = if desc { ord.reverse() } else { ord };
                ord.then_with(|| a.cmp(&b))
            });
        }

        self.last_query = Some(q);
        self.projection_id = self.projection_id.wrapping_add(1).max(1);
        ProjectionMeta {
            projection_id: self.projection_id,
            total_rows: self.projected.len() as u32,
            catalog_size: self.tracks.len() as u32,
        }
    }

    /// Encodes a contiguous slice `[offset .. offset + limit]` of the active projection into the
    /// `MDPG` v1 binary wire format (little-endian).
    ///
    /// Layout:
    /// - Header (16 bytes):
    ///   - `[0..4]`  magic `"MDPG"`
    ///   - `[4..6]`  version `u16` (`1`)
    ///   - `[6..8]`  flags `u16` (`0`)
    ///   - `[8..12]` `total_rows: u32`
    ///   - `[12..16]` `row_count: u32`
    /// - Repeated `row_count` times:
    ///   - Fixed 40-byte numeric block:
    ///     `dense_id: u32`, `duration_ms: i32`, `track_no: i32`, `year: i32`,
    ///     `sample_rate: i32`, `bit_depth: i16`, `channels: i16`, `play_count: i32`,
    ///     `bpm_x10: i32`, `dr_x10: i16`, `rating_x10: i16`, `taste_prior_x1000: i16`,
    ///     `row_flags: u16`
    ///   - 7 UTF-8 strings, each prefixed with `u16` byte length (clamped to `u16::MAX`):
    ///     `id`, `title`, `artist`, `album`, `codec`, `musical_key`, `path`.
    pub fn encode_window_bin(&self, offset: u32, limit: u32) -> Vec<u8> {
        let total_rows = self.projected.len() as u32;
        let start = (offset as usize).min(self.projected.len());
        let capped_limit = (limit as usize).min(4096);
        let end = start.saturating_add(capped_limit).min(self.projected.len());
        let slice = &self.projected[start..end];
        let row_count = slice.len() as u32;

        let mut buf = Vec::with_capacity(MDPG_HEADER_BYTES + slice.len() * 144);
        buf.extend_from_slice(&MDPG_MAGIC);
        buf.extend_from_slice(&MDPG_VERSION.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&total_rows.to_le_bytes());
        buf.extend_from_slice(&row_count.to_le_bytes());

        for &dense_id in slice {
            let t = &self.tracks[dense_id as usize];
            let duration_ms = t
                .duration_ms
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or(-1);
            let track_no = t.track_no.and_then(|v| i32::try_from(v).ok()).unwrap_or(-1);
            let year = t.year.and_then(|v| i32::try_from(v).ok()).unwrap_or(-1);
            let sample_rate = t
                .sample_rate
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or(-1);
            let bit_depth = t.bit_depth.and_then(|v| i16::try_from(v).ok()).unwrap_or(-1);
            let channels = t.channels.and_then(|v| i16::try_from(v).ok()).unwrap_or(-1);
            let play_count = i32::try_from(t.play_count).unwrap_or(i32::MAX);
            let bpm_x10 = t
                .bpm
                .filter(|v| v.is_finite())
                .map(|v| (v * 10.0).round() as i32)
                .unwrap_or(-1);
            let dr_x10 = t
                .dr
                .filter(|v| v.is_finite())
                .map(|v| (v * 10.0).round().clamp(-32767.0, 32767.0) as i16)
                .unwrap_or(-1);
            let rating_x10 = t
                .rating
                .filter(|v| v.is_finite())
                .map(|v| (v * 10.0).round().clamp(0.0, 100.0) as i16)
                .unwrap_or(-1);
            let taste_prior_x1000 = t
                .taste_prior
                .filter(|v| v.is_finite())
                .map(|v| (v * 1000.0).round().clamp(-32767.0, 32767.0) as i16)
                .unwrap_or(i16::MIN);
            let mut row_flags = 0u16;
            if t.cue_start_sample.is_some() {
                row_flags |= 1 << 0;
            }
            if t.atlas_id.is_some() {
                row_flags |= 1 << 1;
            }

            buf.extend_from_slice(&dense_id.to_le_bytes());
            buf.extend_from_slice(&duration_ms.to_le_bytes());
            buf.extend_from_slice(&track_no.to_le_bytes());
            buf.extend_from_slice(&year.to_le_bytes());
            buf.extend_from_slice(&sample_rate.to_le_bytes());
            buf.extend_from_slice(&bit_depth.to_le_bytes());
            buf.extend_from_slice(&channels.to_le_bytes());
            buf.extend_from_slice(&play_count.to_le_bytes());
            buf.extend_from_slice(&bpm_x10.to_le_bytes());
            buf.extend_from_slice(&dr_x10.to_le_bytes());
            buf.extend_from_slice(&rating_x10.to_le_bytes());
            buf.extend_from_slice(&taste_prior_x1000.to_le_bytes());
            buf.extend_from_slice(&row_flags.to_le_bytes());

            push_str_u16(&mut buf, &t.id);
            push_str_u16(&mut buf, &t.title);
            push_str_u16(&mut buf, &t.artist);
            push_str_u16(&mut buf, &t.album);
            push_str_u16(&mut buf, t.codec.as_deref().unwrap_or(""));
            push_str_u16(&mut buf, t.musical_key.as_deref().unwrap_or(""));
            push_str_u16(&mut buf, &t.path);
        }

        buf
    }

    /// Resolves packed dense IDs into a summary without allocating a per-row JSON array.
    pub fn summarize_dense_selection(&self, dense_ids: &[u32]) -> BulkSelectionSummary {
        let mut resolved = 0u32;
        let mut invalid = 0u32;
        let mut total_duration_ms = 0u64;
        let mut artists: HashSet<&str> = HashSet::new();
        let mut albums: HashSet<&str> = HashSet::new();

        for &id in dense_ids {
            if let Some(t) = self.tracks.get(id as usize) {
                resolved += 1;
                if let Some(ms) = t.duration_ms.filter(|&d| d > 0) {
                    total_duration_ms = total_duration_ms.saturating_add(ms as u64);
                }
                if !t.artist.is_empty() {
                    artists.insert(t.artist.as_str());
                }
                if !t.album.is_empty() {
                    albums.insert(t.album.as_str());
                }
            } else {
                invalid += 1;
            }
        }

        BulkSelectionSummary {
            requested: dense_ids.len() as u32,
            resolved,
            invalid,
            total_duration_ms,
            unique_artists: artists.len() as u32,
            unique_albums: albums.len() as u32,
        }
    }

    #[allow(dead_code)]
    pub fn resolve_dense_to_playlist_items(&self, dense_ids: &[u32]) -> Vec<PlaylistItemInput> {
        let mut out = Vec::with_capacity(dense_ids.len());
        for &id in dense_ids {
            if let Some(t) = self.tracks.get(id as usize) {
                out.push(PlaylistItemInput {
                    locator: t.path.clone(),
                    cue_locator: t.cue_start_sample.map(|s| s.to_string()),
                    track_id_hint: Some(t.id.clone()),
                });
            }
        }
        out
    }
}

/// Decodes a tightly packed little-endian `u32` byte buffer (e.g. 50,000 track IDs = 200 KB).
pub fn decode_packed_dense_ids(bytes: &[u8]) -> Result<Vec<u32>, String> {
    if bytes.len() % 4 != 0 {
        return Err(format!(
            "packed dense ID buffer length ({}) must be a multiple of 4",
            bytes.len()
        ));
    }
    let count = bytes.len() / 4;
    let mut ids = Vec::with_capacity(count);
    for chunk in bytes.chunks_exact(4) {
        ids.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok(ids)
}

fn push_str_u16(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let len = bytes.len().min(u16::MAX as usize);
    // Avoid splitting a multi-byte UTF-8 char if truncated at u16::MAX.
    let mut safe_len = len;
    while safe_len > 0 && !s.is_char_boundary(safe_len) {
        safe_len -= 1;
    }
    buf.extend_from_slice(&(safe_len as u16).to_le_bytes());
    buf.extend_from_slice(&bytes[..safe_len]);
}

fn norm_filter(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn contains_ci(haystack: &str, needle_lc: &str) -> bool {
    if haystack.is_ascii() && needle_lc.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle_lc.as_bytes();
        if n.len() > h.len() {
            return false;
        }
        h.windows(n.len()).any(|w| {
            w.iter()
                .zip(n.iter())
                .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        })
    } else {
        haystack.to_lowercase().contains(needle_lc)
    }
}

fn cmp_opt_i64(a: Option<i64>, b: Option<i64>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn cmp_opt_f64(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a.filter(|v| v.is_finite()), b.filter(|v| v.is_finite())) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn cmp_str_ci(a: &str, b: &str) -> Ordering {
    a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase())
}

fn cmp_tracks(a: &Track, b: &Track, sort_key: &str) -> Ordering {
    match sort_key {
        "artist" => cmp_str_ci(&a.artist, &b.artist)
            .then_with(|| cmp_str_ci(&a.album, &b.album))
            .then_with(|| cmp_opt_i64(a.track_no, b.track_no)),
        "album" => cmp_str_ci(&a.album, &b.album)
            .then_with(|| cmp_opt_i64(a.track_no, b.track_no)),
        "title" => cmp_str_ci(&a.title, &b.title),
        "track_no" => cmp_opt_i64(a.track_no, b.track_no),
        "year" => cmp_opt_i64(a.year, b.year),
        "format" => cmp_str_ci(a.codec.as_deref().unwrap_or(""), b.codec.as_deref().unwrap_or(""))
            .then_with(|| cmp_opt_i64(a.bit_depth, b.bit_depth))
            .then_with(|| cmp_opt_i64(a.sample_rate, b.sample_rate)),
        "bpm" => cmp_opt_f64(a.bpm, b.bpm),
        "key" => cmp_str_ci(
            a.musical_key.as_deref().unwrap_or(""),
            b.musical_key.as_deref().unwrap_or(""),
        ),
        "dr" => cmp_opt_f64(a.dr, b.dr),
        "rate" => cmp_opt_f64(a.rating, b.rating),
        "duration" => cmp_opt_i64(a.duration_ms, b.duration_ms),
        _ => Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn synthetic_track(i: usize) -> Track {
        let artists = ["Boards of Canada", "Aphex Twin", "Burial", "Autechre", "坂本龍一"];
        let genres = ["Ambient", "IDM", "Dubstep", "Electro", "Modern Classical"];
        let keys = ["8A", "9A", "10B", "4A", "11A"];
        Track {
            id: format!("trk_{i:06}"),
            path: format!(r"D:\Music\Archive\Album_{}\{:02}_Track.flac", i / 12, (i % 12) + 1),
            title: format!("Track Title {i}"),
            artist: artists[i % artists.len()].to_string(),
            album: format!("Album {}", i / 12),
            album_artist: None,
            track_no: Some(((i % 12) + 1) as i64),
            year: Some(1995 + (i % 30) as i64),
            genre: Some(genres[i % genres.len()].to_string()),
            scene: Some("Late Night".to_string()),
            label: Some("Warp".to_string()),
            moniker: None,
            creator: None,
            duration_ms: Some(180_000 + ((i % 240) as i64) * 1000),
            sample_rate: Some(48_000),
            bit_depth: Some(24),
            channels: Some(2),
            codec: Some("FLAC".to_string()),
            bpm: Some(90.0 + (i % 60) as f64),
            musical_key: Some(keys[i % keys.len()].to_string()),
            dr: Some(9.0 + (i % 6) as f64),
            rg_track_gain: None,
            rg_track_peak: None,
            cue_start_sample: if i % 10 == 0 { Some(44_100) } else { None },
            cue_end_sample: None,
            script_variants_json: None,
            atlas_id: Some((i / 64) as i64),
            atlas_uv: None,
            taste_prior: Some(0.42),
            release_id: None,
            nearest_neg_pole_sim: None,
            catalog_number: None,
            discogs_release_id: None,
            play_count: (i % 5) as i64,
            rating: if i % 3 == 0 { Some(4.5) } else { None },
        }
    }

    #[test]
    fn binary_window_header_and_utf8_roundtrip() {
        let mut proj = LibraryProjection::default();
        proj.load_tracks((0..25).map(synthetic_track).collect());
        let meta = proj.query(ProjectionQuery {
            genre: Some("Modern Classical".into()),
            sort_key: Some("year".into()),
            sort_desc: true,
            ..Default::default()
        });
        assert_eq!(meta.catalog_size, 25);
        assert_eq!(meta.total_rows, 5);

        let bin = proj.encode_window_bin(1, 3);
        assert_eq!(&bin[0..4], b"MDPG");
        assert_eq!(u16::from_le_bytes([bin[4], bin[5]]), 1);
        assert_eq!(u32::from_le_bytes([bin[8], bin[9], bin[10], bin[11]]), 5);
        assert_eq!(u32::from_le_bytes([bin[12], bin[13], bin[14], bin[15]]), 3);

        // Parse first row in window and verify fixed fields + CJK artist UTF-8 intact.
        let mut pos = MDPG_HEADER_BYTES;
        let dense_id = u32::from_le_bytes(bin[pos..pos + 4].try_into().unwrap());
        assert!(dense_id < 25);
        pos += 40;
        let read_str = |p: &mut usize| -> String {
            let n = u16::from_le_bytes([bin[*p], bin[*p + 1]]) as usize;
            *p += 2;
            let s = std::str::from_utf8(&bin[*p..*p + n]).unwrap().to_string();
            *p += n;
            s
        };
        let id = read_str(&mut pos);
        let _title = read_str(&mut pos);
        let artist = read_str(&mut pos);
        assert!(id.starts_with("trk_"));
        assert_eq!(artist, "坂本龍一");
    }

    #[test]
    fn tauri_50k_selection_binary_ipc_burst_and_150k_projection() {
        let mut proj = LibraryProjection::default();
        proj.load_tracks((0..150_000).map(synthetic_track).collect());

        let meta = proj.query(ProjectionQuery {
            unplayed_only: true,
            min_bpm: Some(110.0),
            max_bpm: Some(135.0),
            ..Default::default()
        });
        assert_eq!(meta.catalog_size, 150_000);
        assert!(meta.total_rows > 10_000);

        let win_t0 = Instant::now();
        let page = proj.encode_window_bin(5_000, 200);
        let win_ms = win_t0.elapsed().as_secs_f64() * 1000.0;
        assert!(page.len() < 48_000, "200-row binary page should stay compact (<48 KB), got {}", page.len());
        assert!(win_ms < 25.0, "200-row binary encode took {win_ms:.2}ms");

        // Pack 50,000 dense u32 IDs into exactly 200,000 bytes (200 KB).
        let mut packed = Vec::with_capacity(50_000 * 4);
        for i in 0..50_000u32 {
            packed.extend_from_slice(&(i * 3).to_le_bytes());
        }
        assert_eq!(packed.len(), 200_000);

        let burst_t0 = Instant::now();
        let ids = decode_packed_dense_ids(&packed).unwrap();
        let summary = proj.summarize_dense_selection(&ids);
        let burst_ms = burst_t0.elapsed().as_secs_f64() * 1000.0;

        assert_eq!(summary.requested, 50_000);
        assert_eq!(summary.resolved, 50_000);
        assert_eq!(summary.invalid, 0);
        assert!(summary.total_duration_ms > 0);
        assert_eq!(summary.unique_artists, 5);
        assert!(burst_ms < 250.0, "50k binary selection burst took {burst_ms:.2}ms");
    }

    #[test]
    fn decode_packed_dense_ids_rejects_unaligned_bytes() {
        assert!(decode_packed_dense_ids(&[1, 2, 3]).is_err());
        assert_eq!(decode_packed_dense_ids(&[]).unwrap(), Vec::<u32>::new());
    }
}
