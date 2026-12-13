//! Stage 4: 2-Deck Screw-to-Slush Pirate Radio DSP Broadcast Bus & SQLite fallback planner.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use biquad::{Biquad, Coefficients, DirectForm2Transposed, ToHertz, Type, Q_BUTTERWORTH_F32};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::decoder::TrackDecoder;
use crate::db::catalog::RadioCatalogRow;

pub const RADIO_SR: u32 = 48_000;
pub const RADIO_PITCH_MIN: f32 = -33.0;
pub const RADIO_PITCH_MAX: f32 = 16.0;
pub const TARGET_LUFS: f32 = -14.0;
pub const LIMITER_CEILING_LINEAR: f32 = 0.865; // -1.26 dBTP

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
#[serde(default)]
pub struct RadioParams {
    pub station: String,
    pub crate_type: String, // "none" | "scene" | "label" | "cohort"
    pub crate_value: Option<String>,
    pub seed_track_id: Option<String>,
    pub seed_query: Option<String>,
    pub screw_bias_pct: f32,
    pub arc_drift: f32,
    pub anchor_gravity: f32,
    pub unheard_ratio: f32,
    pub bumper_mode: String, // "off" | "cuts" | "occasional"
    pub auto_chop: bool,
}

impl RadioParams {
    /// Non-finite tuning values (JSON can carry `1e40`, which is `inf` as an `f32`) fall back to
    /// the defaults, so they never reach the planner, the engine or the echoed radio state.
    pub fn sanitized(mut self) -> Self {
        let d = Self::default();
        self.screw_bias_pct = super::finite_or(self.screw_bias_pct, d.screw_bias_pct);
        self.arc_drift = super::finite_or(self.arc_drift, d.arc_drift);
        self.anchor_gravity = super::finite_or(self.anchor_gravity, d.anchor_gravity);
        self.unheard_ratio = super::finite_or(self.unheard_ratio, d.unheard_ratio);
        self
    }
}

impl Default for RadioParams {
    fn default() -> Self {
        Self {
            station: "blend".into(),
            crate_type: "none".into(),
            crate_value: None,
            seed_track_id: None,
            seed_query: None,
            screw_bias_pct: 0.0,
            arc_drift: 0.35,
            anchor_gravity: 0.70,
            unheard_ratio: 0.25,
            bumper_mode: "cuts".into(),
            auto_chop: false,
        }
    }
}

fn default_blend() -> String {
    "blend".into()
}

/// A radio deck. On the wire `"A"` / `"B"`; anything else is rejected (it used to mean deck A).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub enum DeckId {
    #[default]
    A,
    B,
}

impl DeckId {
    /// The engine's internal slot (`'A'` / `'B'`); anything but `'B'` is A, as before.
    pub fn from_slot(slot: char) -> Self {
        if slot == 'B' { DeckId::B } else { DeckId::A }
    }
}

/// Loudness assumed for a track with no measurement (same fallback as the Rust planner).
const UNMEASURED_LUFS: f32 = -14.0;

/// `music-core` fills some arc-item fields with `row.get(...)`, so they can be `null`. A `null`
/// reads as the field's fallback instead of failing the item, which used to drop the whole core arc.
fn null_as_empty<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}
fn null_as_unmeasured_lufs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    Ok(Option::<f32>::deserialize(d)?.unwrap_or(UNMEASURED_LUFS))
}

/// A usable tempo: finite and positive, at most 1000 BPM. Anything else (0, negative, corrupt
/// huge values) would divide by zero in the planner or overflow `effective_bpm` to `null` on the
/// wire, so such rows are left out of planning.
pub(crate) fn sane_bpm(bpm: f64) -> bool {
    (1.0..=1000.0).contains(&bpm) // false for NaN and ±inf
}

/// Reads a `music-core` plan-arc response. `Ok(None)` when it has no usable arc (absent or empty);
/// `Err` when items are there but don't match `RadioArcItem` (a contract break worth logging).
pub fn parse_core_arc(v: &serde_json::Value) -> Result<Option<(String, Vec<RadioArcItem>)>, String> {
    let Some(arc) = v.get("arc") else { return Ok(None) };
    let mut items: Vec<RadioArcItem> = serde_json::from_value(arc.clone()).map_err(|e| format!("music-core arc rejected: {e}"))?;
    // A tempo outside sane_bpm can't be mixed; drop the item rather than guess at its beat grid.
    items.retain(|it| sane_bpm(it.bpm) && sane_bpm(it.effective_bpm));
    for it in &mut items {
        // f32 fields: a large number from core is `inf` here (W4).
        it.pitch_pct = super::finite_or(it.pitch_pct, 0.0).clamp(RADIO_PITCH_MIN, RADIO_PITCH_MAX);
        it.lufs_integrated = super::finite_or(it.lufs_integrated, UNMEASURED_LUFS);
    }
    if items.is_empty() {
        return Ok(None);
    }
    let planner = v.get("planner").and_then(|x| x.as_str()).unwrap_or("clap_beam").to_string();
    Ok(Some((planner, items)))
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct RadioArcItem {
    pub track_id: String,
    pub title: String,
    #[serde(deserialize_with = "null_as_empty")]
    pub artist: String,
    #[serde(deserialize_with = "null_as_empty")]
    pub album: String,
    pub bpm: f64,
    pub pitch_pct: f32,
    pub half_time: bool,
    pub effective_bpm: f64,
    pub base_key: String,
    pub shifted_key: String,
    pub delta_camelot: i32,
    pub fold_mode: String,
    pub cue_in_ms: u64,
    pub cue_out_ms: u64,
    #[serde(deserialize_with = "null_as_unmeasured_lufs")]
    pub lufs_integrated: f32,
    pub is_5star: bool,
    pub is_unheard: bool,
    pub needs_bumper: bool,
    #[serde(default = "default_blend")]
    pub transition_style: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct RadioPlayedItem {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub effective_bpm: f64,
    pub pitch_pct: f32,
    pub shifted_key: String,
    pub is_5star: bool,
}

#[derive(Debug, Clone, Serialize, Default, ts_rs::TS)]
pub struct RadioDeckSnapshot {
    pub track_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub base_bpm: f64,
    pub effective_bpm: f64,
    pub pitch_pct: f32,
    pub half_time: bool,
    pub base_key: String,
    pub shifted_key: String,
    pub semitones: i32,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub cue_in_ms: u64,
    pub cue_out_ms: u64,
    pub hold: bool,
    pub is_5star: bool,
    pub is_unheard: bool,
    pub next_chop_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Default, ts_rs::TS)]
pub struct RadioStatePayload {
    pub active: bool,
    pub playing: bool,
    pub planner: String,
    pub params: RadioParams,
    pub deck_a: RadioDeckSnapshot,
    pub deck_b: RadioDeckSnapshot,
    pub active_deck: DeckId,
    pub auto_mix: bool,
    pub chop_active: bool,
    pub chop_pattern: Option<String>,
    pub chop_delay_ms: u64,
    pub chop_seq: u64,
    pub peaks_seq: u64,
    pub crossfader: f32,    // 0.0 (A) .. 1.0 (B)
    pub bass_owner: String, // "A" | "B"
    pub lufs_out: f32,
    pub limiter_gr_db: f32,
    pub vocal_clash: f32,
    pub queue: Vec<RadioArcItem>,
    pub played: Vec<RadioPlayedItem>,
}

#[derive(Debug, Clone, Deserialize, ts_rs::TS)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RadioDeckAction {
    SetPitch { deck: DeckId, pitch_pct: f32 },
    ToggleHalfTime { deck: DeckId },
    ToggleHoldA,
    ToggleHold { deck: DeckId },
    SetCrossfader { value: f32 },
    SetAutoMix { enabled: bool },
    SetAutoChop { enabled: bool },
    SeekDeck { deck: DeckId, position_ms: u64 },
    SetBassOwner { deck: DeckId },
    TriggerChop {
        #[ts(optional = nullable)]
        beats: Option<f32>,
    },
    DropNext,
    RerollB,
    RerollCued,
    DislikeCut {
        #[ts(optional = nullable)]
        track_id: Option<String>,
    },
    EjectQueue { index: usize },
}

#[inline]
fn catmull(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
    let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
    let c = -0.5 * p0 + 0.5 * p2;
    ((a * t + b) * t + c) * t + p1
}

// ------------------------------------------------------------------ Camelot & Cue Math

pub fn parse_camelot(k: &str) -> Option<(i32, char)> {
    let s = k.trim();
    if s.len() < 2 {
        return None;
    }
    let ring = s.chars().last()?.to_ascii_uppercase();
    if ring != 'A' && ring != 'B' {
        return None;
    }
    let num: i32 = s[..s.len() - 1].parse().ok()?;
    if !(1..=12).contains(&num) {
        return None;
    }
    Some((num, ring))
}

