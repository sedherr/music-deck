//! RoaringBitmap-backed Smart Crate filter index + `ProjDenseId <-> SidecarSlotId` bijection bridge.
//!
//! Decouples SQLite/projection dense track IDs (`ProjDenseId`) from the immutable `MDVC` v1 vector
//! sidecar slot ordering (`SidecarSlotId`) via `[u8; 16]` `blake3_128(track_id)` keys and an `O(1)`
//! `1.2 MB` (at 150k tracks) bidirectional lookup table.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};

use roaring::RoaringBitmap;
use serde::{Deserialize, Serialize};

use crate::audio::radio::try_delta_camelot;
use crate::db::catalog::Track;

/// Dense index into `LibraryProjection::tracks`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProjDenseId(pub u32);

/// Dense slot index into the `MDVC` v1 vector sidecar directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SidecarSlotId(pub u32);

/// Sentinel for unmapped entries in `proj_to_slot` / `slot_to_proj`.
pub const UNMAPPED_ID: u32 = u32::MAX;

/// Deterministic 128-bit BLAKE3 key for a `track_id` string (used in `MDVC` v1 & `MDTH` v1).
pub fn track_id_blake3_128(track_id: &str) -> [u8; 16] {
    let hash = blake3::hash(track_id.as_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&hash.as_bytes()[..16]);
    out
}

/// Structured Smart Crate filter evaluated over `RoaringBitmap`s in sub-millisecond time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct SmartCrateFilter {
    #[serde(default)]
    pub unplayed_only: bool,
    pub min_rating: Option<f64>,
    pub min_bpm: Option<f64>,
    pub max_bpm: Option<f64>,
    pub genre: Option<String>,
    pub scene: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub camelot_key: Option<String>,
    /// Maximum harmonic Camelot distance (`0`, `1`, or `2`). Defaults to `0` (exact key) when
    /// `camelot_key` is set. Tracks with missing/unparseable keys are NEVER matched.
    pub max_delta_camelot: Option<u8>,
}

impl SmartCrateFilter {
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        !self.unplayed_only
            && self.min_rating.is_none()
            && self.min_bpm.is_none()
            && self.max_bpm.is_none()
            && self.genre.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()
            && self.scene.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()
            && self.artist.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()
            && self.album.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()
            && self.camelot_key.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()
    }
}

fn rating_bucket(stars: f64) -> Option<usize> {
    if !stars.is_finite() || stars < 0.0 {
        return None;
    }
    let idx = (stars * 2.0).round().clamp(0.0, 10.0) as usize;
    Some(idx)
}

fn min_rating_bucket(min_stars: f64) -> usize {
    if !min_stars.is_finite() || min_stars <= 0.0 {
        return 0;
    }
    (min_stars * 2.0).ceil().clamp(0.0, 10.0) as usize
}

fn norm_key(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| v.to_ascii_lowercase())
}

fn norm_camelot(s: Option<&str>) -> Option<String> {
    let raw = s.map(str::trim).filter(|v| !v.is_empty())?;
    let up = raw.to_ascii_uppercase();
    // Validate via null-safe `try_delta_camelot` self-check so garbage keys never enter the index.
    try_delta_camelot(&up, &up)?;
    Some(up)
}

/// In-memory roaring bitmap inverted index over `LibraryProjection`'s dense `ProjDenseId` space.
#[derive(Default)]
pub struct SmartCrateIndex {
    all_tracks: RoaringBitmap,
    unplayed: RoaringBitmap,
    played: RoaringBitmap,
    /// `rating_at_least[b]` holds all tracks with `rating >= b / 2.0` (for `b in 0..=10`).
    rating_at_least: [RoaringBitmap; 11],
    bpm_buckets: BTreeMap<u16, RoaringBitmap>,
    by_genre: HashMap<String, RoaringBitmap>,
    by_scene: HashMap<String, RoaringBitmap>,
    by_artist: HashMap<String, RoaringBitmap>,
    by_album: HashMap<String, RoaringBitmap>,
    by_camelot: HashMap<String, RoaringBitmap>,
}

