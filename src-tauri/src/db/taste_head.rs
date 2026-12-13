//! `MDTH` v1 local neural taste head (`taste_head_v1.bin`, `< 512 KB`):
//! - Bound to `encoder_id_blake3` (`[u8; 32]`) so encoder upgrades never score stale geometry.
//! - `256d -> 64d` quantized `i8` + `f32` per-row scale projection (`~16.3 KB`).
//! - `8` preference poles (`8 x 64 f32`) + rank-16 bilinear transition head (`U, V: 64 x 16 f32`).
//! - `2,048` `[u8; 16]`-keyed stratified replay anchors (`positive` & `negative` strata).
//! - `>= 25` event gate with linear `25..=75` activation ramp, `Pause` / `Reset`, and `ProvenanceChip[]`.

#![allow(dead_code)]

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::db::vector_sidecar::MDVC_DIM;

pub const MDTH_MAGIC: [u8; 4] = *b"MDTH";
pub const MDTH_VERSION: u32 = 1;
pub const MDTH_PROJ_DIM: usize = 64;
pub const MDTH_NUM_POLES: usize = 8;
pub const MDTH_BILINEAR_RANK: usize = 16;
pub const MDTH_MAX_ANCHORS: usize = 2_048;
pub const MDTH_MIN_EVENTS_GATE: u32 = 25;
pub const MDTH_RAMP_FULL_EVENTS: u32 = 100;
pub const MDTH_MAX_FILE_BYTES: usize = 512 * 1024;

/// Explainability chip returned alongside taste-reranked results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct ProvenanceChip {
    /// `"pole"` | `"transition"` | `"harmonic"` | `"sidecar"`
    pub kind: String,
    pub label: String,
    pub weight: f32,
}

/// Wire status of the local `MDTH` v1 taste head.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct TasteHeadStatus {
    pub active: bool,
    pub paused: bool,
    pub event_count: u32,
    pub min_events_gate: u32,
    pub ramp_full_events: u32,
    pub alpha: f32,
    pub anchor_count: u32,
    pub encoder_matched: bool,
    pub file_bytes: u64,
}

/// Wire status of the local `MDVC` v1 vector sidecar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct LocalSidecarStatus {
    pub loaded: bool,
    pub num_slots: u32,
    pub num_vecs: u32,
    pub hot_ram_bytes: u64,
    pub mapped_tracks: u32,
}

#[derive(Debug, Clone)]
pub struct ReplayAnchor {
    pub track_id_hash: [u8; 16],
    /// `+1` for positive stratum (high completion / >=4★), `-1` for negative stratum (skip / <=1★).
    pub polarity: i8,
    pub weight: f32,
    pub z_i8: [i8; MDTH_PROJ_DIM],
    pub z_scale: f32,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct TasteScoreBreakdown {
    pub alpha: f32,
    pub pole_score: f32,
    pub transition_score: f32,
    pub combined_boost: f32,
    pub provenance: Vec<ProvenanceChip>,
}

#[derive(Debug, Clone)]
pub struct MdthTasteHead {
    pub encoder_id_blake3: [u8; 32],
    pub paused: bool,
    pub event_count: u32,
    /// `64 x 256` row-major quantized `i8` projection matrix.
    pub proj_i8: Vec<i8>,
    /// Per-row `f32` dequantization scale (`64` entries).
    pub proj_scales: [f32; MDTH_PROJ_DIM],
    /// `8` unit-norm 64-D preference poles.
    pub poles: [[f32; MDTH_PROJ_DIM]; MDTH_NUM_POLES],
    pub pole_weights: [f32; MDTH_NUM_POLES],
    /// Rank-16 bilinear transition factors `U` and `V` (`64 x 16` row-major).
    pub bilinear_u: [[f32; MDTH_BILINEAR_RANK]; MDTH_PROJ_DIM],
    pub bilinear_v: [[f32; MDTH_BILINEAR_RANK]; MDTH_PROJ_DIM],
    /// Stratified replay buffer (`<= 2,048` entries, `[u8; 16]`-keyed).
    pub anchors: Vec<ReplayAnchor>,
}

impl MdthTasteHead {
    pub fn new(encoder_id_blake3: [u8; 32]) -> Self {
        let (proj_i8, proj_scales) = init_quantized_projection(0x4D44_5448_0000_0001);
        Self {
            encoder_id_blake3,
            paused: false,
            event_count: 0,
            proj_i8,
            proj_scales,
            poles: [[0.0f32; MDTH_PROJ_DIM]; MDTH_NUM_POLES],
            pole_weights: [0.0f32; MDTH_NUM_POLES],
            bilinear_u: [[0.0f32; MDTH_BILINEAR_RANK]; MDTH_PROJ_DIM],
            bilinear_v: [[0.0f32; MDTH_BILINEAR_RANK]; MDTH_PROJ_DIM],
            anchors: Vec::new(),
        }
    }