pub fn shift_camelot(base_key: &str, pitch_pct: f32) -> (String, i32) {
    let r = (1.0 + pitch_pct as f64 / 100.0).max(0.25);
    let semis = (12.0 * r.log2()).round() as i32;
    let Some((num, ring)) = parse_camelot(base_key) else {
        return (base_key.to_string(), semis);
    };
    let new_num = ((num - 1 + semis * 7).rem_euclid(12)) + 1;
    (format!("{new_num}{ring}"), semis)
}

/// Null-safe Camelot distance. Returns `None` when either key is empty/unparseable
/// (preventing missing keys from masquerading as harmonic `0`-distance matches).
pub fn try_delta_camelot(k1: &str, k2: &str) -> Option<u8> {
    let (n1, r1) = parse_camelot(k1)?;
    let (n2, r2) = parse_camelot(k2)?;
    if n1 == n2 && r1 == r2 {
        return Some(0);
    }
    if n1 == n2 && r1 != r2 {
        return Some(1);
    }
    if r1 == r2 {
        let d = (n1 - n2).abs();
        if d == 1 || d == 11 {
            return Some(1);
        }
    }
    Some(2)
}

pub fn delta_camelot(k1: &str, k2: &str) -> i32 {
    try_delta_camelot(k1, k2).map(|d| d as i32).unwrap_or(0)
}

pub fn extract_cue_windows(row: &RadioCatalogRow) -> (u64, u64) {
    let dur_ms = row.duration_ms.max(45_000) as u64;
    let dur_s = dur_ms as f64 / 1000.0;
    let bpm = row.bpm.unwrap_or(120.0).clamp(40.0, 220.0);
    let t_bar = 240.0 / bpm;

    let mut phi_0 = 0.0f64;
    if let Some(ref dj) = row.downbeats_json {
        if let Ok(v) = serde_json::from_str::<Value>(dj) {
            if let Some(arr) = v.get("downbeats").and_then(|x| x.as_array()) {
                if let Some(first) = arr.first().and_then(|x| x.as_f64()) {
                    let t_origin = (dur_s * 0.5 - 30.0).max(0.0);
                    phi_0 = t_origin + first;
                }
            }
        }
    }

    let snap_downbeat = |target_s: f64| -> u64 {
        let n = ((target_s - phi_0) / t_bar).round();
        let snapped = (phi_0 + n * t_bar).clamp(1.0, dur_s - 2.0);
        (snapped * 1000.0) as u64
    };

    let vox_at = |t_s: f64| -> f32 {
        if row.vocal_presence_curve.is_empty() {
            return 0.05;
        }
        let idx = ((t_s / dur_s).clamp(0.0, 0.999) * row.vocal_presence_curve.len() as f64) as usize;
        row.vocal_presence_curve[idx.min(row.vocal_presence_curve.len() - 1)] as f32 / 255.0
    };

    let in_lo = (dur_s * 0.10).max(6.0);
    let in_hi = (dur_s * 0.28).min(38.0).max(in_lo + t_bar);
    let mut best_in = snap_downbeat(in_lo);
    let mut best_in_v = f32::MAX;
    let mut t = in_lo;
    while t <= in_hi {
        let cand = snap_downbeat(t);
        let v = vox_at(cand as f64 / 1000.0 + t_bar * 2.0);
        if v < best_in_v {
            best_in_v = v;
            best_in = cand;
        }
        t += t_bar;
    }

    let out_lo = (dur_s * 0.65).max(best_in as f64 / 1000.0 + 24.0);
    let out_hi = (dur_s * 0.84).max(out_lo + t_bar);
    let mut best_out = snap_downbeat(out_lo);
    let mut best_out_v = f32::MAX;
    let mut t2 = out_lo;
    while t2 <= out_hi {
        let cand = snap_downbeat(t2);
        let v = vox_at(cand as f64 / 1000.0 + t_bar * 2.0);
        if v < best_out_v {
            best_out_v = v;
            best_out = cand;
        }
        t2 += t_bar;
    }
    if best_out <= best_in + 16_000 {
        best_out = (dur_ms * 4 / 5).max(best_in + 16_000).min(dur_ms.saturating_sub(2000));
    }
    (best_in, best_out)
}

/// Minimum effective BPM allowed when applying negative screw bias so already-slow
/// tracks are never double-screwed into mud. Purely acoustic and library-agnostic.
const MIN_SCREWED_BPM: f64 = 64.0;

fn effective_pitch_for_bpm(base_bpm: f64, desired_pitch_pct: f32) -> f32 {
    let clamped = desired_pitch_pct.clamp(RADIO_PITCH_MIN, RADIO_PITCH_MAX);
    if clamped >= 0.0 || base_bpm <= 0.0 || base_bpm >= 96.0 {
        return clamped;
    }
    let min_ratio = (MIN_SCREWED_BPM / base_bpm).min(1.0);
    let floor_pitch = ((min_ratio - 1.0) * 100.0) as f32;
    clamped.max(floor_pitch).clamp(RADIO_PITCH_MIN, 0.0)
}

pub fn plan_arc_sqlite(
    candidates: &[RadioCatalogRow],
    banned_ids: &HashSet<String>,
    anchor_ids: &HashSet<String>,
    play_counts: &std::collections::HashMap<String, i64>,
    params: &RadioParams,
    current_track_id: Option<&str>,
    current_pitch_pct: Option<f32>,
    current_half_time: bool,
    horizon: usize,
) -> Vec<RadioArcItem> {
    let pool: Vec<&RadioCatalogRow> = candidates
        .iter()
        .filter(|r| {
            !banned_ids.contains(&r.id)
                && r.nearest_neg_pole_sim.unwrap_or(0.0) <= 0.78
                && r.bpm.is_some_and(sane_bpm)
                && r.camelot_key.is_some()
                && r.duration_ms >= 45_000
        })
        .collect();
    if pool.is_empty() {
        return Vec::new();
    }

    let mut used: HashSet<String> = HashSet::new();
    if let Some(cid) = current_track_id {
        used.insert(cid.to_string());
    }

    let wants_pocket = params.screw_bias_pct <= -8.0 || params.auto_chop;
    let seed_row = current_track_id
        .and_then(|id| pool.iter().copied().find(|r| r.id == id))
        .or_else(|| {
            params
                .seed_track_id
                .as_deref()
                .and_then(|id| pool.iter().copied().find(|r| r.id == id))
        })
        .or_else(|| {
            if !wants_pocket {
                return None;
            }
            // Prefer rhythmic source-BPM pocket [105, 165] for pitch-down / auto-chop sets.
            pool.iter()
                .copied()
                .filter(|r| {
                    let b = r.bpm.unwrap_or(0.0);
                    (105.0..=165.0).contains(&b)
                })
                .max_by(|a, b| {
                    a.taste_prior
                        .unwrap_or(0.0)
                        .total_cmp(&b.taste_prior.unwrap_or(0.0))
                })
        })
        .unwrap_or(pool[0]);

    let start_bpm = seed_row.bpm.unwrap_or(120.0);
    let start_pitch = current_pitch_pct
        .unwrap_or_else(|| effective_pitch_for_bpm(start_bpm, params.screw_bias_pct));
    let mut prev_bpm = start_bpm
        * (1.0 + start_pitch as f64 / 100.0)
        * if current_half_time { 0.5 } else { 1.0 };
    let (mut prev_key, _) = shift_camelot(
        seed_row.camelot_key.as_deref().unwrap_or("8A"),
        start_pitch,
    );

    let mut out = Vec::with_capacity(horizon);
    for _ in 0..horizon {
        let mut best: Option<(&RadioCatalogRow, f32, bool, String, String, i32, f64)> = None;
        let mut best_score = f32::NEG_INFINITY;

        for &cand in &pool {
            if used.contains(&cand.id) {
                continue;
            }
            let bpm_c = cand.bpm.unwrap_or(120.0);
            let base_key = cand.camelot_key.as_deref().unwrap_or("8A");

            for (fold_mode, target_bpm, ht) in [
                ("1:1", prev_bpm, false),
                ("2:1", prev_bpm * 2.0, bpm_c > 125.0 && prev_bpm < 95.0),
                ("1:2", prev_bpm * 0.5, false),
            ] {
                let r = target_bpm / bpm_c;
                let pitch = ((r - 1.0) * 100.0) as f32;
                if !(RADIO_PITCH_MIN..=RADIO_PITCH_MAX).contains(&pitch) {
                    continue;
                }
                let (skey, _) = shift_camelot(base_key, pitch);
                let dc = delta_camelot(&prev_key, &skey);
                if dc > 1 {
                    continue;
                }
                let is_5 = anchor_ids.contains(&cand.id) || cand.taste_prior.unwrap_or(0.0) >= 0.75;
                let is_unheard = play_counts.get(&cand.id).copied().unwrap_or(0) == 0;
                let target_pitch = effective_pitch_for_bpm(bpm_c, params.screw_bias_pct);
                let eff = bpm_c * r * if ht { 0.5 } else { 1.0 };
                let slow_pen = if wants_pocket && bpm_c < 85.0 { 1.2 } else { 0.0 };
                let score = (cand.taste_prior.unwrap_or(0.2) as f32) * 1.5
                    + if is_5 { params.anchor_gravity * 1.4 } else { 0.0 }
                    + if is_unheard { params.unheard_ratio * 1.2 } else { 0.0 }
                    - (pitch - target_pitch).abs() * 0.03
                    - (dc as f32) * 0.2
                    - slow_pen;
                if score > best_score {
                    best_score = score;
                    best = Some((cand, pitch, ht, fold_mode.to_string(), skey, dc, eff));
                }
            }
        }

        let (chosen, pitch, ht, fold_mode, skey, dc, eff, needs_bumper) = match best {
            Some((c, p, h, fm, sk, d, ef)) => (c, p, h, fm, sk, d, ef, false),
            None => {
                let Some(c) = pool.iter().copied().find(|r| !used.contains(&r.id)) else {
                    break;
                };
                let p = effective_pitch_for_bpm(c.bpm.unwrap_or(120.0), params.screw_bias_pct);
                let (sk, _) = shift_camelot(c.camelot_key.as_deref().unwrap_or("8A"), p);
                let ef = c.bpm.unwrap_or(120.0) * (1.0 + p as f64 / 100.0);
                (c, p, false, "bumper".to_string(), sk, 2, ef, true)
            }
        };

        used.insert(chosen.id.clone());
        let (cue_in_ms, cue_out_ms) = extract_cue_windows(chosen);
        let is_5star = anchor_ids.contains(&chosen.id) || chosen.taste_prior.unwrap_or(0.0) >= 0.75;
        let is_unheard = play_counts.get(&chosen.id).copied().unwrap_or(0) == 0;
        out.push(RadioArcItem {
            track_id: chosen.id.clone(),
            title: chosen.title.clone(),
            artist: chosen.artist.clone(),
            album: chosen.album.clone(),
            bpm: chosen.bpm.unwrap_or(120.0),
            pitch_pct: (pitch * 10.0).round() / 10.0,
            half_time: ht,
            effective_bpm: (eff * 10.0).round() / 10.0,
            base_key: chosen.camelot_key.clone().unwrap_or_else(|| "8A".into()),
            shifted_key: skey.clone(),
            delta_camelot: dc,
            fold_mode,
            cue_in_ms,
            cue_out_ms,
            lufs_integrated: chosen.lufs_integrated.unwrap_or(-14.0) as f32,
            is_5star,
            is_unheard,
            needs_bumper,
            transition_style: if needs_bumper { "bumper".into() } else { "blend".into() },
        });
        prev_bpm = eff;
        prev_key = skey;
    }
    out
}