impl SmartCrateIndex {
    pub fn clear(&mut self) {
        self.all_tracks.clear();
        self.unplayed.clear();
        self.played.clear();
        for bm in &mut self.rating_at_least {
            bm.clear();
        }
        self.bpm_buckets.clear();
        self.by_genre.clear();
        self.by_scene.clear();
        self.by_artist.clear();
        self.by_album.clear();
        self.by_camelot.clear();
    }

    pub fn rebuild(&mut self, tracks: &[Track]) {
        self.clear();
        for (i, t) in tracks.iter().enumerate() {
            let Ok(dense) = u32::try_from(i) else { break };
            self.all_tracks.insert(dense);
            if t.play_count > 0 {
                self.played.insert(dense);
            } else {
                self.unplayed.insert(dense);
            }
            if let Some(r) = t.rating {
                if let Some(b) = rating_bucket(r) {
                    for k in 0..=b {
                        self.rating_at_least[k].insert(dense);
                    }
                }
            }
            if let Some(bpm) = t.bpm {
                if bpm.is_finite() && bpm > 0.0 && bpm < 1000.0 {
                    let bucket = bpm.round() as u16;
                    self.bpm_buckets.entry(bucket).or_default().insert(dense);
                }
            }
            if let Some(g) = norm_key(t.genre.as_deref()) {
                self.by_genre.entry(g).or_default().insert(dense);
            }
            if let Some(s) = norm_key(t.scene.as_deref()) {
                self.by_scene.entry(s).or_default().insert(dense);
            }
            if let Some(a) = norm_key(Some(t.artist.as_str())) {
                self.by_artist.entry(a).or_default().insert(dense);
            }
            if let Some(al) = norm_key(Some(t.album.as_str())) {
                self.by_album.entry(al).or_default().insert(dense);
            }
            if let Some(cam) = norm_camelot(t.musical_key.as_deref()) {
                self.by_camelot.entry(cam).or_default().insert(dense);
            }
        }
    }

    /// Incrementally updates rating bitmaps when `LibraryProjection::update_rating` mutates a track.
    pub fn on_rating_changed(&mut self, dense_id: u32, old_rating: Option<f64>, new_rating: Option<f64>) {
        if let Some(old_b) = old_rating.and_then(rating_bucket) {
            for k in 0..=old_b {
                self.rating_at_least[k].remove(dense_id);
            }
        }
        if let Some(new_b) = new_rating.and_then(rating_bucket) {
            for k in 0..=new_b {
                self.rating_at_least[k].insert(dense_id);
            }
        }
    }

    /// Incrementally updates `unplayed`/`played` bitmaps when `LibraryProjection::increment_play_count` runs.
    pub fn on_play_count_incremented(&mut self, dense_id: u32, new_play_count: i64) {
        if new_play_count > 0 {
            self.unplayed.remove(dense_id);
            self.played.insert(dense_id);
        }
    }

    #[allow(dead_code)]
    pub fn total_tracks(&self) -> u64 {
        self.all_tracks.len()
    }