    /// Activation ramp: `0.0` when paused or `anchors.len() < 25`; otherwise scales linearly
    /// over `25..=100` unique track anchors, weighted by pole diversity (`active_poles / 3.0`)
    /// and negative-feedback coverage (`1.0` with negative anchors, `0.6` positive-only).
    pub fn activation_alpha(&self) -> f32 {
        let unique_tracks = self.anchors.len() as u32;
        if self.paused || unique_tracks < MDTH_MIN_EVENTS_GATE {
            return 0.0;
        }
        let span = (MDTH_RAMP_FULL_EVENTS - MDTH_MIN_EVENTS_GATE).max(1) as f32;
        let base = ((unique_tracks - MDTH_MIN_EVENTS_GATE) as f32 / span).clamp(0.0, 1.0);
        let active_poles = self
            .pole_weights
            .iter()
            .filter(|&&w| w.abs() >= 1e-6)
            .count() as f32;
        let pole_diversity = (active_poles / 3.0).clamp(0.0, 1.0);
        let has_neg = self.anchors.iter().any(|a| a.polarity < 0);
        let polarity_factor = if has_neg { 1.0 } else { 0.6 };
        (base * pole_diversity * polarity_factor).clamp(0.0, 1.0)
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Clears learned poles, bilinear transition factors, replay anchors, and event count while
    /// preserving `encoder_id_blake3` and the deterministic projection matrix.
    pub fn reset(&mut self) {
        self.event_count = 0;
        self.poles = [[0.0f32; MDTH_PROJ_DIM]; MDTH_NUM_POLES];
        self.pole_weights = [0.0f32; MDTH_NUM_POLES];
        self.bilinear_u = [[0.0f32; MDTH_BILINEAR_RANK]; MDTH_PROJ_DIM];
        self.bilinear_v = [[0.0f32; MDTH_BILINEAR_RANK]; MDTH_PROJ_DIM];
        self.anchors.clear();
    }

    #[allow(dead_code)]
    pub fn status(&self, sidecar_encoder: Option<[u8; 32]>, file_bytes: u64) -> TasteHeadStatus {
        let encoder_matched = sidecar_encoder.map_or(true, |enc| enc == self.encoder_id_blake3);
        let alpha = if encoder_matched { self.activation_alpha() } else { 0.0 };
        TasteHeadStatus {
            active: alpha > 0.0,
            paused: self.paused,
            event_count: self.event_count,
            min_events_gate: MDTH_MIN_EVENTS_GATE,
            ramp_full_events: MDTH_RAMP_FULL_EVENTS,
            alpha,
            anchor_count: self.anchors.len() as u32,
            encoder_matched,
            file_bytes,
        }
    }

    /// Projects a 256-D embedding to an L2-normalized 64-D taste vector using the quantized `i8`+`f32` matrix.
    pub fn project_256_to_64(&self, emb: &[f32; MDVC_DIM]) -> [f32; MDTH_PROJ_DIM] {
        let mut z = [0.0f32; MDTH_PROJ_DIM];
        for r in 0..MDTH_PROJ_DIM {
            let row = &self.proj_i8[r * MDVC_DIM..(r + 1) * MDVC_DIM];
            let mut acc = 0.0f32;
            for c in 0..MDVC_DIM {
                acc += (row[c] as f32) * emb[c];
            }
            z[r] = acc * self.proj_scales[r];
        }
        normalize_64(&mut z);
        z
    }

    /// Incorporates an online preference/transition event (`reward` in `[-1.0, 1.0]`).
    pub fn observe_event(
        &mut self,
        track_id_hash: [u8; 16],
        emb: &[f32; MDVC_DIM],
        prev_emb: Option<&[f32; MDVC_DIM]>,
        reward: f32,
    ) {
        if self.paused || !reward.is_finite() {
            return;
        }
        let r = reward.clamp(-1.0, 1.0);
        let z = self.project_256_to_64(emb);
        self.event_count = self.event_count.saturating_add(1);

        // 1. Update nearest or first empty preference pole (EMA with lr=0.15).
        let pole_idx = self.select_pole_for_update(&z);
        let lr = 0.15f32;
        if self.pole_weights[pole_idx].abs() < 1e-6 {
            self.poles[pole_idx] = z;
            self.pole_weights[pole_idx] = r;
        } else {
            let pole = &mut self.poles[pole_idx];
            for d in 0..MDTH_PROJ_DIM {
                pole[d] = (1.0 - lr) * pole[d] + lr * z[d];
            }
            normalize_64(pole);
            self.pole_weights[pole_idx] = ((1.0 - lr) * self.pole_weights[pole_idx] + lr * r).clamp(-1.0, 1.0);
        }

        // 2. Rank-16 bilinear transition update when previous track embedding is provided.
        if let Some(prev) = prev_emb {
            let z_prev = self.project_256_to_64(prev);
            let step = 0.04 * r;
            let k = (self.event_count as usize) % MDTH_BILINEAR_RANK;
            for d in 0..MDTH_PROJ_DIM {
                self.bilinear_u[d][k] = (self.bilinear_u[d][k] * 0.99 + step * z_prev[d]).clamp(-2.0, 2.0);
                self.bilinear_v[d][k] = (self.bilinear_v[d][k] * 0.99 + step * z[d]).clamp(-2.0, 2.0);
            }
        }

        // 3. Upsert into stratified 2,048-entry replay buffer (half positive, half negative quota).
        let polarity = if r >= 0.0 { 1i8 } else { -1i8 };
        let (z_i8, z_scale) = quantize_64(&z);
        if let Some(existing) = self.anchors.iter_mut().find(|a| a.track_id_hash == track_id_hash) {
            existing.polarity = polarity;
            existing.weight = r;
            existing.z_i8 = z_i8;
            existing.z_scale = z_scale;
        } else {
            if self.anchors.len() >= MDTH_MAX_ANCHORS {
                // Evict oldest anchor from the over-represented stratum (or oldest overall).
                let pos_count = self.anchors.iter().filter(|a| a.polarity > 0).count();
                let target_pol = if pos_count > MDTH_MAX_ANCHORS / 2 { 1i8 } else { -1i8 };
                if let Some(pos) = self.anchors.iter().position(|a| a.polarity == target_pol) {
                    self.anchors.remove(pos);
                } else {
                    self.anchors.remove(0);
                }
            }
            self.anchors.push(ReplayAnchor {
                track_id_hash,
                polarity,
                weight: r,
                z_i8,
                z_scale,
            });
        }
    }

    fn select_pole_for_update(&self, z: &[f32; MDTH_PROJ_DIM]) -> usize {
        const NOVELTY_COSINE_THRESHOLD: f32 = 0.52;
        let mut best_i = None;
        let mut best_sim = f32::NEG_INFINITY;
        let mut first_empty = None;
        for i in 0..MDTH_NUM_POLES {
            if self.pole_weights[i].abs() < 1e-6 {
                if first_empty.is_none() {
                    first_empty = Some(i);
                }
                continue;
            }
            let sim = dot_64(z, &self.poles[i]);
            if sim > best_sim {
                best_sim = sim;
                best_i = Some(i);
            }
        }
        if let Some(idx) = best_i {
            if best_sim >= NOVELTY_COSINE_THRESHOLD {
                return idx;
            }
        }
        if let Some(empty) = first_empty {
            return empty;
        }
        best_i.unwrap_or(0)
    }

    /// Scores a candidate embedding against the learned preference poles and optional transition context.
    pub fn score_candidate(
        &self,
        emb: &[f32; MDVC_DIM],
        context_emb: Option<&[f32; MDVC_DIM]>,
    ) -> TasteScoreBreakdown {
        let alpha = self.activation_alpha();
        if alpha <= 0.0 {
            return TasteScoreBreakdown {
                alpha: 0.0,
                pole_score: 0.0,
                transition_score: 0.0,
                combined_boost: 0.0,
                provenance: Vec::new(),
            };
        }

        let z = self.project_256_to_64(emb);
        let mut best_pole = 0usize;
        let mut best_pole_contrib = 0.0f32;
        let mut pole_sum = 0.0f32;
        let mut active_poles = 0usize;

        for i in 0..MDTH_NUM_POLES {
            let w = self.pole_weights[i];
            if w.abs() < 1e-6 {
                continue;
            }
            let contrib = dot_64(&z, &self.poles[i]) * w;
            pole_sum += contrib;
            active_poles += 1;
            if contrib.abs() > best_pole_contrib.abs() {
                best_pole_contrib = contrib;
                best_pole = i;
            }
        }
        let pole_score = if active_poles > 0 {
            (pole_sum / (active_poles as f32).sqrt()).clamp(-1.0, 1.0)
        } else {
            0.0
        };

        let transition_score = if let Some(ctx) = context_emb {
            let z_ctx = self.project_256_to_64(ctx);
            let mut u_proj = [0.0f32; MDTH_BILINEAR_RANK];
            let mut v_proj = [0.0f32; MDTH_BILINEAR_RANK];
            for d in 0..MDTH_PROJ_DIM {
                let za = z_ctx[d];
                let zb = z[d];
                for r in 0..MDTH_BILINEAR_RANK {
                    u_proj[r] += za * self.bilinear_u[d][r];
                    v_proj[r] += zb * self.bilinear_v[d][r];
                }
            }
            let mut bil = 0.0f32;
            for r in 0..MDTH_BILINEAR_RANK {
                bil += u_proj[r] * v_proj[r];
            }
            bil.tanh()
        } else {
            0.0
        };

        let combined_boost = alpha * (0.65 * pole_score + 0.35 * transition_score);
        let mut provenance = Vec::with_capacity(2);
        if best_pole_contrib.abs() >= 0.05 {
            provenance.push(ProvenanceChip {
                kind: "pole".into(),
                label: format!("Taste Pole #{}", best_pole + 1),
                weight: (alpha * best_pole_contrib).clamp(-1.0, 1.0),
            });
        }
        if transition_score.abs() >= 0.05 {
            provenance.push(ProvenanceChip {
                kind: "transition".into(),
                label: "Transition Flow".into(),
                weight: (alpha * transition_score).clamp(-1.0, 1.0),
            });
        }

        TasteScoreBreakdown {
            alpha,
            pole_score,
            transition_score,
            combined_boost,
            provenance,
        }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let mut buf = Vec::with_capacity(32 * 1024 + self.anchors.len() * 88);
        buf.extend_from_slice(&MDTH_MAGIC);
        buf.extend_from_slice(&MDTH_VERSION.to_le_bytes());
        buf.extend_from_slice(&self.encoder_id_blake3);
        buf.push(if self.paused { 1 } else { 0 });
        buf.extend_from_slice(&self.event_count.to_le_bytes());
        buf.extend_from_slice(&(self.anchors.len() as u32).to_le_bytes());

        for &v in &self.proj_i8 {
            buf.push(v as u8);
        }
        for &s in &self.proj_scales {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        for pole in &self.poles {
            for &x in pole {
                buf.extend_from_slice(&x.to_le_bytes());
            }
        }
        for &w in &self.pole_weights {
            buf.extend_from_slice(&w.to_le_bytes());
        }
        for row in &self.bilinear_u {
            for &x in row {
                buf.extend_from_slice(&x.to_le_bytes());
            }
        }
        for row in &self.bilinear_v {
            for &x in row {
                buf.extend_from_slice(&x.to_le_bytes());
            }
        }
        for a in &self.anchors {
            buf.extend_from_slice(&a.track_id_hash);
            buf.push(a.polarity as u8);
            buf.extend_from_slice(&a.weight.to_le_bytes());
            for &z in &a.z_i8 {
                buf.push(z as u8);
            }
            buf.extend_from_slice(&a.z_scale.to_le_bytes());
        }

        let hash = blake3::hash(&buf);
        buf.extend_from_slice(hash.as_bytes());
        if buf.len() > MDTH_MAX_FILE_BYTES {
            return Err(format!("MDTH v1 exceeds 512 KB budget: {} bytes", buf.len()));
        }
        Ok(buf)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 4 + 4 + 32 + 1 + 4 + 4 + 32 {
            return Err("MDTH file too short".into());
        }
        let payload_len = bytes.len() - 32;
        let expected = blake3::hash(&bytes[..payload_len]);
        if expected.as_bytes() != &bytes[payload_len..] {
            return Err("MDTH checksum mismatch".into());
        }
        if bytes[0..4] != MDTH_MAGIC {
            return Err("invalid MDTH magic".into());
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if version != MDTH_VERSION {
            return Err(format!("unsupported MDTH version {version}"));
        }
        let mut encoder_id_blake3 = [0u8; 32];
        encoder_id_blake3.copy_from_slice(&bytes[8..40]);
        let paused = bytes[40] != 0;
        let event_count = u32::from_le_bytes(bytes[41..45].try_into().unwrap());
        let anchor_count = u32::from_le_bytes(bytes[45..49].try_into().unwrap()) as usize;
        if anchor_count > MDTH_MAX_ANCHORS {
            return Err(format!("MDTH anchor_count {anchor_count} exceeds cap {MDTH_MAX_ANCHORS}"));
        }

        let mut o = 49usize;
        let need = |cur: usize, n: usize| -> Result<(), String> {
            if cur + n > payload_len {
                Err("truncated MDTH payload".into())
            } else {
                Ok(())
            }
        };

        let proj_len = MDTH_PROJ_DIM * MDVC_DIM;
        need(o, proj_len)?;
        let proj_i8: Vec<i8> = bytes[o..o + proj_len].iter().map(|&b| b as i8).collect();
        o += proj_len;

        need(o, MDTH_PROJ_DIM * 4)?;
        let mut proj_scales = [0.0f32; MDTH_PROJ_DIM];
        for s in &mut proj_scales {
            *s = f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
            o += 4;
        }

        need(o, MDTH_NUM_POLES * MDTH_PROJ_DIM * 4)?;
        let mut poles = [[0.0f32; MDTH_PROJ_DIM]; MDTH_NUM_POLES];
        for pole in &mut poles {
            for x in pole.iter_mut() {
                *x = f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
                o += 4;
            }
        }

        need(o, MDTH_NUM_POLES * 4)?;
        let mut pole_weights = [0.0f32; MDTH_NUM_POLES];
        for w in &mut pole_weights {
            *w = f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
            o += 4;
        }

        need(o, MDTH_PROJ_DIM * MDTH_BILINEAR_RANK * 4)?;
        let mut bilinear_u = [[0.0f32; MDTH_BILINEAR_RANK]; MDTH_PROJ_DIM];
        for row in &mut bilinear_u {
            for x in row.iter_mut() {
                *x = f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
                o += 4;
            }
        }

        need(o, MDTH_PROJ_DIM * MDTH_BILINEAR_RANK * 4)?;
        let mut bilinear_v = [[0.0f32; MDTH_BILINEAR_RANK]; MDTH_PROJ_DIM];
        for row in &mut bilinear_v {
            for x in row.iter_mut() {
                *x = f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
                o += 4;
            }
        }

        let anchor_stride = 16 + 1 + 4 + MDTH_PROJ_DIM + 4;
        need(o, anchor_count * anchor_stride)?;
        let mut anchors = Vec::with_capacity(anchor_count);
        for _ in 0..anchor_count {
            let mut track_id_hash = [0u8; 16];
            track_id_hash.copy_from_slice(&bytes[o..o + 16]);
            o += 16;
            let polarity = bytes[o] as i8;
            o += 1;
            let weight = f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
            o += 4;
            let mut z_i8 = [0i8; MDTH_PROJ_DIM];
            for z in &mut z_i8 {
                *z = bytes[o] as i8;
                o += 1;
            }
            let z_scale = f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
            o += 4;
            anchors.push(ReplayAnchor {
                track_id_hash,
                polarity,
                weight,
                z_i8,
                z_scale,
            });
        }

        Ok(Self {
            encoder_id_blake3,
            paused,
            event_count,
            proj_i8,
            proj_scales,
            poles,
            pole_weights,
            bilinear_u,
            bilinear_v,
            anchors,
        })
    }

    #[allow(dead_code)]
    pub fn save(&self, path: &Path) -> Result<usize, String> {
        let safe_path = crate::paths::assert_writable(&path.to_string_lossy())?;
        let bytes = self.to_bytes()?;
        if let Some(parent) = safe_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut f = File::create(&safe_path).map_err(|e| format!("create MDTH {}: {e}", safe_path.display()))?;
        f.write_all(&bytes).map_err(|e| e.to_string())?;
        Ok(bytes.len())
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let mut f = File::open(path).map_err(|e| format!("open MDTH {}: {e}", path.display()))?;
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        Self::from_bytes(&bytes)
    }
}

fn init_quantized_projection(seed: u64) -> (Vec<i8>, [f32; MDTH_PROJ_DIM]) {
    let mut x = seed ^ 0xA076_1D64_78BD_642F;
    let mut proj_i8 = vec![0i8; MDTH_PROJ_DIM * MDVC_DIM];
    let mut scales = [0.0f32; MDTH_PROJ_DIM];
    for r in 0..MDTH_PROJ_DIM {
        let mut row = [0.0f32; MDVC_DIM];
        let mut max_abs = 0.0f32;
        for c in 0..MDVC_DIM {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let v = (((x >> 40) as u32) as f32 / ((1u32 << 24) as f32)) * 2.0 - 1.0;
            row[c] = v;
            if v.abs() > max_abs {
                max_abs = v.abs();
            }
        }
        let scale = (max_abs / 127.0).max(1e-6);
        scales[r] = scale / (MDVC_DIM as f32).sqrt();
        let inv = 1.0 / scale;
        for c in 0..MDVC_DIM {
            proj_i8[r * MDVC_DIM + c] = (row[c] * inv).round().clamp(-127.0, 127.0) as i8;
        }
    }
    (proj_i8, scales)
}

fn normalize_64(v: &mut [f32; MDTH_PROJ_DIM]) {
    let mut sum = 0.0f32;
    for &x in v.iter() {
        sum += x * x;
    }
    if sum.is_finite() && sum > 1e-12 {
        let inv = sum.sqrt().recip();
        for x in v.iter_mut() {
            *x *= inv;
        }
    }
}

fn dot_64(a: &[f32; MDTH_PROJ_DIM], b: &[f32; MDTH_PROJ_DIM]) -> f32 {
    let mut s = 0.0f32;
    for i in 0..MDTH_PROJ_DIM {
        s += a[i] * b[i];
    }
    s
}

fn quantize_64(z: &[f32; MDTH_PROJ_DIM]) -> ([i8; MDTH_PROJ_DIM], f32) {
    let mut max_abs = 0.0f32;
    for &x in z {
        if x.abs() > max_abs {
            max_abs = x.abs();
        }
    }
    let scale = (max_abs / 127.0).max(1e-6);
    let inv = 1.0 / scale;
    let mut out = [0i8; MDTH_PROJ_DIM];
    for i in 0..MDTH_PROJ_DIM {
        out[i] = (z[i] * inv).round().clamp(-127.0, 127.0) as i8;
    }
    (out, scale)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::smart_crate::track_id_blake3_128;
    use crate::db::vector_sidecar::normalize_256;

    fn make_emb(seed: u64) -> [f32; MDVC_DIM] {
        let mut x = seed ^ 0x1234_5678_9ABC_DEF0;
        let mut v = [0.0f32; MDVC_DIM];
        for e in &mut v {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *e = (((x >> 40) as u32) as f32 / ((1u32 << 24) as f32)) * 2.0 - 1.0;
        }
        normalize_256(&mut v);
        v
    }

    #[test]
    fn mdth_event_gate_ramp_pause_reset_and_budget() {
        let enc = *blake3::hash(b"clap-htsat-256-v1").as_bytes();
        let mut head = MdthTasteHead::new(enc);

        let pos = make_emb(1);
        let ctx = make_emb(2);

        // Single-album / repeated-track guard: 40 listens on 12 unique tracks stay gated (alpha == 0.0)
        // and cluster into 1 pole rather than filling all 8 poles.
        for i in 0..40u32 {
            head.observe_event(track_id_blake3_128(&format!("album{}", i % 12)), &pos, Some(&ctx), 1.0);
        }
        assert_eq!(head.anchors.len(), 12);
        assert_eq!(head.activation_alpha(), 0.0);
        assert_eq!(head.score_candidate(&pos, Some(&ctx)).combined_boost, 0.0);
        let active_poles = head.pole_weights.iter().filter(|&&w| w.abs() >= 1e-6).count();
        assert_eq!(active_poles, 1, "similar tracks must cluster into a single pole");

        // Reach 100 unique tracks across >=3 poles, positive-only -> capped at 0.6.
        head.reset();
        for i in 0..100u32 {
            let emb = make_emb((i % 5) as u64 + 100);
            head.observe_event(track_id_blake3_128(&format!("p{i}")), &emb, Some(&ctx), 1.0);
        }
        assert!((head.activation_alpha() - 0.6).abs() < 1e-5, "positive-only alpha={}", head.activation_alpha());

        // Add one negative anchor -> full 1.0 alpha, positive boost + provenance chips.
        let neg_emb = make_emb(999);
        head.observe_event(track_id_blake3_128("neg0"), &neg_emb, None, -1.0);
        assert!((head.activation_alpha() - 1.0).abs() < 1e-5, "diverse alpha={}", head.activation_alpha());
        let bd = head.score_candidate(&make_emb(100), Some(&ctx));
        assert!(bd.combined_boost > 0.0);
        assert!(!bd.provenance.is_empty());

        // Pause -> alpha == 0.0
        head.set_paused(true);
        assert_eq!(head.activation_alpha(), 0.0);
        head.set_paused(false);
        assert!((head.activation_alpha() - 1.0).abs() < 1e-5);

        // Full 2,048 anchors roundtrip must stay strictly < 512 KB.
        for i in 100..2_200u32 {
            let r = if i % 2 == 0 { 0.8 } else { -0.8 };
            head.observe_event(track_id_blake3_128(&format!("a{i}")), &make_emb(i as u64 + 10), None, r);
        }
        assert_eq!(head.anchors.len(), MDTH_MAX_ANCHORS);
        let bytes = head.to_bytes().unwrap();
        assert!(bytes.len() < MDTH_MAX_FILE_BYTES, "MDTH size {} >= 512 KB", bytes.len());
        let decoded = MdthTasteHead::from_bytes(&bytes).unwrap();
        assert_eq!(decoded.anchors.len(), MDTH_MAX_ANCHORS);
        assert_eq!(decoded.encoder_id_blake3, enc);

        // Reset clears learned state & event_count.
        head.reset();
        assert_eq!(head.event_count, 0);
        assert!(head.anchors.is_empty());
        assert_eq!(head.activation_alpha(), 0.0);
    }
}