// ------------------------------------------------------------------ BS.1770-4 K-Weighting

#[derive(Clone)]
pub struct KWeighting {
    shelf_l: DirectForm2Transposed<f32>,
    shelf_r: DirectForm2Transposed<f32>,
    rlb_l: DirectForm2Transposed<f32>,
    rlb_r: DirectForm2Transposed<f32>,
}

impl KWeighting {
    pub fn new(sr: u32) -> Self {
        let srf = sr as f32;
        let shelf_c = Coefficients::<f32>::from_params(Type::HighShelf(4.0), srf.hz(), 1681.97f32.hz(), 0.7071)
            .expect("k-weight shelf");
        let rlb_c = Coefficients::<f32>::from_params(Type::HighPass, srf.hz(), 38.13f32.hz(), 0.5003)
            .expect("k-weight rlb");
        Self {
            shelf_l: DirectForm2Transposed::<f32>::new(shelf_c),
            shelf_r: DirectForm2Transposed::<f32>::new(shelf_c),
            rlb_l: DirectForm2Transposed::<f32>::new(rlb_c),
            rlb_r: DirectForm2Transposed::<f32>::new(rlb_c),
        }
    }

    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        let kl = self.rlb_l.run(self.shelf_l.run(l));
        let kr = self.rlb_r.run(self.shelf_r.run(r));
        (kl, kr)
    }
}

pub fn measure_lufs(stereo_interleaved: &[f32], sr: u32) -> f32 {
    measure_window_lufs(stereo_interleaved, sr, 0, stereo_interleaved.len() / 2, 1.0)
}

/// Gated 400 ms block BS.1770-4 K-weighted loudness with varispeed spectral-tilt compensation.
pub fn measure_window_lufs(
    stereo_interleaved: &[f32],
    sr: u32,
    start_frame: usize,
    end_frame: usize,
    ratio: f64,
) -> f32 {
    let total_frames = stereo_interleaved.len() / 2;
    let s = start_frame.min(total_frames);
    let e = end_frame.min(total_frames);
    if e <= s + 16 {
        return -70.0;
    }
    let mut kw = KWeighting::new(sr);
    let block_len = ((sr as usize * 4) / 10).max(64);
    let mut block_powers = Vec::new();
    let mut acc = 0.0f64;
    let mut count = 0usize;

    for f in s..e {
        let (kl, kr) = kw.process(stereo_interleaved[f * 2], stereo_interleaved[f * 2 + 1]);
        acc += (kl * kl + kr * kr) as f64;
        count += 1;
        if count >= block_len {
            let p = acc / count as f64;
            let lufs = -0.691 + 10.0 * p.max(1e-12).log10();
            if lufs > -60.0 {
                block_powers.push(p);
            }
            acc = 0.0;
            count = 0;
        }
    }
    if count > 0 && block_powers.is_empty() {
        let p = (acc / count as f64).max(1e-12);
        block_powers.push(p);
    }
    if block_powers.is_empty() {
        return -70.0;
    }
    let mean = block_powers.iter().sum::<f64>() / block_powers.len() as f64;
    let tilt_db = 2.2 * (ratio.max(0.25).log2() as f32);
    (-0.691 + 10.0 * mean.max(1e-12).log10()) as f32 + tilt_db
}

// ------------------------------------------------------------------ Prepared Deck Track

pub struct PreparedDeckTrack {
    pub meta: RadioArcItem,
    pub samples: Vec<f32>, // stereo interleaved at RADIO_SR (48 kHz)
    #[allow(dead_code)]
    pub sample_rate: u32,
    pub duration_ms: u64,
    pub phi_0_frames: f64,
    pub beat_reg: f32,
    pub in_gain_trim: f32,
    pub out_gain_trim: f32,
    pub vocal_curve: Vec<f32>,
    pub window_offset_frames: usize,
    pub peaks_50hz: Arc<Vec<u8>>,
}