    /// Evaluates a `SmartCrateFilter` into a `RoaringBitmap` of matching `ProjDenseId`s.
    pub fn evaluate(&self, filter: &SmartCrateFilter) -> RoaringBitmap {
        let mut acc = self.all_tracks.clone();

        if filter.unplayed_only {
            acc &= &self.unplayed;
            if acc.is_empty() {
                return acc;
            }
        }

        if let Some(min_r) = filter.min_rating {
            let b = min_rating_bucket(min_r);
            acc &= &self.rating_at_least[b];
            if acc.is_empty() {
                return acc;
            }
        }

        if filter.min_bpm.is_some() || filter.max_bpm.is_some() {
            let lo = filter
                .min_bpm
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| v.floor() as u16)
                .unwrap_or(0);
            let hi = filter
                .max_bpm
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| v.ceil().min(u16::MAX as f64) as u16)
                .unwrap_or(u16::MAX);
            if lo > hi {
                return RoaringBitmap::new();
            }
            let mut bpm_union = RoaringBitmap::new();
            for (_, bm) in self.bpm_buckets.range(lo..=hi) {
                bpm_union |= bm;
            }
            acc &= &bpm_union;
            if acc.is_empty() {
                return acc;
            }
        }

        if let Some(g) = norm_key(filter.genre.as_deref()) {
            match self.by_genre.get(&g) {
                Some(bm) => acc &= bm,
                None => return RoaringBitmap::new(),
            }
        }

        if let Some(s) = norm_key(filter.scene.as_deref()) {
            match self.by_scene.get(&s) {
                Some(bm) => acc &= bm,
                None => return RoaringBitmap::new(),
            }
        }

        if let Some(a) = norm_key(filter.artist.as_deref()) {
            match self.by_artist.get(&a) {
                Some(bm) => acc &= bm,
                None => return RoaringBitmap::new(),
            }
        }

        if let Some(al) = norm_key(filter.album.as_deref()) {
            match self.by_album.get(&al) {
                Some(bm) => acc &= bm,
                None => return RoaringBitmap::new(),
            }
        }

        if let Some(raw_key) = filter.camelot_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let Some(target) = norm_camelot(Some(raw_key)) else {
                // Invalid/unparseable filter key matches nothing (never silently matches null keys).
                return RoaringBitmap::new();
            };
            let max_d = filter.max_delta_camelot.unwrap_or(0);
            let mut key_union = RoaringBitmap::new();
            for (k, bm) in &self.by_camelot {
                if let Some(d) = try_delta_camelot(&target, k) {
                    if d <= max_d {
                        key_union |= bm;
                    }
                }
            }
            acc &= &key_union;
        }

        acc
    }
}

/// `O(1)` bidirectional bridge between `ProjDenseId` and `SidecarSlotId`.
///
/// Memory footprint at 150,000 tracks: `2 * 150,000 * 4 B = 1.2 MB`.
#[derive(Debug, Clone, Default)]
pub struct SidecarSlotBridge {
    proj_to_slot: Vec<u32>,
    slot_to_proj: Vec<u32>,
    mapped: usize,
}

impl SidecarSlotBridge {
    /// Builds the bijection by matching `blake3_128(track.id)` against the sidecar's `[u8; 16]`
    /// directory. Tracks missing from the sidecar map to `UNMAPPED_ID`; tombstoned sidecar slots
    /// missing from the live projection map to `UNMAPPED_ID`.
    pub fn build(tracks: &[Track], sidecar_ids: &[[u8; 16]]) -> Self {
        let mut key_to_slot: HashMap<[u8; 16], u32> = HashMap::with_capacity(sidecar_ids.len());
        for (slot, &key) in sidecar_ids.iter().enumerate() {
            if let Ok(slot_u32) = u32::try_from(slot) {
                key_to_slot.insert(key, slot_u32);
            }
        }
        let mut proj_to_slot = vec![UNMAPPED_ID; tracks.len()];
        let mut slot_to_proj = vec![UNMAPPED_ID; sidecar_ids.len()];
        let mut mapped = 0usize;
        for (proj, t) in tracks.iter().enumerate() {
            let Ok(proj_u32) = u32::try_from(proj) else { break };
            let key = track_id_blake3_128(&t.id);
            if let Some(&slot_u32) = key_to_slot.get(&key) {
                proj_to_slot[proj] = slot_u32;
                slot_to_proj[slot_u32 as usize] = proj_u32;
                mapped += 1;
            }
        }
        Self { proj_to_slot, slot_to_proj, mapped }
    }