impl PreparedDeckTrack {
    pub fn open_window(
        row: &RadioCatalogRow,
        meta: RadioArcItem,
        start_ms: u64,
        end_ms: u64,
    ) -> Result<Self, String> {
        let mut dec = TrackDecoder::open(
            &row.path,
            row.cue_start_sample,
            row.cue_end_sample,
            row.bit_depth.map(|b| b as u32),
        )?;
        let src_sr = dec.sample_rate.max(8000);
        let ch = dec.channels.max(1);
        let start_frame = (start_ms * src_sr as u64 / 1000) as usize;
        let end_frame = (end_ms * src_sr as u64 / 1000) as usize;
        if start_frame > 0 {
            let _ = dec.seek_frame(start_frame as u64);
        }
        let want_frames = end_frame.saturating_sub(start_frame).max(src_sr as usize * 4);
        let mut raw_i32 = Vec::new();
        let mut tmp = Vec::new();
        let mut read_total = 0usize;
        while read_total < want_frames {
            tmp.clear();
            let got = dec.read(&mut tmp, (want_frames - read_total).min(8192))?;
            if got == 0 {
                break;
            }
            raw_i32.extend_from_slice(&tmp);
            read_total += got;
        }
        let src_frames = raw_i32.len() / ch;
        let mut stereo = Vec::with_capacity(src_frames * 2);
        let scale = 1.0f32 / (i32::MAX as f32);
        for f in 0..src_frames {
            let l = raw_i32[f * ch] as f32 * scale;
            let r = if ch >= 2 { raw_i32[f * ch + 1] as f32 * scale } else { l };
            stereo.push(l);
            stereo.push(r);
        }

        let samples = if src_sr == RADIO_SR || src_frames < 2 {
            stereo
        } else {
            let out_frames = ((src_frames as f64) * (RADIO_SR as f64 / src_sr as f64)) as usize;
            let mut resampled = Vec::with_capacity(out_frames * 2);
            let step = src_sr as f64 / RADIO_SR as f64;
            for i in 0..out_frames {
                let pos = i as f64 * step;
                let idx = (pos as usize).min(src_frames.saturating_sub(2));
                let frac = (pos - idx as f64) as f32;
                let l = stereo[idx * 2] * (1.0 - frac) + stereo[(idx + 1) * 2] * frac;
                let r = stereo[idx * 2 + 1] * (1.0 - frac) + stereo[(idx + 1) * 2 + 1] * frac;
                resampled.push(l);
                resampled.push(r);
            }
            resampled
        };

        let ratio = (1.0 + meta.pitch_pct as f64 / 100.0) * if meta.half_time { 0.5 } else { 1.0 };
        let cat_lufs = row.lufs_integrated.unwrap_or(-14.0) as f32;
        let base_trim_db = (TARGET_LUFS - cat_lufs).clamp(-12.0, 12.0);
        let total_f = samples.len() / 2;
        let win_off = (start_ms * RADIO_SR as u64 / 1000) as usize;
        let in_f = ((meta.cue_in_ms * RADIO_SR as u64 / 1000) as usize).saturating_sub(win_off);
        let out_f = ((meta.cue_out_ms * RADIO_SR as u64 / 1000) as usize).saturating_sub(win_off);
        let span_f = ((7.5 * ratio.clamp(0.35, 1.25)) * RADIO_SR as f64) as usize;
        let in_lufs = measure_window_lufs(&samples, RADIO_SR, in_f, (in_f + span_f).min(total_f), ratio);
        let out_start = out_f.saturating_sub((span_f * 2) / 3);
        let out_end = (out_f + span_f / 3).min(total_f);
        let out_lufs = measure_window_lufs(&samples, RADIO_SR, out_start, out_end, ratio);
        let in_gain_trim = if in_lufs > -52.0 {
            10.0f32.powf((TARGET_LUFS - in_lufs).clamp(-14.0, 18.0) / 20.0)
        } else {
            10.0f32.powf(base_trim_db / 20.0)
        };
        let out_gain_trim = if out_lufs > -52.0 {
            10.0f32.powf((TARGET_LUFS - out_lufs).clamp(-14.0, 18.0) / 20.0)
        } else {
            in_gain_trim
        };

        let vocal_curve = if row.vocal_presence_curve.is_empty() {
            vec![0.05; 64]
        } else {
            row.vocal_presence_curve.iter().map(|&b| b as f32 / 255.0).collect()
        };

        // Compute 100 Hz (10 ms / 480 frames) "RP54" [peak_u8, low_u8, mid_u8, high_u8]
        let bin_frames = (RADIO_SR as usize / 100).max(1);
        let n_bins = total_f / bin_frames;
        let alpha_200 = 1.0 - (-std::f32::consts::TAU * 200.0 / RADIO_SR as f32).exp();
        let alpha_3k = 1.0 - (-std::f32::consts::TAU * 3000.0 / RADIO_SR as f32).exp();
        let mut lp200 = 0.0f32;
        let mut lp3k = 0.0f32;
        let mut raw_bins: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(n_bins);
        let mut abs_peaks: Vec<f32> = Vec::with_capacity(n_bins);
        for b in 0..n_bins {
            let s0 = b * bin_frames;
            let s1 = ((b + 1) * bin_frames).min(total_f);
            let mut pk = 0.0f32;
            let mut sq_lo = 0.0f32;
            let mut sq_mi = 0.0f32;
            let mut sq_hi = 0.0f32;
            let cnt = (s1 - s0).max(1) as f32;
            for f in s0..s1 {
                let m = 0.5 * (samples[f * 2] + samples[f * 2 + 1]);
                pk = pk.max(m.abs());
                lp200 += alpha_200 * (m - lp200);
                lp3k += alpha_3k * (m - lp3k);
                let lo = lp200;
                let mi = lp3k - lp200;
                let hi = m - lp3k;
                sq_lo += lo * lo;
                sq_mi += mi * mi;
                sq_hi += hi * hi;
            }
            raw_bins.push((pk, (sq_lo / cnt).sqrt(), (sq_mi / cnt).sqrt(), (sq_hi / cnt).sqrt()));
            abs_peaks.push(pk);
        }
        abs_peaks.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let p995 = if abs_peaks.is_empty() {
            1.0
        } else {
            abs_peaks[((abs_peaks.len() as f32 * 0.995) as usize).min(abs_peaks.len() - 1)].max(0.05)
        };
        let mut peaks_50hz = Vec::with_capacity(8 + n_bins * 4);
        peaks_50hz.extend_from_slice(b"RP54");
        peaks_50hz.extend_from_slice(&(start_ms as u32).to_le_bytes());
        for (pk, lo, mi, hi) in raw_bins {
            let u8_norm = |v: f32, mult: f32, exp: f32| -> u8 {
                ((v * mult / p995).clamp(0.0, 1.0).powf(exp) * 255.0).round().clamp(0.0, 255.0) as u8
            };
            peaks_50hz.push(u8_norm(pk, 1.0, 1.18));
            peaks_50hz.push(u8_norm(lo, 1.45, 1.10));
            peaks_50hz.push(u8_norm(mi, 1.65, 1.10));
            peaks_50hz.push(u8_norm(hi, 2.10, 1.05));
        }

        let duration_ms = row.duration_ms.max(45_000) as u64;
        let dur_s = duration_ms as f64 / 1000.0;
        let t_origin = (dur_s * 0.5 - 30.0).max(0.0);
        let mut phi_0_frames = 0.0f64;
        let mut beat_reg = 0.75f32;
        if let Some(ref j) = row.downbeats_json {
            if let Ok(v) = serde_json::from_str::<Value>(j) {
                let dbs = v.get("downbeats").and_then(|x| x.as_array()).or_else(|| v.as_array());
                if let Some(arr) = dbs {
                    if let Some(first) = arr.first().and_then(|x| x.as_f64()) {
                        phi_0_frames = (t_origin + first).max(0.0) * RADIO_SR as f64;
                    }
                    if arr.len() >= 4 {
                        let mut ibis: Vec<f64> = arr
                            .windows(2)
                            .filter_map(|w| {
                                let d = w[1].as_f64()? - w[0].as_f64()?;
                                (d > 0.1).then_some(d)
                            })
                            .collect();
                        if ibis.len() >= 3 {
                            ibis.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                            let med = ibis[ibis.len() / 2].max(0.1);
                            let mut devs: Vec<f64> = ibis.iter().map(|&d| {
                                let mult = (d / med).round().max(1.0);
                                ((d / mult) - med).abs()
                            }).collect();
                            devs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                            let mad = devs[devs.len() / 2];
                            let cv = 1.4826 * mad / med;
                            beat_reg = (1.0 - cv as f32 * 3.0).clamp(0.0, 1.0);
                        }
                    }
                }
            }
        }

        Ok(Self {
            meta,
            samples,
            sample_rate: RADIO_SR,
            duration_ms,
            phi_0_frames,
            beat_reg,
            in_gain_trim,
            out_gain_trim,
            vocal_curve,
            window_offset_frames: win_off,
            peaks_50hz: Arc::new(peaks_50hz),
        })
    }

    pub fn gain_at_frame(&self, abs_frame: usize) -> f32 {
        let in_f = (self.meta.cue_in_ms as usize * RADIO_SR as usize) / 1000;
        let out_f = (self.meta.cue_out_ms as usize * RADIO_SR as usize) / 1000;
        if out_f <= in_f {
            return self.in_gain_trim;
        }
        let u = ((abs_frame.saturating_sub(in_f)) as f32 / (out_f - in_f) as f32).clamp(0.0, 1.0);
        self.in_gain_trim * (1.0 - u) + self.out_gain_trim * u
    }

    pub fn vocal_at_frame(&self, abs_frame: usize) -> f32 {
        let dur_frames = (self.meta.cue_out_ms.max(45_000) as usize * RADIO_SR as usize / 1000).max(1);
        let frac = (abs_frame as f32 / dur_frames as f32).clamp(0.0, 0.999);
        let idx = (frac * self.vocal_curve.len() as f32) as usize;
        self.vocal_curve[idx.min(self.vocal_curve.len() - 1)]
    }
}

/// Output-time sub-180 Hz onset cross-correlation (`2.5 ms` envelope bins).
/// Returns `(aligned_b_pos_frames, residual_phase_err_ms)`.
pub fn align_downbeat_phase(
    a: &PreparedDeckTrack,
    r_a: f64,
    b: &PreparedDeckTrack,
    r_b: f64,
    a_cue_ms: u64,
    b_cue_ms: u64,
) -> (f64, f64) {
    let env_step = RADIO_SR as usize / 400; // 120 output frames = 2.5 ms
    let half_win = 100; // +/- 250 ms
    let lp_c = Coefficients::<f32>::from_params(Type::LowPass, (RADIO_SR as f32).hz(), 180.0f32.hz(), Q_BUTTERWORTH_F32).unwrap();

    let onset_env = |track: &PreparedDeckTrack, r: f64, center_ms: u64| -> Vec<f32> {
        let center_abs = (center_ms as f64 * RADIO_SR as f64) / 1000.0;
        let mut lp = DirectForm2Transposed::<f32>::new(lp_c);
        let mut prev_e = 0.0f32;
        let mut out = vec![0.0f32; half_win * 2];
        for (k, slot) in out.iter_mut().enumerate() {
            let out_off = (k as isize - half_win as isize) * env_step as isize;
            let mut e = 0.0f32;
            for j in 0..env_step {
                let src_abs = center_abs + (out_off as f64 + j as f64) * r;
                let rel = src_abs - track.window_offset_frames as f64;
                if rel >= 0.0 && (rel as usize * 2 + 1) < track.samples.len() {
                    let idx = rel as usize * 2;
                    let m = lp.run(0.5 * (track.samples[idx] + track.samples[idx + 1]));
                    e += m * m;
                }
            }
            let flux = (e - prev_e).max(0.0);
            prev_e = e;
            *slot = flux;
        }
        out
    };

    let ea = onset_env(a, r_a, a_cue_ms);
    let eb = onset_env(b, r_b, b_cue_ms);
    let mut best_lag = 0isize;
    let mut best_corr = f32::NEG_INFINITY;
    for lag in -20isize..=20isize {
        let mut c = 0.0f32;
        for i in 20..(ea.len() - 20) {
            let j = (i as isize + lag) as usize;
            c += ea[i] * eb[j];
        }
        if c > best_corr {
            best_corr = c;
            best_lag = lag;
        }
    }
    let b_base = (b_cue_ms as f64 * RADIO_SR as f64) / 1000.0;
    let shift_src = (best_lag as f64 * env_step as f64) * r_b;
    let residual_ms = (best_lag.abs() as f64 * 2.5).min(12.5);
    ((b_base + shift_src).max(0.0), residual_ms)
}

// ------------------------------------------------------------------ LR4 Crossover & RadioBus

struct Lr4DeckFilter {
    lp1_l: DirectForm2Transposed<f32>,
    lp2_l: DirectForm2Transposed<f32>,
    lp1_r: DirectForm2Transposed<f32>,
    lp2_r: DirectForm2Transposed<f32>,
    hp1_l: DirectForm2Transposed<f32>,
    hp2_l: DirectForm2Transposed<f32>,
    hp1_r: DirectForm2Transposed<f32>,
    hp2_r: DirectForm2Transposed<f32>,
    duck_l: DirectForm2Transposed<f32>,
    duck_r: DirectForm2Transposed<f32>,
}

impl Lr4DeckFilter {
    fn new(sr: u32) -> Self {
        let srf = sr as f32;
        let lp = Coefficients::<f32>::from_params(Type::LowPass, srf.hz(), 120.0f32.hz(), Q_BUTTERWORTH_F32).unwrap();
        let hp = Coefficients::<f32>::from_params(Type::HighPass, srf.hz(), 120.0f32.hz(), Q_BUTTERWORTH_F32).unwrap();
        let duck = Coefficients::<f32>::from_params(Type::PeakingEQ(-12.0), srf.hz(), 1200.0f32.hz(), 1.0).unwrap();
        Self {
            lp1_l: DirectForm2Transposed::<f32>::new(lp),
            lp2_l: DirectForm2Transposed::<f32>::new(lp),
            lp1_r: DirectForm2Transposed::<f32>::new(lp),
            lp2_r: DirectForm2Transposed::<f32>::new(lp),
            hp1_l: DirectForm2Transposed::<f32>::new(hp),
            hp2_l: DirectForm2Transposed::<f32>::new(hp),
            hp1_r: DirectForm2Transposed::<f32>::new(hp),
            hp2_r: DirectForm2Transposed::<f32>::new(hp),
            duck_l: DirectForm2Transposed::<f32>::new(duck),
            duck_r: DirectForm2Transposed::<f32>::new(duck),
        }
    }

    fn split(&mut self, l: f32, r: f32, duck_vox: bool) -> ((f32, f32), (f32, f32)) {
        let lo_l = self.lp2_l.run(self.lp1_l.run(l));
        let lo_r = self.lp2_r.run(self.lp1_r.run(r));
        let mut hi_l = self.hp2_l.run(self.hp1_l.run(l));
        let mut hi_r = self.hp2_r.run(self.hp1_r.run(r));
        if duck_vox {
            hi_l = self.duck_l.run(hi_l);
            hi_r = self.duck_r.run(hi_r);
        }
        ((lo_l, lo_r), (hi_l, hi_r))
    }
}

pub struct SsbBumper {
    bp: DirectForm2Transposed<f32>,
    lfsr: u32,
    phase: f32,
    rem_frames: usize,
    total_frames: usize,
}

impl SsbBumper {
    pub fn new(sr: u32) -> Self {
        let bp = Coefficients::<f32>::from_params(Type::BandPass, (sr as f32).hz(), 1150.0f32.hz(), 1.1).unwrap();
        Self { bp: DirectForm2Transposed::<f32>::new(bp), lfsr: 0xACE1, phase: 0.0, rem_frames: 0, total_frames: 1 }
    }

    pub fn trigger(&mut self, duration_ms: u64) {
        self.total_frames = ((duration_ms * RADIO_SR as u64) / 1000).max(1) as usize;
        self.rem_frames = self.total_frames;
    }

    pub fn next_sample(&mut self) -> f32 {
        if self.rem_frames == 0 {
            return 0.0;
        }
        let u = 1.0 - (self.rem_frames as f32 / self.total_frames as f32);
        self.rem_frames -= 1;
        let bit = ((self.lfsr >> 0) ^ (self.lfsr >> 2) ^ (self.lfsr >> 3) ^ (self.lfsr >> 5)) & 1;
        self.lfsr = (self.lfsr >> 1) | (bit << 15);
        let noise = ((self.lfsr & 0xFFFF) as f32 / 32768.0) - 1.0;
        let freq = 1050.0 - 670.0 * u;
        self.phase = (self.phase + freq / RADIO_SR as f32).fract();
        let whistle = (self.phase * std::f32::consts::TAU).sin() * 0.18;
        let env = (u * std::f32::consts::PI).sin();
        self.bp.run(noise * 0.22 + whistle) * env * 0.25
    }
}

pub struct BroadcastAgc {
    kw_in: KWeighting,
    kw_out: KWeighting,
    p_env: f64,
    ms_in: f64,
    ms_out: f64,
    ff_db: f64,
    cl_db: f64,
}

impl BroadcastAgc {
    pub fn new(sr: u32) -> Self {
        Self {
            kw_in: KWeighting::new(sr),
            kw_out: KWeighting::new(sr),
            p_env: 0.04688,
            ms_in: 0.04688,
            ms_out: 0.04688,
            ff_db: 0.0,
            cl_db: 0.0,
        }
    }

    #[inline]
    fn soft_knee(x: f32) -> f32 {
        const KNEE: f32 = 0.65;
        const HEADROOM: f32 = 0.21;
        let a = x.abs();
        if a <= KNEE {
            x
        } else {
            x.signum() * (KNEE + HEADROOM * ((a - KNEE) / HEADROOM).tanh())
        }
    }

    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        const TARGET_MS: f64 = 0.04688; // 10^((-14.0 + 0.691) / 10.0)
        let sl = if l.is_finite() { l } else { 0.0 };
        let sr = if r.is_finite() { r } else { 0.0 };
        let (ikl, ikr) = self.kw_in.process(sl, sr);
        let p_in = (sl * sl + sr * sr) as f64;
        let pk_in = (ikl * ikl + ikr * ikr) as f64;
        let alpha_env = 1.0 - (-1.0 / (0.025 * RADIO_SR as f64)).exp();
        if p_in.is_finite() {
            self.p_env = self.p_env * (1.0 - alpha_env) + p_in * alpha_env;
        }
        if self.p_env > 1e-9 && pk_in.is_finite() {
            let tau_in = if pk_in > self.ms_in { 0.008 } else { 0.050 };
            let alpha_in = 1.0 - (-1.0 / (tau_in * RADIO_SR as f64)).exp();
            self.ms_in = self.ms_in * (1.0 - alpha_in) + pk_in * alpha_in;
            let ff_target = (10.0 * (TARGET_MS / self.ms_in.max(1e-8)).log10()).clamp(-16.0, 28.0);
            let tau_ff = if ff_target < self.ff_db { 0.003 } else { 0.025 };
            let alpha_ff = 1.0 - (-1.0 / (tau_ff * RADIO_SR as f64)).exp();
            self.ff_db = self.ff_db * (1.0 - alpha_ff) + ff_target * alpha_ff;
        }
        let total_db = (self.ff_db + self.cl_db).clamp(-16.0, 30.0);
        let g = 10.0_f64.powf(total_db / 20.0) as f32;
        let out_l = Self::soft_knee(sl * g);
        let out_r = Self::soft_knee(sr * g);
        let (okl, okr) = self.kw_out.process(out_l, out_r);
        if self.p_env > 1e-9 {
            let p_out = (okl * okl + okr * okr) as f64;
            if p_out.is_finite() {
                let alpha_out = 1.0 - (-1.0 / (0.050 * RADIO_SR as f64)).exp();
                self.ms_out = self.ms_out * (1.0 - alpha_out) + p_out * alpha_out;
            }
            let err_db = 10.0 * (TARGET_MS / self.ms_out.max(1e-8)).log10();
            let rate = if err_db < 0.0 { 24.0 } else { 14.0 };
            self.cl_db = (self.cl_db + err_db * (rate / RADIO_SR as f64)).clamp(-6.0, 12.0);
        }
        (out_l, out_r)
    }
}