    /// Builds a bridge directly from two `[u8; 16]` slices (useful for tests/benchmarks).
    #[allow(dead_code)]
    pub fn build_from_keys(proj_keys: &[[u8; 16]], sidecar_ids: &[[u8; 16]]) -> Self {
        let mut key_to_slot: HashMap<[u8; 16], u32> = HashMap::with_capacity(sidecar_ids.len());
        for (slot, &key) in sidecar_ids.iter().enumerate() {
            if let Ok(slot_u32) = u32::try_from(slot) {
                key_to_slot.insert(key, slot_u32);
            }
        }
        let mut proj_to_slot = vec![UNMAPPED_ID; proj_keys.len()];
        let mut slot_to_proj = vec![UNMAPPED_ID; sidecar_ids.len()];
        let mut mapped = 0usize;
        for (proj, &key) in proj_keys.iter().enumerate() {
            let Ok(proj_u32) = u32::try_from(proj) else { break };
            if let Some(&slot_u32) = key_to_slot.get(&key) {
                proj_to_slot[proj] = slot_u32;
                slot_to_proj[slot_u32 as usize] = proj_u32;
                mapped += 1;
            }
        }
        Self { proj_to_slot, slot_to_proj, mapped }
    }

    #[inline]
    pub fn proj_to_slot(&self, proj_id: ProjDenseId) -> Option<SidecarSlotId> {
        let v = *self.proj_to_slot.get(proj_id.0 as usize)?;
        (v != UNMAPPED_ID).then_some(SidecarSlotId(v))
    }

    #[inline]
    pub fn slot_to_proj(&self, slot_id: SidecarSlotId) -> Option<ProjDenseId> {
        let v = *self.slot_to_proj.get(slot_id.0 as usize)?;
        (v != UNMAPPED_ID).then_some(ProjDenseId(v))
    }

    pub fn mapped_count(&self) -> usize {
        self.mapped
    }

    #[allow(dead_code)]
    pub fn num_slots(&self) -> usize {
        self.slot_to_proj.len()
    }

    /// Converts a `ProjDenseId` `RoaringBitmap` into an L1-resident `Vec<u64>` slot bitmask
    /// (`ceil(num_slots / 64)` words; `18.75 KB` at 150,000 slots) and returns `(mask, matched_count)`.
    pub fn bitmap_to_slot_mask(&self, proj_bitmap: &RoaringBitmap) -> (Vec<u64>, usize) {
        let words = self.slot_to_proj.len().div_ceil(64);
        let mut mask = vec![0u64; words];
        let mut count = 0usize;
        for proj in proj_bitmap.iter() {
            if let Some(slot) = self.proj_to_slot(ProjDenseId(proj)) {
                let idx = slot.0 as usize;
                mask[idx >> 6] |= 1u64 << (idx & 63);
                count += 1;
            }
        }
        (mask, count)
    }