pub struct LookaheadLimiter {
    delay: VecDeque<(f32, f32, f32)>,
    hist_l: [f32; 4],
    hist_r: [f32; 4],
    gain: f32,
    pub last_gr_db: f32,
}

impl LookaheadLimiter {
    pub fn new(sr: u32) -> Self {
        let lookahead_frames = (sr as usize * 5) / 1000;
        Self {
            delay: VecDeque::from(vec![(0.0, 0.0, 0.0); lookahead_frames]),
            hist_l: [0.0; 4],
            hist_r: [0.0; 4],
            gain: 1.0,
            last_gr_db: 0.0,
        }
    }

    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        let sl = if l.is_finite() { l } else { 0.0 };
        let sr = if r.is_finite() { r } else { 0.0 };
        self.hist_l = [self.hist_l[1], self.hist_l[2], self.hist_l[3], sl];
        self.hist_r = [self.hist_r[1], self.hist_r[2], self.hist_r[3], sr];

        let mut tp = sl.abs().max(sr.abs());
        for t in [0.25f32, 0.50, 0.75] {
            let il = catmull(self.hist_l[0], self.hist_l[1], self.hist_l[2], self.hist_l[3], t).abs();
            let ir = catmull(self.hist_r[0], self.hist_r[1], self.hist_r[2], self.hist_r[3], t).abs();
            tp = tp.max(il).max(ir);
        }

        self.delay.push_back((sl, sr, tp));
        let (dl, dr, _) = self.delay.pop_front().unwrap_or((0.0, 0.0, 0.0));

        let max_tp = self.delay.iter().map(|x| x.2).fold(tp, f32::max);
        let target_gain = if max_tp > LIMITER_CEILING_LINEAR {
            LIMITER_CEILING_LINEAR / max_tp
        } else {
            1.0
        };
        if target_gain < self.gain {
            self.gain = target_gain;
        } else {
            self.gain = self.gain * 0.9994 + target_gain * 0.0006;
        }
        self.last_gr_db = 20.0 * self.gain.max(1e-6).log10();
        let out_l = (dl * self.gain).clamp(-LIMITER_CEILING_LINEAR, LIMITER_CEILING_LINEAR);
        let out_r = (dr * self.gain).clamp(-LIMITER_CEILING_LINEAR, LIMITER_CEILING_LINEAR);
        (out_l, out_r)
    }
}

pub struct DeckVoice {
    pub track: Option<PreparedDeckTrack>,
    pub pos_frames: f64,
    pub pitch_pct: f32,
    pub half_time: bool,
    pub hold: bool,
    pub manual_pitch: bool,
    pub seeked_past_cue: bool,
    pub listened_frames: u64,
    pub chop_pos: usize,
    pub chop_len: usize,
    pub chop_delay_src: f64,
    pub chop_pattern: u8,
    pub next_auto_chop_beat: Option<i64>,
    pub chop_rng: u64,
    pub chop_count: u64,
    hpf_l: DirectForm2Transposed<f32>,
    hpf_r: DirectForm2Transposed<f32>,
}

impl DeckVoice {
    pub fn new() -> Self {
        let hpf = Coefficients::<f32>::from_params(Type::HighPass, (RADIO_SR as f32).hz(), 20.0f32.hz(), Q_BUTTERWORTH_F32).unwrap();
        Self {
            track: None,
            pos_frames: 0.0,
            pitch_pct: -18.0,
            half_time: false,
            hold: false,
            manual_pitch: false,
            seeked_past_cue: false,
            listened_frames: 0,
            chop_pos: 0,
            chop_len: 0,
            chop_delay_src: 0.0,
            chop_pattern: 0,
            next_auto_chop_beat: None,
            chop_rng: 0x9E37_79B9_7F4A_7C15,
            chop_count: 0,
            hpf_l: DirectForm2Transposed::<f32>::new(hpf),
            hpf_r: DirectForm2Transposed::<f32>::new(hpf),
        }
    }

    pub fn pattern_label(&self) -> &'static str {
        match self.chop_pattern {
            1 => "CRAB 2×",
            2 => "2B ECHO",
            _ => "1B CHOP",
        }
    }

    pub fn trigger_chop(&mut self, beats: f32) {
        let Some(ref t) = self.track else { return };
        let bpm = t.meta.bpm.max(45.0);
        let eff_bpm = (bpm * self.ratio()).max(35.0);
        let src_beat = (60.0 / bpm) * RADIO_SR as f64;
        let out_beat = ((60.0 / eff_bpm) * RADIO_SR as f64 * beats.clamp(0.5, 2.0) as f64) as usize;
        self.chop_pattern = 0;
        self.chop_delay_src = src_beat;
        self.chop_pos = 0;
        self.chop_len = (out_beat * 2).clamp(RADIO_SR as usize / 3, RADIO_SR as usize * 3);
        self.chop_count = self.chop_count.wrapping_add(1);
    }

    pub fn trigger_chop_pattern(&mut self, pattern: u8) {
        let Some(ref t) = self.track else { return };
        let bpm = t.meta.bpm.max(45.0);
        let eff_bpm = (bpm * self.ratio()).max(35.0);
        let src_beat = (60.0 / bpm) * RADIO_SR as f64;
        let out_beat = ((60.0 / eff_bpm) * RADIO_SR as f64) as usize;
        self.chop_pattern = pattern % 3;
        self.chop_pos = 0;
        self.chop_count = self.chop_count.wrapping_add(1);
        match self.chop_pattern {
            1 => {
                // Double-tap crab flick: 0.5 beat slip, brief main, 1.0 beat slip
                self.chop_delay_src = src_beat * 0.5;
                self.chop_len = ((out_beat * 3) / 2).clamp(RADIO_SR as usize / 3, RADIO_SR as usize * 3);
            }
            2 => {
                // 2-beat vocal hook echo
                self.chop_delay_src = src_beat * 2.0;
                self.chop_len = (out_beat * 2).clamp(RADIO_SR as usize / 2, RADIO_SR as usize * 4);
            }
            _ => {
                // Classic 1-beat snare double-up chase
                self.chop_delay_src = src_beat;
                self.chop_len = out_beat.clamp(RADIO_SR as usize / 4, RADIO_SR as usize * 2);
            }
        }
    }

    pub fn ratio(&self) -> f64 {
        (1.0 + self.pitch_pct.clamp(RADIO_PITCH_MIN, RADIO_PITCH_MAX) as f64 / 100.0)
            * if self.half_time { 0.5 } else { 1.0 }
    }

    pub fn next_frame(&mut self) -> (f32, f32, f32) {
        let Some(ref t) = self.track else {
            return (0.0, 0.0, 0.0);
        };
        if self.hold {
            let cue_out_f = (t.meta.cue_out_ms as f64 * RADIO_SR as f64) / 1000.0;
            let t_bar_f = (240.0 / t.meta.bpm.max(40.0)) * RADIO_SR as f64;
            if self.pos_frames >= cue_out_f {
                self.pos_frames -= (4.0 * t_bar_f).min(cue_out_f * 0.5);
            }
        }
        let sample_at = |abs_f: f64| -> (f32, f32) {
            let rel = abs_f - t.window_offset_frames as f64;
            let total = t.samples.len() / 2;
            if rel < 0.0 || rel as usize + 2 >= total {
                return (0.0, 0.0);
            }
            let idx = rel as usize;
            let i0 = idx.saturating_sub(1);
            let i2 = (idx + 1).min(total - 1);
            let i3 = (idx + 2).min(total - 1);
            let frac = (rel - idx as f64) as f32;
            (
                catmull(t.samples[i0 * 2], t.samples[idx * 2], t.samples[i2 * 2], t.samples[i3 * 2], frac),
                catmull(t.samples[i0 * 2 + 1], t.samples[idx * 2 + 1], t.samples[i2 * 2 + 1], t.samples[i3 * 2 + 1], frac),
            )
        };
        let (mut sl, mut sr) = sample_at(self.pos_frames);
        if self.chop_pos < self.chop_len {
            let fade = ((RADIO_SR as usize * 8) / 1000).max(1);
            let mut w = 0.0f32;
            let mut delay_src = self.chop_delay_src;
            if self.chop_pattern == 1 {
                let s1 = (self.chop_len / 3).max(1);
                let s2 = ((self.chop_len * 2) / 3).max(s1 + 1);
                if self.chop_pos < s1 {
                    let edge = (self.chop_pos.min(s1 - self.chop_pos) as f32 / fade as f32).min(1.0);
                    w = edge;
                } else if self.chop_pos >= s2 {
                    delay_src = self.chop_delay_src * 2.0;
                    let seg = self.chop_pos - s2;
                    let rem = self.chop_len - self.chop_pos;
                    w = (seg.min(rem) as f32 / fade as f32).min(1.0);
                }
            } else {
                let active_end = if self.chop_pattern == 0 && self.chop_len > RADIO_SR as usize {
                    self.chop_len
                } else {
                    self.chop_len
                };
                if self.chop_pos < active_end {
                    let edge = (self.chop_pos.min(active_end - self.chop_pos) as f32 / fade as f32).min(1.0);
                    w = edge;
                }
            }
            if w > 0.001 {
                let (dl, dr) = sample_at((self.pos_frames - delay_src).max(0.0));
                let trim = if w > 0.01 && w < 0.99 { 0.92 } else { 1.0 };
                sl = (sl * (1.0 - w) + dl * w) * trim;
                sr = (sr * (1.0 - w) + dr * w) * trim;
            }
            self.chop_pos += 1;
        }
        let gain = t.gain_at_frame(self.pos_frames as usize);
        let l = self.hpf_l.run(sl * gain);
        let r = self.hpf_r.run(sr * gain);
        let vox = t.vocal_at_frame(self.pos_frames as usize);
        self.pos_frames += self.ratio();
        (l, r, vox)
    }
}