    /// Extracts matching `SidecarSlotId`s for small filter sets (Tier 1 direct `f16` scan).
    #[allow(dead_code)]
    pub fn bitmap_to_slot_list(&self, proj_bitmap: &RoaringBitmap, cap: usize) -> Vec<u32> {
        let mut out = Vec::with_capacity(cap.min(proj_bitmap.len() as usize));
        for proj in proj_bitmap.iter() {
            if let Some(slot) = self.proj_to_slot(ProjDenseId(proj)) {
                out.push(slot.0);
                if out.len() >= cap {
                    break;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_track(id: &str, bpm: Option<f64>, key: Option<&str>, rating: Option<f64>, plays: i64) -> Track {
        Track {
            id: id.into(),
            path: format!("D:/Music/{id}.flac"),
            title: id.into(),
            artist: "Artist A".into(),
            album: "Album 1".into(),
            album_artist: None,
            track_no: None,
            year: None,
            genre: Some("Techno".into()),
            scene: Some("Berlin".into()),
            label: None,
            moniker: None,
            creator: None,
            duration_ms: Some(240_000),
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
            codec: Some("flac".into()),
            bpm,
            musical_key: key.map(Into::into),
            dr: None,
            rg_track_gain: None,
            rg_track_peak: None,
            cue_start_sample: None,
            cue_end_sample: None,
            script_variants_json: None,
            atlas_id: None,
            atlas_uv: None,
            taste_prior: None,
            release_id: None,
            nearest_neg_pole_sim: None,
            catalog_number: None,
            discogs_release_id: None,
            play_count: plays,
            rating,
        }
    }

    #[test]
    fn smart_crate_roaring_incremental_and_null_safe_camelot() {
        let tracks = vec![
            mock_track("t0", Some(128.0), Some("8A"), Some(4.5), 0),
            mock_track("t1", Some(130.0), Some("9A"), Some(3.0), 2),
            mock_track("t2", Some(128.0), None, Some(5.0), 0),
            mock_track("t3", Some(140.0), Some("10A"), None, 0),
        ];
        let mut idx = SmartCrateIndex::default();
        idx.rebuild(&tracks);

        // Null-safe Camelot: t2 has None key and must NOT match 8A with delta <= 1.
        let f = SmartCrateFilter {
            camelot_key: Some("8A".into()),
            max_delta_camelot: Some(1),
            ..Default::default()
        };
        let hits: Vec<u32> = idx.evaluate(&f).iter().collect();
        assert_eq!(hits, vec![0, 1]);

        // Incremental rating update: boost t3 from None -> 4.5.
        idx.on_rating_changed(3, None, Some(4.5));
        let f_rated = SmartCrateFilter {
            min_rating: Some(4.5),
            ..Default::default()
        };
        assert_eq!(idx.evaluate(&f_rated).iter().collect::<Vec<_>>(), vec![0, 2, 3]);

        // Incremental play count update: mark t0 played.
        idx.on_play_count_incremented(0, 1);
        let f_unplayed = SmartCrateFilter {
            unplayed_only: true,
            ..Default::default()
        };
        assert_eq!(idx.evaluate(&f_unplayed).iter().collect::<Vec<_>>(), vec![2, 3]);
    }

    #[test]
    fn sidecar_slot_bridge_bijection_and_tombstones() {
        let tracks = vec![
            mock_track("t0", Some(128.0), Some("8A"), None, 0),
            mock_track("t1", Some(128.0), Some("8A"), None, 0),
            mock_track("t2", Some(128.0), Some("8A"), None, 0),
        ];
        // Sidecar has reordered slots: slot 0 = t2, slot 1 = tombstoned, slot 2 = t0. t1 is unindexed.
        let sidecar_ids = vec![
            track_id_blake3_128("t2"),
            track_id_blake3_128("t_deleted"),
            track_id_blake3_128("t0"),
        ];
        let bridge = SidecarSlotBridge::build(&tracks, &sidecar_ids);
        assert_eq!(bridge.mapped_count(), 2);
        assert_eq!(bridge.proj_to_slot(ProjDenseId(0)), Some(SidecarSlotId(2)));
        assert_eq!(bridge.proj_to_slot(ProjDenseId(1)), None);
        assert_eq!(bridge.proj_to_slot(ProjDenseId(2)), Some(SidecarSlotId(0)));
        assert_eq!(bridge.slot_to_proj(SidecarSlotId(0)), Some(ProjDenseId(2)));
        assert_eq!(bridge.slot_to_proj(SidecarSlotId(1)), None);
        assert_eq!(bridge.slot_to_proj(SidecarSlotId(2)), Some(ProjDenseId(0)));

        let mut bm = RoaringBitmap::new();
        bm.insert(0);
        bm.insert(1);
        bm.insert(2);
        let (mask, count) = bridge.bitmap_to_slot_mask(&bm);
        assert_eq!(count, 2);
        assert_eq!(mask, vec![0b101]);
    }
}