pub struct RadioBus {
    pub deck_a: DeckVoice,
    pub deck_b: DeckVoice,
    filter_a: Lr4DeckFilter,
    filter_b: Lr4DeckFilter,
    pub bumper: SsbBumper,
    pub agc: BroadcastAgc,
    pub limiter: LookaheadLimiter,
    pub active_deck: char, // 'A' | 'B'
    pub auto_mix: bool,
    pub crossfader: f32,
    pub xfade_from: f32,
    pub xfade_to: f32,
    pub bass_owner: char,
    pub bass_blend: f32,
    pub auto_xfade: bool,
    pub xfade_pos: usize,
    pub xfade_len: usize,
    pub bumper_mode: String,
    pub auto_chop: bool,
    pub target_solo_pitch: Option<f32>,
    pub transition_done: bool,
}

impl RadioBus {
    pub fn new() -> Self {
        Self {
            deck_a: DeckVoice::new(),
            deck_b: DeckVoice::new(),
            filter_a: Lr4DeckFilter::new(RADIO_SR),
            filter_b: Lr4DeckFilter::new(RADIO_SR),
            bumper: SsbBumper::new(RADIO_SR),
            agc: BroadcastAgc::new(RADIO_SR),
            limiter: LookaheadLimiter::new(RADIO_SR),
            active_deck: 'A',
            auto_mix: true,
            crossfader: 0.0,
            xfade_from: 0.0,
            xfade_to: 1.0,
            bass_owner: 'A',
            bass_blend: 0.0,
            auto_xfade: false,
            xfade_pos: 0,
            xfade_len: RADIO_SR as usize * 8,
            bumper_mode: "cuts".into(),
            auto_chop: false,
            target_solo_pitch: None,
            transition_done: false,
        }
    }

    pub fn trigger_fast_xfade(&mut self, duration_ms: u64, with_bumper: bool) {
        let incoming_has_track = if self.active_deck == 'A' {
            self.deck_b.track.is_some()
        } else {
            self.deck_a.track.is_some()
        };
        if !incoming_has_track {
            return;
        }
        if self.auto_xfade {
            self.xfade_len = self.xfade_pos + ((RADIO_SR as usize * 180) / 1000);
            return;
        }
        if let (Some(ta), Some(tb)) = (&self.deck_a.track, &self.deck_b.track) {
            if self.active_deck == 'A' && self.crossfader < 0.001 {
                let (aligned_b, _) = align_downbeat_phase(
                    ta,
                    self.deck_a.ratio(),
                    tb,
                    self.deck_b.ratio(),
                    (self.deck_a.pos_frames * 1000.0 / RADIO_SR as f64) as u64,
                    tb.meta.cue_in_ms,
                );
                self.deck_b.pos_frames = aligned_b;
            } else if self.active_deck == 'B' && self.crossfader > 0.999 {
                let (aligned_a, _) = align_downbeat_phase(
                    tb,
                    self.deck_b.ratio(),
                    ta,
                    self.deck_a.ratio(),
                    (self.deck_b.pos_frames * 1000.0 / RADIO_SR as f64) as u64,
                    ta.meta.cue_in_ms,
                );
                self.deck_a.pos_frames = aligned_a;
            }
        }
        self.auto_mix = true;
        self.auto_xfade = true;
        self.xfade_from = self.crossfader;
        self.xfade_to = if self.active_deck == 'A' { 1.0 } else { 0.0 };
        self.xfade_pos = 0;
        self.xfade_len = ((duration_ms * RADIO_SR as u64) / 1000).max(1) as usize;
        self.transition_done = false;
        if with_bumper && self.bumper_mode != "off" {
            self.bumper.trigger(duration_ms);
        }
    }

    /// Completes an A->B or B->A transition in-place without teleporting deck cards.
    /// Returns `(finished_track_id, listened_ms, cue_out_ms, played_item, next_slot_to_fill)`.
    pub fn complete_transition(&mut self) -> Option<(String, u64, u64, RadioPlayedItem, char)> {
        let to_b = self.xfade_to >= 0.5;
        let (out_voice, in_has) = if to_b {
            (&mut self.deck_a, self.deck_b.track.is_some())
        } else {
            (&mut self.deck_b, self.deck_a.track.is_some())
        };
        if !in_has {
            self.auto_xfade = false;
            self.transition_done = false;
            return None;
        }
        let l_ms = (out_voice.listened_frames * 1000) / RADIO_SR as u64;
        let pitch_used = out_voice.pitch_pct;
        let ratio_used = out_voice.ratio();
        let finished = out_voice.track.take().map(|t| {
            let (sk, _) = shift_camelot(&t.meta.base_key, pitch_used);
            let item = RadioPlayedItem {
                track_id: t.meta.track_id.clone(),
                title: t.meta.title.clone(),
                artist: t.meta.artist.clone(),
                album: t.meta.album.clone(),
                effective_bpm: (t.meta.bpm * ratio_used * 10.0).round() / 10.0,
                pitch_pct: (pitch_used * 10.0).round() / 10.0,
                shifted_key: sk,
                is_5star: t.meta.is_5star,
            };
            (t.meta.track_id, l_ms, t.meta.cue_out_ms, item)
        });
        if to_b {
            self.deck_a = DeckVoice::new();
            self.active_deck = 'B';
            self.crossfader = 1.0;
            self.bass_owner = 'B';
            self.bass_blend = 1.0;
        } else {
            self.deck_b = DeckVoice::new();
            self.active_deck = 'A';
            self.crossfader = 0.0;
            self.bass_owner = 'A';
            self.bass_blend = 0.0;
        }
        self.auto_xfade = false;
        self.xfade_pos = 0;
        self.transition_done = false;
        let next_slot = if to_b { 'A' } else { 'B' };
        finished.map(|(tid, lm, dm, item)| (tid, lm, dm, item, next_slot))
    }

    pub fn render_frame(&mut self) -> (f32, f32, f32) {
        if !self.auto_xfade && self.auto_mix {
            if let (Some(ta), Some(tb)) = (&self.deck_a.track, &self.deck_b.track) {
                let (out_pos, out_cue_ms, out_hold, out_bpm, out_ratio, in_style, in_bumper, out_t, in_t, in_r, in_cue_ms) =
                    if self.active_deck == 'A' {
                        (
                            self.deck_a.pos_frames,
                            ta.meta.cue_out_ms,
                            self.deck_a.hold,
                            ta.meta.bpm,
                            self.deck_a.ratio(),
                            tb.meta.transition_style.as_str(),
                            tb.meta.needs_bumper,
                            ta,
                            tb,
                            self.deck_b.ratio(),
                            tb.meta.cue_in_ms,
                        )
                    } else {
                        (
                            self.deck_b.pos_frames,
                            tb.meta.cue_out_ms,
                            self.deck_b.hold,
                            tb.meta.bpm,
                            self.deck_b.ratio(),
                            ta.meta.transition_style.as_str(),
                            ta.meta.needs_bumper,
                            tb,
                            ta,
                            self.deck_a.ratio(),
                            ta.meta.cue_in_ms,
                        )
                    };
                let eff_cue_out_ms = if (self.active_deck == 'A' && self.deck_a.seeked_past_cue) || (self.active_deck == 'B' && self.deck_b.seeked_past_cue) {
                    out_t.duration_ms.saturating_sub(3500)
                } else {
                    out_cue_ms
                };
                let cue_out_f = (eff_cue_out_ms as f64 * RADIO_SR as f64) / 1000.0;
                let on_active = (self.active_deck == 'A' && self.crossfader < 0.5)
                    || (self.active_deck == 'B' && self.crossfader > 0.5);
                if on_active && !out_hold && out_pos >= cue_out_f {
                    let (aligned_in, _) = align_downbeat_phase(out_t, out_ratio, in_t, in_r, out_cue_ms, in_cue_ms);
                    if self.active_deck == 'A' {
                        self.deck_b.pos_frames = aligned_in;
                    } else {
                        self.deck_a.pos_frames = aligned_in;
                    }
                    let eff_bpm_out = (out_bpm * out_ratio).max(40.0);
                    self.auto_xfade = true;
                    self.xfade_from = self.crossfader;
                    self.xfade_to = if self.active_deck == 'A' { 1.0 } else { 0.0 };
                    self.xfade_pos = 0;
                    self.xfade_len = if (in_bumper || in_style == "bumper") && self.bumper_mode != "off" {
                        self.bumper.trigger(1600);
                        RADIO_SR as usize * 2
                    } else if in_style == "dub_wash" {
                        (3.4 * RADIO_SR as f64) as usize
                    } else {
                        let secs = (6.0 * 240.0 / eff_bpm_out).clamp(4.0, 13.0);
                        (secs * RADIO_SR as f64) as usize
                    };
                }
            }
        }

        if self.auto_xfade {
            self.xfade_pos += 1;
            let prog = (self.xfade_pos as f32 / self.xfade_len.max(1) as f32).clamp(0.0, 1.0);
            self.crossfader = (self.xfade_from + (self.xfade_to - self.xfade_from) * prog).clamp(0.0, 1.0);
            if prog >= 0.5 {
                self.bass_owner = if self.xfade_to >= 0.5 { 'B' } else { 'A' };
            }
            if self.xfade_pos >= self.xfade_len {
                self.transition_done = true;
            }
        } else if self.auto_mix {
            if let Some(target) = self.target_solo_pitch {
                let slew = 0.15 / RADIO_SR as f32;
                let v = if self.active_deck == 'A' && self.crossfader < 0.001 {
                    Some(&mut self.deck_a)
                } else if self.active_deck == 'B' && self.crossfader > 0.999 {
                    Some(&mut self.deck_b)
                } else {
                    None
                };
                if let Some(voice) = v {
                    if !voice.manual_pitch {
                        let diff = target - voice.pitch_pct;
                        if diff.abs() <= slew {
                            voice.pitch_pct = target;
                        } else {
                            voice.pitch_pct += diff.signum() * slew;
                        }
                    }
                    if self.auto_chop && voice.chop_pos >= voice.chop_len {
                        if let Some(ref t) = voice.track {
                            if t.beat_reg >= 0.42 && t.meta.bpm >= 45.0 {
                                let src_beat = (60.0 / t.meta.bpm) * RADIO_SR as f64;
                                let min_pos = (t.meta.cue_in_ms as f64 * RADIO_SR as f64 / 1000.0) + src_beat * 8.0;
                                let max_pos = (t.meta.cue_out_ms as f64 * RADIO_SR as f64 / 1000.0) - src_beat * 8.0;
                                if voice.pos_frames >= min_pos && voice.pos_frames <= max_pos {
                                    let beat_f = (voice.pos_frames - t.phi_0_frames) / src_beat;
                                    let beat_idx = beat_f.floor() as i64;
                                    let beat_frac = beat_f - beat_f.floor();
                                    let need_init = match voice.next_auto_chop_beat {
                                        None => true,
                                        Some(nb) => beat_idx > nb + 4 || beat_idx < nb - 64,
                                    };
                                    if need_init {
                                        let cur_phrase = beat_idx.div_euclid(16);
                                        let mut target_b = cur_phrase * 16 + 14;
                                        if target_b <= beat_idx + 2 {
                                            target_b += 16;
                                        }
                                        voice.next_auto_chop_beat = Some(target_b);
                                    }
                                    if Some(beat_idx) == voice.next_auto_chop_beat && beat_frac < 0.18 {
                                        let mut x = voice.chop_rng | 1;
                                        x ^= x << 13;
                                        x ^= x >> 7;
                                        x ^= x << 17;
                                        voice.chop_rng = x;
                                        let vox = t.vocal_at_frame(voice.pos_frames as usize);
                                        let pat = if vox > 0.28 && (x % 4 == 0) {
                                            2
                                        } else if x % 3 == 0 {
                                            1
                                        } else {
                                            0
                                        };
                                        voice.trigger_chop_pattern(pat);
                                        let mut gap_bars = match (x >> 8) % 5 {
                                            0..=1 => 4i64,
                                            2..=3 => 8,
                                            _ => 12,
                                        };
                                        if vox > 0.30 && gap_bars > 4 {
                                            gap_bars -= 4;
                                        }
                                        let cur_bar = beat_idx.div_euclid(4);
                                        let pickup = if ((x >> 16) & 1) == 0 { 2 } else { 3 };
                                        voice.next_auto_chop_beat = Some((cur_bar + gap_bars) * 4 + pickup);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let (al, ar, vox_a) = if self.crossfader < 0.9999 || self.bass_blend < 0.9999 || self.auto_xfade {
            self.deck_a.next_frame()
        } else {
            (0.0, 0.0, 0.0)
        };
        let (bl, br, vox_b) = if self.crossfader > 0.0001 || self.bass_blend > 0.0001 || self.auto_xfade {
            self.deck_b.next_frame()
        } else {
            (0.0, 0.0, 0.0)
        };

        let u = self.crossfader.clamp(0.0, 1.0);
        let ga_hi = (u * std::f32::consts::FRAC_PI_2).cos();
        let gb_hi = (u * std::f32::consts::FRAC_PI_2).sin();
        if ga_hi >= 0.5 {
            self.deck_a.listened_frames += 1;
        }
        if gb_hi >= 0.5 {
            self.deck_b.listened_frames += 1;
        }

        let target_bass = if self.bass_owner == 'B' { 1.0 } else { 0.0 };
        let step = 1.0 / (RADIO_SR as f32 * 0.060);
        if (self.bass_blend - target_bass).abs() <= step {
            self.bass_blend = target_bass;
        } else if self.bass_blend < target_bass {
            self.bass_blend += step;
        } else {
            self.bass_blend -= step;
        }
        let xfade_lo_trim = if self.auto_xfade { 0.76 } else { 1.0 };
        let ga_lo = (1.0 - self.bass_blend).powf(1.15) * xfade_lo_trim;
        let gb_lo = self.bass_blend.powf(1.15) * xfade_lo_trim;

        let duck_a = u > 0.05 && vox_b > 0.12;
        let ((alo_l, alo_r), (ahi_l, ahi_r)) = self.filter_a.split(al, ar, duck_a);
        let ((blo_l, blo_r), (bhi_l, bhi_r)) = self.filter_b.split(bl, br, false);

        let bmp = self.bumper.next_sample();
        let sum_l = alo_l * ga_lo + blo_l * gb_lo + ahi_l * ga_hi + bhi_l * gb_hi + bmp;
        let sum_r = alo_r * ga_lo + blo_r * gb_lo + ahi_r * ga_hi + bhi_r * gb_hi + bmp;
        let (agc_l, agc_r) = self.agc.process(sum_l, sum_r);
        let (out_l, out_r) = self.limiter.process(agc_l, agc_r);
        let vox_a_eff = vox_a * ga_hi * if duck_a { 0.25 } else { 1.0 };
        let vocal_overlap = vox_a_eff * (vox_b * gb_hi);
        (out_l, out_r, vocal_overlap)
    }
}
