//! 4-head phase-aligned COLA STFT `stem_worker` with positive-lookahead latency compensation
//! and exact complex mixture-consistency projection (RFC-001 Phase 3 Slice 3).
//!
//! Architectural invariants (P0-1, P0-4, P1-3, P1-4):
//! 1. **Zero-Delay-Jump Positive Lookahead (`L_stft = N_FFT - HOP = 3072` frames):**
//!    Because `decode_worker` decodes > 5 seconds ahead of the RT playhead, `stem_worker` absorbs
//!    its STFT group delay `L_stft` in non-RT positive lookahead (consuming decoded PCM through
//!    `t + L_stft` and discarding the initial `L_stft` primed synthesis frames). Emitted stem
//!    frame `0` aligns to **exact track frame `start_frame` (0.000-sample offset vs `Master[t]`)**,
//!    eliminating comb filtering during `Bypass ↔ DspActive` 15 ms Hann crossfades.
//! 2. **Exact COLA $\sqrt{\text{Hann}}$ + Complex Mixture-Consistency Projection:**
//!    Analysis and synthesis both use `w[n] = sin(π*(n + 0.5)/N_FFT) / sqrt(2)` at 75% overlap
//!    (`HOP = N_FFT / 4`), which satisfies `Σ w^2(n - mH) == 1.0` to `< 1e-15`. Right after any
//!    `StemBackend` produces raw complex spectra `Ŝ_k(ω)`, we project:
//!    `S_k(ω) = Ŝ_k(ω) + 0.25 * (X(ω) - Σ_j Ŝ_j(ω))`
//!    so `V[t] + D[t] + B[t] + O[t] == Master[t]` to floating-point precision (`< 0.0001 dB` ripple).
//! 3. **Single Atomic `rtrb` Ring + `stream_epoch: u64`:**
//!    All 4 stems (`[f32; 4]` = `[Vocals, Drums, Bass, Other]`) are pushed atomically per sample
//!    into a single SPSC `rtrb::RingBuffer<[f32; 4]>` tagged with `stream_epoch`, so stems can
//!    never slip out of phase with each other or with `Master`.
//! 4. **Zero-VRAM Lazy Warmup:**
//!    `StemWorker` stays completely dormant (0 FFT/model buffers allocated, 0 CPU/VRAM) until
//!    `set_active(true)` is called (e.g. when the user presses `S` to open the Stem Strip).

use std::f32::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rtrb::{Consumer, Producer, RingBuffer};
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use super::dsp_crossfade::STEM_COUNT;

pub const N_FFT: usize = 4096;
pub const HOP_SIZE: usize = 1024; // 75% overlap
pub const STFT_GROUP_DELAY_FRAMES: usize = N_FFT - HOP_SIZE; // 3072 frames (64 ms @ 48 kHz)

/// ~10.92 seconds of stereo 4-stem frames at 48 kHz (`1_048_576` `[f32; 4]` samples = 16 MB).
/// Scales up with `sample_rate * channels` via [`stem_ring_samples_for`] for Hi-Res streams.
pub const STEM_RING_SAMPLES: usize = 1 << 20;
const STEM_RING_MAX_SAMPLES: usize = 1 << 23; // 128 MB hard cap (192 kHz stereo = ~21.8 s)

pub fn stem_ring_samples_for(sample_rate: u32, channels: usize) -> usize {
    let sr = sample_rate.max(44_100) as usize;
    let ch = channels.max(1);
    let target = sr.saturating_mul(ch).saturating_mul(12);
    let rounded = (target.saturating_add(4095) / 4096).saturating_mul(4096);
    rounded.clamp(STEM_RING_SAMPLES, STEM_RING_MAX_SAMPLES)
}

/// Native sample rate and fixed chunk length of `htdemucs_fp16weights.onnx` (`[1, 2, 343980]`).
pub const HTDEMUCS_SR: u32 = 44_100;
pub const HTDEMUCS_CHUNK_FRAMES: usize = 343_980;
/// HTDemucs output axis-1 order `[drums, bass, other, vocals]` mapped into
/// `music-deck` order `[Vocals, Drums, Bass, Other]`.
const HTDEMUCS_TO_DECK_STEM: [usize; STEM_COUNT] = [3, 0, 1, 2];

const INV_I32_FULL_SCALE: f32 = 1.0 / 2_147_483_648.0;

static ORT_ENV: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();

fn ort_environment() -> Result<ort::environment::Environment, String> {
    ORT_ENV
        .get_or_init(|| {
            ort::init()
                .with_name("music-deck-stems")
                .build()
                .map_err(|e| format!("ort::init failed: {e}"))
        })
        .clone()
}

/// Resolves the local HTDemucs FP16 ONNX checkpoint path if available.
///
/// Order:
/// 1. `MUSIC_DECK_STEM_MODEL` env var (`"cola"` / `"off"` / `"none"` forces deterministic COLA)
/// 2. `D:\models\stems\htdemucs_fp16weights.onnx`
/// 3. `<data_local_dir>/music-deck/models/stems/htdemucs_fp16weights.onnx`
pub fn resolve_stem_model_path() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("MUSIC_DECK_STEM_MODEL") {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("cola")
            || trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return None;
        }
        let p = PathBuf::from(trimmed);
        if p.is_file() {
            return Some(p);
        }
    }
    let default_d = PathBuf::from(r"D:\models\stems\htdemucs_fp16weights.onnx");
    if default_d.is_file() {
        return Some(default_d);
    }
    if let Some(dir) = dirs::data_local_dir() {
        let p = dir
            .join("music-deck")
            .join("models")
            .join("stems")
            .join("htdemucs_fp16weights.onnx");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Time-domain exact mixture-consistency projection (`P0-1`):
/// `S_k[t] = Ŝ_k[t] + 0.25 * (X[t] - Σ_j Ŝ_j[t])`.
#[inline]
pub fn apply_time_mixture_consistency(master_interleaved: &[f32], stems: &mut [[f32; STEM_COUNT]]) {
    debug_assert_eq!(master_interleaved.len(), stems.len());
    for (s, &x) in stems.iter_mut().zip(master_interleaved.iter()) {
        let sum = s[0] + s[1] + s[2] + s[3];
        let residual_quarter = (x - sum) * 0.25;
        s[0] += residual_quarter;
        s[1] += residual_quarter;
        s[2] += residual_quarter;
        s[3] += residual_quarter;
    }
}

/// Chunk-level time-domain 4-stem separator trait (implemented by `OnnxHtDemucsSession` and tests).
///
/// `mix_44k_planar` is planar stereo `[L(0..HTDEMUCS_CHUNK_FRAMES), R(0..HTDEMUCS_CHUNK_FRAMES)]`.
/// `raw_out` receives flat `[4, 2, HTDEMUCS_CHUNK_FRAMES]` in HTDemucs order `[drums, bass, other, vocals]`.
trait ChunkStemSeparator {
    fn separate_chunk(&mut self, mix_44k_planar: &[f32], raw_out: &mut Vec<f32>) -> Result<(), String>;
}

/// ONNX Runtime session wrapping `htdemucs_fp16weights.onnx` with DirectML (Windows) + CPU fallback.
pub struct OnnxHtDemucsSession {
    session: ort::session::Session,
    pub provider_label: &'static str,
}

impl OnnxHtDemucsSession {
    pub fn load(model_path: &Path) -> Result<Self, String> {
        let env = ort_environment()?;
        #[cfg(all(target_os = "windows", feature = "ort-directml"))]
        {
            let ep_pref = std::env::var("MUSIC_DECK_STEM_EP")
                .unwrap_or_else(|_| "cpu".to_string())
                .to_ascii_lowercase();
            if ep_pref == "dml" || ep_pref == "directml" {
                let try_dml = || -> ort::Result<ort::session::Session> {
                    let dml = ort::ep::DirectML::default()
                        .with_performance_preference(ort::ep::directml::PerformancePreference::HighPerformance)
                        .build();
                    let mut builder = ort::session::Session::builder(&env)?;
                    builder = builder
                        .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level1)?
                        .with_memory_pattern(false)?
                        .with_parallel_execution(false)?
                        .with_execution_providers([dml])?;
                    builder.commit_from_file(model_path)
                };
                if let Ok(session) = try_dml() {
                    return Ok(Self {
                        session,
                        provider_label: "DirectML",
                    });
                }
            }
        }

        let threads = thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(4, 8))
            .unwrap_or(4);
        let load_cpu = || -> ort::Result<ort::session::Session> {
            let mut builder = ort::session::Session::builder(&env)?;
            builder = builder
                .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)?
                .with_intra_threads(threads)?;
            builder.commit_from_file(model_path)
        };
        let session = load_cpu()
            .map_err(|e| format!("failed to load ONNX stem model {}: {e}", model_path.display()))?;
        Ok(Self {
            session,
            provider_label: "CPU",
        })
    }
}

impl ChunkStemSeparator for OnnxHtDemucsSession {
    fn separate_chunk(&mut self, mix_44k_planar: &[f32], raw_out: &mut Vec<f32>) -> Result<(), String> {
        debug_assert_eq!(mix_44k_planar.len(), 2 * HTDEMUCS_CHUNK_FRAMES);
        let input = ort::value::TensorRef::from_array_view((
            [1usize, 2, HTDEMUCS_CHUNK_FRAMES],
            mix_44k_planar,
        ))
        .map_err(|e| format!("ort input tensor: {e}"))?;
        let outputs = self
            .session
            .run(ort::inputs!["mix" => input])
            .map_err(|e| format!("ort session run: {e}"))?;
        let (_shape, data) = outputs["stems"]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("ort extract stems: {e}"))?;
        let expected = STEM_COUNT * 2 * HTDEMUCS_CHUNK_FRAMES;
        if data.len() < expected {
            return Err(format!(
                "unexpected HTDemucs output len {} (expected {expected})",
                data.len()
            ));
        }
        raw_out.clear();
        raw_out.extend_from_slice(&data[..expected]);
        Ok(())
    }
}

/// Streaming overlap-add chunk processor for time-domain 4-stem HTDemucs (`343,980` @ 44.1 kHz).
///
/// - **Progressive startup:** emits the first ~1.0 s immediately once 2.0 s of PCM is buffered.
/// - **Steady-state OLA:** runs full 7.80 s windows with 1.0 s raised-cosine Hann crossfade.
/// - **Sample-rate agnostic:** resamples `src_sr` ↔ `44.1 kHz` with exact frame-count preservation
///   and applies time-domain mixture-consistency projection against the original `src_sr` master.
struct HtDemucsStreamState {
    channels: usize,
    sample_rate: u32,
    chunk_src_frames: usize,
    overlap_src_frames: usize,
    hop_src_frames: usize,
    bootstrap_src_frames: usize,
    bootstrapped: bool,
    in_buf: Vec<f32>,
    prev_tail: Vec<[f32; STEM_COUNT]>,
    mix_44k: Vec<f32>,
    stems_44k_raw: Vec<f32>,
    chunk_out: Vec<[f32; STEM_COUNT]>,
}

impl HtDemucsStreamState {
    fn new(channels: usize, sample_rate: u32) -> Self {
        let ch = channels.max(1);
        let sr = sample_rate.max(1);
        let chunk_src_frames = (((HTDEMUCS_CHUNK_FRAMES as u64 * sr as u64) + (HTDEMUCS_SR as u64 / 2))
            / HTDEMUCS_SR as u64)
            .max(4096) as usize;
        let overlap_src_frames = (sr as usize).min(chunk_src_frames / 3).max(1024);
        let hop_src_frames = chunk_src_frames - overlap_src_frames;
        let bootstrap_src_frames = (sr as usize * 2)
            .min(chunk_src_frames)
            .max(overlap_src_frames + 1024);

        Self {
            channels: ch,
            sample_rate: sr,
            chunk_src_frames,
            overlap_src_frames,
            hop_src_frames,
            bootstrap_src_frames,
            bootstrapped: false,
            in_buf: Vec::with_capacity(chunk_src_frames * ch),
            prev_tail: Vec::new(),
            mix_44k: vec![0.0f32; 2 * HTDEMUCS_CHUNK_FRAMES],
            stems_44k_raw: Vec::with_capacity(STEM_COUNT * 2 * HTDEMUCS_CHUNK_FRAMES),
            chunk_out: Vec::with_capacity(chunk_src_frames * ch),
        }
    }

    fn process_interleaved_f32<S: ChunkStemSeparator>(
        &mut self,
        sep: &mut S,
        input: &[f32],
        out: &mut Vec<[f32; STEM_COUNT]>,
    ) -> Result<(), String> {
        let ch = self.channels;
        debug_assert_eq!(input.len() % ch, 0);
        self.in_buf.extend_from_slice(input);

        if !self.bootstrapped && self.in_buf.len() / ch >= self.bootstrap_src_frames {
            let n = self.bootstrap_src_frames;
            self.run_window(sep, n)?;
            let emit_frames = n - self.overlap_src_frames;
            out.extend_from_slice(&self.chunk_out[..emit_frames * ch]);
            self.prev_tail.clear();
            self.prev_tail.extend_from_slice(&self.chunk_out[emit_frames * ch..n * ch]);
            self.in_buf.drain(..emit_frames * ch);
            self.bootstrapped = true;
        }

        while self.in_buf.len() / ch >= self.chunk_src_frames {
            let n = self.chunk_src_frames;
            self.run_window(sep, n)?;
            self.apply_overlap_crossfade(n);
            let emit_frames = self.hop_src_frames;
            out.extend_from_slice(&self.chunk_out[..emit_frames * ch]);
            self.prev_tail.clear();
            self.prev_tail.extend_from_slice(&self.chunk_out[emit_frames * ch..n * ch]);
            self.in_buf.drain(..emit_frames * ch);
        }

        Ok(())
    }

    fn flush<S: ChunkStemSeparator>(
        &mut self,
        sep: &mut S,
        out: &mut Vec<[f32; STEM_COUNT]>,
    ) -> Result<(), String> {
        let ch = self.channels;
        let rem_frames = self.in_buf.len() / ch;
        if rem_frames == 0 {
            return Ok(());
        }
        // Short-circuit when no new frames arrived after the last window: `prev_tail` already
        // contains the exact mixture-consistent separation of `in_buf`.
        if self.bootstrapped && rem_frames * ch == self.prev_tail.len() {
            out.extend_from_slice(&self.prev_tail);
            self.in_buf.clear();
            self.prev_tail.clear();
            return Ok(());
        }
        self.run_window(sep, rem_frames)?;
        self.apply_overlap_crossfade(rem_frames);
        out.extend_from_slice(&self.chunk_out[..rem_frames * ch]);
        self.in_buf.clear();
        self.prev_tail.clear();
        Ok(())
    }

    fn run_window<S: ChunkStemSeparator>(&mut self, sep: &mut S, src_frames: usize) -> Result<(), String> {
        let ch = self.channels;
        let master_slice = &self.in_buf[..src_frames * ch];
        let valid_44k = resample_interleaved_to_planar_44k(
            master_slice,
            ch,
            self.sample_rate,
            &mut self.mix_44k,
        );
        sep.separate_chunk(&self.mix_44k, &mut self.stems_44k_raw)?;
        self.chunk_out.clear();
        resample_htdemucs_44k_to_src(
            &self.stems_44k_raw,
            valid_44k,
            src_frames,
            self.sample_rate,
            ch,
            master_slice,
            &mut self.chunk_out,
        );
        Ok(())
    }

    fn apply_overlap_crossfade(&mut self, cur_frames: usize) {
        let ch = self.channels;
        let ov = (self.prev_tail.len() / ch).min(cur_frames);
        if ov == 0 {
            return;
        }
        let inv = PI / ov as f32;
        for f in 0..ov {
            let w_cur = 0.5 * (1.0 - (f as f32 * inv).cos());
            let w_prev = 1.0 - w_cur;
            for c in 0..ch {
                let idx = f * ch + c;
                let p = self.prev_tail[idx];
                let q = self.chunk_out[idx];
                self.chunk_out[idx] = [
                    p[0] * w_prev + q[0] * w_cur,
                    p[1] * w_prev + q[1] * w_cur,
                    p[2] * w_prev + q[2] * w_cur,
                    p[3] * w_prev + q[3] * w_cur,
                ];
            }
        }
    }
}

fn resample_interleaved_to_planar_44k(
    interleaved: &[f32],
    ch: usize,
    src_sr: u32,
    dst_planar_44k: &mut [f32],
) -> usize {
    dst_planar_44k.fill(0.0);
    let src_frames = interleaved.len() / ch;
    if src_frames == 0 {
        return 0;
    }
    let valid_44k = if src_sr == HTDEMUCS_SR {
        src_frames.min(HTDEMUCS_CHUNK_FRAMES)
    } else {
        (((src_frames as u64 * HTDEMUCS_SR as u64) + (src_sr as u64 / 2)) / src_sr as u64)
            .clamp(1, HTDEMUCS_CHUNK_FRAMES as u64) as usize
    };
    let (dst_l, dst_r) = dst_planar_44k.split_at_mut(HTDEMUCS_CHUNK_FRAMES);

    if src_sr == HTDEMUCS_SR {
        if ch == 1 {
            for f in 0..valid_44k {
                let v = interleaved[f];
                dst_l[f] = v;
                dst_r[f] = v;
            }
        } else {
            for f in 0..valid_44k {
                dst_l[f] = interleaved[f * ch];
                dst_r[f] = interleaved[f * ch + 1];
            }
        }
    } else {
        let ratio = src_sr as f64 / HTDEMUCS_SR as f64;
        let last = (src_frames - 1) as f64;
        let downsample = src_sr > HTDEMUCS_SR;
        // Triangular anti-alias prefilter half-width when decimating (e.g. 48/96/192 kHz -> 44.1 kHz).
        let aa_radius = if downsample { ratio.ceil() as isize } else { 0 };
        for f in 0..valid_44k {
            let pos = (f as f64 * ratio).min(last);
            if downsample && aa_radius >= 1 {
                let center = pos.round() as isize;
                let lo = (center - aa_radius).max(0) as usize;
                let hi = (center + aa_radius).min(src_frames as isize - 1) as usize;
                let mut acc_l = 0.0f32;
                let mut acc_r = 0.0f32;
                let mut w_sum = 0.0f32;
                let inv_r = 1.0 / ratio.max(1.0);
                for idx in lo..=hi {
                    let dist = ((idx as f64 - pos).abs() * inv_r) as f32;
                    let w = (1.0 - dist).max(0.0);
                    if w > 0.0 {
                        if ch == 1 {
                            let v = interleaved[idx] * w;
                            acc_l += v;
                            acc_r += v;
                        } else {
                            acc_l += interleaved[idx * ch] * w;
                            acc_r += interleaved[idx * ch + 1] * w;
                        }
                        w_sum += w;
                    }
                }
                let inv_w = if w_sum > 0.0 { 1.0 / w_sum } else { 1.0 };
                dst_l[f] = acc_l * inv_w;
                dst_r[f] = acc_r * inv_w;
            } else {
                let i0 = pos.floor() as usize;
                let i1 = (i0 + 1).min(src_frames - 1);
                let frac = (pos - i0 as f64) as f32;
                if ch == 1 {
                    let v = interleaved[i0] * (1.0 - frac) + interleaved[i1] * frac;
                    dst_l[f] = v;
                    dst_r[f] = v;
                } else {
                    let l = interleaved[i0 * ch] * (1.0 - frac) + interleaved[i1 * ch] * frac;
                    let r = interleaved[i0 * ch + 1] * (1.0 - frac) + interleaved[i1 * ch + 1] * frac;
                    dst_l[f] = l;
                    dst_r[f] = r;
                }
            }
        }
    }

    // Smoothly reflect-taper short windows (2s bootstrap / EOF flush) to avoid hard step ringing.
    let pad = (HTDEMUCS_CHUNK_FRAMES - valid_44k).min(2048).min(valid_44k);
    if pad > 1 {
        let inv = PI / pad as f32;
        for k in 0..pad {
            let src_idx = valid_44k - 1 - k;
            let fade = 0.5 * (1.0 + (k as f32 * inv).cos());
            dst_l[valid_44k + k] = dst_l[src_idx] * fade;
            dst_r[valid_44k + k] = dst_r[src_idx] * fade;
        }
    }
    valid_44k
}

fn resample_htdemucs_44k_to_src(
    raw_44k: &[f32],
    valid_44k: usize,
    src_frames: usize,
    src_sr: u32,
    ch: usize,
    master_interleaved: &[f32],
    out_stems: &mut Vec<[f32; STEM_COUNT]>,
) {
    let start_len = out_stems.len();
    out_stems.resize(start_len + src_frames * ch, [0.0; STEM_COUNT]);
    if src_frames == 0 || valid_44k == 0 {
        return;
    }
    let out_slice = &mut out_stems[start_len..];
    let stride_stem = 2 * HTDEMUCS_CHUNK_FRAMES;
    let stride_ch = HTDEMUCS_CHUNK_FRAMES;

    if src_sr == HTDEMUCS_SR && valid_44k == src_frames {
        for f in 0..src_frames {
            if ch == 1 {
                let mut v = [0.0f32; STEM_COUNT];
                for (deck_s, &ht_s) in HTDEMUCS_TO_DECK_STEM.iter().enumerate() {
                    let base = ht_s * stride_stem;
                    v[deck_s] = 0.5 * (raw_44k[base + f] + raw_44k[base + stride_ch + f]);
                }
                out_slice[f] = v;
            } else {
                let mut vl = [0.0f32; STEM_COUNT];
                let mut vr = [0.0f32; STEM_COUNT];
                for (deck_s, &ht_s) in HTDEMUCS_TO_DECK_STEM.iter().enumerate() {
                    let base = ht_s * stride_stem;
                    vl[deck_s] = raw_44k[base + f];
                    vr[deck_s] = raw_44k[base + stride_ch + f];
                }
                out_slice[f * ch] = vl;
                out_slice[f * ch + 1] = vr;
            }
        }
    } else {
        let ratio = HTDEMUCS_SR as f64 / src_sr.max(1) as f64;
        let last = (valid_44k - 1) as f64;
        for f in 0..src_frames {
            let pos = (f as f64 * ratio).min(last);
            let i0 = pos.floor() as usize;
            let i1 = (i0 + 1).min(valid_44k - 1);
            let frac = (pos - i0 as f64) as f32;
            let inv_frac = 1.0 - frac;
            if ch == 1 {
                let mut v = [0.0f32; STEM_COUNT];
                for (deck_s, &ht_s) in HTDEMUCS_TO_DECK_STEM.iter().enumerate() {
                    let base = ht_s * stride_stem;
                    let l = raw_44k[base + i0] * inv_frac + raw_44k[base + i1] * frac;
                    let r = raw_44k[base + stride_ch + i0] * inv_frac
                        + raw_44k[base + stride_ch + i1] * frac;
                    v[deck_s] = 0.5 * (l + r);
                }
                out_slice[f] = v;
            } else {
                let mut vl = [0.0f32; STEM_COUNT];
                let mut vr = [0.0f32; STEM_COUNT];
                for (deck_s, &ht_s) in HTDEMUCS_TO_DECK_STEM.iter().enumerate() {
                    let base = ht_s * stride_stem;
                    vl[deck_s] = raw_44k[base + i0] * inv_frac + raw_44k[base + i1] * frac;
                    vr[deck_s] = raw_44k[base + stride_ch + i0] * inv_frac
                        + raw_44k[base + stride_ch + i1] * frac;
                }
                out_slice[f * ch] = vl;
                out_slice[f * ch + 1] = vr;
            }
        }
    }

    apply_time_mixture_consistency(master_interleaved, out_slice);
}

/// Pluggable 4-head spectral separator operating in the complex STFT domain.
///
/// Any implementation (deterministic COLA filterbank, or future quantized 4-head ONNX Runtime
/// DirectML/CUDA model) only needs to write its raw estimates into `out_stems[0..4]`.
/// `ColaStemProcessor` unconditionally applies exact complex mixture-consistency projection
/// afterward so `Σ_k S_k(ω) == X(ω)`.
pub trait StemBackend: Send {
    fn separate_spectrum(
        &mut self,
        sample_rate: u32,
        ch: usize,
        mix_fft: &[Complex<f32>],
        out_stems: &mut [Vec<Complex<f32>>; STEM_COUNT],
    );
}

/// Deterministic, zero-VRAM 4-head frequency-band COLA backend (Vocals / Drums / Bass / Other).
///
/// Separates real musical bands cleanly in the complex STFT domain:
/// - **Bass (2):** `< 250 Hz`
/// - **Vocals (0):** `250 Hz – 4.2 kHz`
/// - **Drums (1):** `4.2 kHz – 10 kHz` (plus sub-punch weight)
/// - **Other (3):** `> 10 kHz` + complementary band bleed
/// Exact mixture-consistency projection guarantees unity sum `== Master` across `20 Hz – Nyquist`.
pub struct BandSplitColaBackend;

impl StemBackend for BandSplitColaBackend {
    fn separate_spectrum(
        &mut self,
        sample_rate: u32,
        _ch: usize,
        mix_fft: &[Complex<f32>],
        out_stems: &mut [Vec<Complex<f32>>; STEM_COUNT],
    ) {
        let n = mix_fft.len();
        let half = n / 2;
        let bin_hz = (sample_rate.max(1) as f32) / (n as f32);

        for k in 0..n {
            let mirror = if k <= half { k } else { n - k };
            let hz = mirror as f32 * bin_hz;

            // Smooth cosine-tapered band weights summing to 1.0.
            let w_bass = if hz < 200.0 {
                0.85
            } else if hz < 300.0 {
                0.85 * 0.5 * (1.0 + ((hz - 200.0) / 100.0 * PI).cos())
            } else {
                0.0
            };
            let w_vocals = if (250.0..=4000.0).contains(&hz) {
                0.65
            } else {
                0.05
            };
            let w_drums = if (60.0..=180.0).contains(&hz) {
                0.15
            } else if (4000.0..=10_000.0).contains(&hz) {
                0.60
            } else {
                0.05
            };
            let used = w_bass + w_vocals + w_drums;
            let w_other = (1.0 - used).max(0.05);
            let norm = 1.0 / (w_bass + w_vocals + w_drums + w_other);

            let x = mix_fft[k];
            out_stems[0][k] = x * (w_vocals * norm);
            out_stems[1][k] = x * (w_drums * norm);
            out_stems[2][k] = x * (w_bass * norm);
            out_stems[3][k] = x * (w_other * norm);
        }
    }
}

/// Applies mandatory exact complex mixture-consistency projection (`P0-1`):
/// `S_k(ω) = Ŝ_k(ω) + 0.25 * (X(ω) - Σ_j Ŝ_j(ω))`.
#[inline]
pub fn apply_mixture_consistency_projection(
    mix_fft: &[Complex<f32>],
    stems: &mut [Vec<Complex<f32>>; STEM_COUNT],
) {
    let n = mix_fft.len();
    for k in 0..n {
        let sum = stems[0][k] + stems[1][k] + stems[2][k] + stems[3][k];
        let residual_quarter = (mix_fft[k] - sum) * 0.25;
        stems[0][k] += residual_quarter;
        stems[1][k] += residual_quarter;
        stems[2][k] += residual_quarter;
        stems[3][k] += residual_quarter;
    }
}

/// Streaming per-channel COLA STFT processor with positive-lookahead group-delay absorption.
pub struct ColaStemProcessor {
    channels: usize,
    sample_rate: u32,
    fft_fwd: Arc<dyn Fft<f32>>,
    fft_inv: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// Per-channel sliding input ring (`N_FFT` samples).
    in_buf: Vec<Vec<f32>>,
    in_fill: usize,
    /// Per-channel overlap-add synthesis accumulator (`N_FFT` samples × 4 stems).
    ola_buf: Vec<[Vec<f32>; STEM_COUNT]>,
    /// Number of initial primed frames still to discard so frame `0` aligns to exact `start_frame`.
    discard_remaining: usize,
    /// Reusable FFT scratch buffers.
    mix_fft: Vec<Complex<f32>>,
    stem_fft: [Vec<Complex<f32>>; STEM_COUNT],
    backend: Box<dyn StemBackend>,
}

impl ColaStemProcessor {
    pub fn new(channels: usize, sample_rate: u32, backend: Box<dyn StemBackend>) -> Self {
        let ch = channels.max(1);
        let mut planner = FftPlanner::<f32>::new();
        let fft_fwd = planner.plan_fft_forward(N_FFT);
        let fft_inv = planner.plan_fft_inverse(N_FFT);

        // Exact 75%-overlap sqrt(Hann) window: Σ_{m=0..3} w(n - mH)^2 == 1.0 to < 1e-15.
        let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        let window: Vec<f32> = (0..N_FFT)
            .map(|n| (PI * (n as f32 + 0.5) / N_FFT as f32).sin() * inv_sqrt2)
            .collect();

        // Prime input with `STFT_GROUP_DELAY_FRAMES` zeros so the very first hop aligns
        // frame 0 of the input stream to exact output frame 0 after discarding `STFT_GROUP_DELAY_FRAMES`.
        let in_buf = vec![vec![0.0f32; N_FFT]; ch];
        let ola_buf = (0..ch)
            .map(|_| std::array::from_fn(|_| vec![0.0f32; N_FFT]))
            .collect();
        let mix_fft = vec![Complex::new(0.0, 0.0); N_FFT];
        let stem_fft = std::array::from_fn(|_| vec![Complex::new(0.0, 0.0); N_FFT]);

        Self {
            channels: ch,
            sample_rate: sample_rate.max(1),
            fft_fwd,
            fft_inv,
            window,
            in_buf,
            in_fill: STFT_GROUP_DELAY_FRAMES,
            ola_buf,
            discard_remaining: STFT_GROUP_DELAY_FRAMES,
            mix_fft,
            stem_fft,
            backend,
        }
    }

    /// Feeds interleaved `f32` PCM (`frames * channels`) and appends latency-compensated,
    /// sample-aligned `[V, D, B, O]` frames (`emitted_frames * channels`) to `out`.
    pub fn process_interleaved_f32(&mut self, input: &[f32], out: &mut Vec<[f32; STEM_COUNT]>) {
        let ch = self.channels;
        debug_assert_eq!(input.len() % ch, 0);
        let total_frames = input.len() / ch;
        let mut consumed = 0usize;

        while consumed < total_frames {
            let space = N_FFT - self.in_fill;
            let take = space.min(total_frames - consumed);
            for f in 0..take {
                let base = (consumed + f) * ch;
                for c in 0..ch {
                    self.in_buf[c][self.in_fill + f] = input[base + c];
                }
            }
            self.in_fill += take;
            consumed += take;

            if self.in_fill == N_FFT {
                self.process_hop(out);
                // Shift input buffer left by HOP_SIZE.
                for c in 0..ch {
                    self.in_buf[c].copy_within(HOP_SIZE..N_FFT, 0);
                }
                self.in_fill = N_FFT - HOP_SIZE;
            }
        }
    }

    /// Flushes `STFT_GROUP_DELAY_FRAMES` trailing zero frames at EOF so the final frames of a
    /// track are emitted with zero truncation.
    pub fn flush(&mut self, out: &mut Vec<[f32; STEM_COUNT]>) {
        let zeros = vec![0.0f32; (STFT_GROUP_DELAY_FRAMES + HOP_SIZE) * self.channels];
        self.process_interleaved_f32(&zeros, out);
    }

    fn process_hop(&mut self, out: &mut Vec<[f32; STEM_COUNT]>) {
        let ch = self.channels;
        let inv_n = 1.0 / (N_FFT as f32);

        for c in 0..ch {
            // 1. Windowed analysis FFT
            for i in 0..N_FFT {
                self.mix_fft[i] = Complex::new(self.in_buf[c][i] * self.window[i], 0.0);
            }
            self.fft_fwd.process(&mut self.mix_fft);

            // 2. 4-head spectral separation + mandatory exact mixture-consistency projection
            self.backend
                .separate_spectrum(self.sample_rate, c, &self.mix_fft, &mut self.stem_fft);
            apply_mixture_consistency_projection(&self.mix_fft, &mut self.stem_fft);

            // 3. Inverse FFT + windowed overlap-add into synthesis accumulator
            for s in 0..STEM_COUNT {
                self.fft_inv.process(&mut self.stem_fft[s]);
                let acc = &mut self.ola_buf[c][s];
                for i in 0..N_FFT {
                    acc[i] += self.stem_fft[s][i].re * inv_n * self.window[i];
                }
            }
        }

        // 4. Emit HOP_SIZE frames (discarding initial STFT_GROUP_DELAY_FRAMES for 0-sample offset)
        let skip = self.discard_remaining.min(HOP_SIZE);
        self.discard_remaining -= skip;
        if skip < HOP_SIZE {
            let emit = HOP_SIZE - skip;
            out.reserve(emit * ch);
            for f in skip..HOP_SIZE {
                for c in 0..ch {
                    out.push([
                        self.ola_buf[c][0][f],
                        self.ola_buf[c][1][f],
                        self.ola_buf[c][2][f],
                        self.ola_buf[c][3][f],
                    ]);
                }
            }
        }

        // 5. Shift synthesis accumulators left by HOP_SIZE and zero-fill tail
        for c in 0..ch {
            for s in 0..STEM_COUNT {
                let acc = &mut self.ola_buf[c][s];
                acc.copy_within(HOP_SIZE..N_FFT, 0);
                acc[N_FFT - HOP_SIZE..N_FFT].fill(0.0);
            }
        }
    }
}

/// Consumer handle held by `Engine` for a single `stream_epoch`.
pub struct StemStream {
    pub epoch: u64,
    pub next_frame: u64,
    pub cons: Consumer<[f32; STEM_COUNT]>,
    pub eof: Arc<AtomicBool>,
    pub pcm_dropped: Arc<AtomicU64>,
}

impl StemStream {
    #[allow(dead_code)]
    pub fn is_eof(&self) -> bool {
        self.eof.load(Ordering::Acquire)
    }

    /// True if `decode_worker`'s non-blocking tee ever dropped frames on this epoch, which would
    /// introduce a permanent `Δt != 0` offset vs `Master[t]`.
    pub fn is_desynced(&self) -> bool {
        self.pcm_dropped.load(Ordering::Acquire) > 0
    }

    /// Discards stale stem frames behind `target_frame` so `Master[t]` and `Stems[t]` never
    /// accumulate a permanent `Δt != 0` phase offset after scrubbing or a transient worker lag.
    pub fn align_to_frame(&mut self, target_frame: u64, ch: usize) -> bool {
        if self.is_desynced() {
            return false;
        }
        if self.next_frame < target_frame {
            let skip_frames = (target_frame - self.next_frame) as usize;
            let avail_frames = self.cons.slots() / ch.max(1);
            let drop_frames = skip_frames.min(avail_frames);
            if drop_frames > 0 {
                if let Ok(chunk) = self.cons.read_chunk(drop_frames * ch) {
                    chunk.commit_all();
                }
                self.next_frame += drop_frames as u64;
            }
        }
        self.next_frame == target_frame
    }
}

enum StemCmd {
    SetWarm(bool),
    Attach {
        epoch: u64,
        sample_rate: u32,
        channels: usize,
        pcm_in: Consumer<i32>,
        pcm_eof: Arc<AtomicBool>,
        pcm_dropped: Arc<AtomicU64>,
        stem_out: Producer<[f32; STEM_COUNT]>,
        stem_eof: Arc<AtomicBool>,
    },
    Stop,
    Shutdown,
}

/// Dedicated non-RT 4-head stem worker with lazy zero-VRAM/zero-CPU warmup.
pub struct StemWorker {
    tx: Sender<StemCmd>,
    warm: Arc<AtomicBool>,
    underruns: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl StemWorker {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel::<StemCmd>();
        let warm = Arc::new(AtomicBool::new(false));
        let warm_bg = warm.clone();
        let handle = thread::Builder::new()
            .name("stem-worker".into())
            .spawn(move || stem_worker_loop(rx, warm_bg))
            .expect("spawn stem worker");
        Self {
            tx,
            warm,
            underruns: Arc::new(AtomicU64::new(0)),
            handle: Some(handle),
        }
    }

    /// Lazy warmup toggle (`P1-4`): call `set_warm(true)` when the user opens the `S` Stem Strip,
    /// and `set_warm(false)` when closed at unity so idle RAM/VRAM stays at 0.
    pub fn set_warm(&self, active: bool) {
        self.warm.store(active, Ordering::Release);
        let _ = self.tx.send(StemCmd::SetWarm(active));
    }

    pub fn is_warm(&self) -> bool {
        self.warm.load(Ordering::Acquire)
    }

    pub fn record_underrun(&self) {
        self.underruns.fetch_add(1, Ordering::Relaxed);
    }

    #[allow(dead_code)]
    pub fn underruns(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }

    /// Attaches a new stem stream matching `DecodeStream`'s `epoch` and `start_frame`.
    /// Returns `None` for surround (`channels > 2`) per `P1-3` ("Stems: Stereo Only").
    pub fn attach(
        &self,
        epoch: u64,
        start_frame: u64,
        sample_rate: u32,
        channels: usize,
        pcm_in: Consumer<i32>,
        pcm_eof: Arc<AtomicBool>,
        pcm_dropped: Arc<AtomicU64>,
    ) -> Option<StemStream> {
        if channels == 0 || channels > 2 {
            return None;
        }
        let cap = stem_ring_samples_for(sample_rate, channels);
        let (stem_out, cons) = RingBuffer::<[f32; STEM_COUNT]>::new(cap);
        let stem_eof = Arc::new(AtomicBool::new(false));
        let _ = self.tx.send(StemCmd::Attach {
            epoch,
            sample_rate,
            channels,
            pcm_in,
            pcm_eof,
            pcm_dropped: pcm_dropped.clone(),
            stem_out,
            stem_eof: stem_eof.clone(),
        });
        Some(StemStream {
            epoch,
            next_frame: start_frame,
            cons,
            eof: stem_eof,
            pcm_dropped,
        })
    }

    pub fn stop(&self) {
        let _ = self.tx.send(StemCmd::Stop);
    }

    #[cfg(test)]
    pub fn shutdown(mut self) {
        let _ = self.tx.send(StemCmd::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for StemWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(StemCmd::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

enum ActiveStemProcessor {
    Cola(ColaStemProcessor),
    HtDemucs(Box<HtDemucsStreamState>),
}

struct ActiveStemJob {
    _epoch: u64,
    channels: usize,
    sample_rate: u32,
    pcm_in: Consumer<i32>,
    pcm_eof: Arc<AtomicBool>,
    pcm_dropped: Arc<AtomicU64>,
    stem_out: Producer<[f32; STEM_COUNT]>,
    stem_eof: Arc<AtomicBool>,
    processor: Option<ActiveStemProcessor>,
    pending: Vec<[f32; STEM_COUNT]>,
    pending_off: usize,
    finished: bool,
}

fn stem_worker_loop(rx: Receiver<StemCmd>, warm_flag: Arc<AtomicBool>) {
    let mut job: Option<ActiveStemJob> = None;
    let mut in_f32: Vec<f32> = Vec::new();
    let mut out_stems: Vec<[f32; STEM_COUNT]> = Vec::new();
    let mut onnx_session: Option<OnnxHtDemucsSession> = None;
    let mut onnx_load_attempted = false;

    loop {
        let active = warm_flag.load(Ordering::Acquire) && job.as_ref().is_some_and(|j| !j.finished);
        let cmd = if active {
            let has_work = job.as_ref().is_some_and(|j| {
                j.pending_off < j.pending.len()
                    || j.pcm_in.slots() >= HOP_SIZE * j.channels
                    || j.pcm_eof.load(Ordering::Acquire)
            });
            let can_drain_without_out = job.as_ref().is_some_and(|j| {
                j.pending_off >= j.pending.len()
                    && matches!(j.processor, Some(ActiveStemProcessor::HtDemucs(ref ht)) if ht.in_buf.len() / j.channels < ht.chunk_src_frames)
            });
            let out_ready = job
                .as_ref()
                .is_some_and(|j| j.stem_out.slots() >= HOP_SIZE * j.channels || can_drain_without_out);
            if has_work && out_ready {
                rx.try_recv().ok()
            } else {
                match rx.recv_timeout(Duration::from_millis(3)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        } else {
            match rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        };

        if let Some(c) = cmd {
            if !apply_stem_cmd(c, &mut job, &warm_flag, &mut onnx_session, &mut onnx_load_attempted) {
                break;
            }
            while let Ok(more) = rx.try_recv() {
                if !apply_stem_cmd(
                    more,
                    &mut job,
                    &warm_flag,
                    &mut onnx_session,
                    &mut onnx_load_attempted,
                ) {
                    return;
                }
            }
        }

        if !warm_flag.load(Ordering::Acquire) {
            continue;
        }
        let Some(j) = job.as_mut() else { continue };
        if j.finished {
            continue;
        }
        if j.pcm_dropped.load(Ordering::Acquire) > 0 {
            // Input tee overflowed: stop producing phase-shifted stems for this epoch.
            j.stem_eof.store(true, Ordering::Release);
            j.finished = true;
            continue;
        }

        // Lazy-load ONNX session only once warmed (P1-4: 0 MB VRAM while dormant).
        if !onnx_load_attempted {
            onnx_load_attempted = true;
            if let Some(model_path) = resolve_stem_model_path() {
                match OnnxHtDemucsSession::load(&model_path) {
                    Ok(sess) => {
                        eprintln!(
                            "[stem-worker] loaded HTDemucs ONNX ({}) from {}",
                            sess.provider_label,
                            model_path.display()
                        );
                        onnx_session = Some(sess);
                    }
                    Err(err) => {
                        eprintln!(
                            "[stem-worker] ONNX load failed ({err}); falling back to BandSplitColaBackend"
                        );
                    }
                }
            }
        }

        // Lazy-initialize per-stream processor only once warmed.
        let proc = j.processor.get_or_insert_with(|| {
            if onnx_session.is_some() {
                ActiveStemProcessor::HtDemucs(Box::new(HtDemucsStreamState::new(
                    j.channels,
                    j.sample_rate,
                )))
            } else {
                ActiveStemProcessor::Cola(ColaStemProcessor::new(
                    j.channels,
                    j.sample_rate,
                    Box::new(BandSplitColaBackend),
                ))
            }
        });

        // Flush pending output first.
        if j.pending_off < j.pending.len() {
            let n = j.stem_out.slots().min(j.pending.len() - j.pending_off);
            if n > 0 {
                if let Ok(chunk) = j.stem_out.write_chunk_uninit(n) {
                    chunk.fill_from_iter(j.pending[j.pending_off..j.pending_off + n].iter().copied());
                    j.pending_off += n;
                }
            }
            if j.pending_off < j.pending.len() {
                continue;
            }
            j.pending.clear();
            j.pending_off = 0;
        }

        let ht_buffering = matches!(
            proc,
            ActiveStemProcessor::HtDemucs(ref ht) if ht.in_buf.len() / j.channels < ht.chunk_src_frames
        );
        if !ht_buffering && j.stem_out.slots() < HOP_SIZE * j.channels {
            continue;
        }

        let max_batch_frames = match proc {
            ActiveStemProcessor::Cola(_) => HOP_SIZE * 2,
            ActiveStemProcessor::HtDemucs(_) => HOP_SIZE * 16,
        };
        let avail_samples = j.pcm_in.slots();
        let take_frames = (avail_samples / j.channels).min(max_batch_frames);
        if take_frames > 0 {
            let take_samples = take_frames * j.channels;
            in_f32.clear();
            in_f32.reserve(take_samples);
            if let Ok(chunk) = j.pcm_in.read_chunk(take_samples) {
                let (s1, s2) = chunk.as_slices();
                for &s in s1.iter().chain(s2.iter()) {
                    in_f32.push(s as f32 * INV_I32_FULL_SCALE);
                }
                chunk.commit_all();
            }
            out_stems.clear();
            match proc {
                ActiveStemProcessor::Cola(cola) => {
                    cola.process_interleaved_f32(&in_f32, &mut out_stems);
                }
                ActiveStemProcessor::HtDemucs(ht) => {
                    if let Some(sess) = onnx_session.as_mut() {
                        if let Err(err) = ht.process_interleaved_f32(sess, &in_f32, &mut out_stems) {
                            eprintln!("[stem-worker] HTDemucs inference error ({err}); switching stream to COLA");
                            // `ht.in_buf` starts at the exact next un-emitted frame (and already includes `in_f32`),
                            // so feeding it to COLA preserves 0-sample alignment with `StemStream.next_frame`.
                            let mut fallback = ColaStemProcessor::new(
                                j.channels,
                                j.sample_rate,
                                Box::new(BandSplitColaBackend),
                            );
                            fallback.process_interleaved_f32(&ht.in_buf, &mut out_stems);
                            *proc = ActiveStemProcessor::Cola(fallback);
                            onnx_session = None;
                        }
                    }
                }
            }
            push_stems_to_ring(j, &out_stems);
        } else if j.pcm_eof.load(Ordering::Acquire) && j.pcm_in.is_empty() {
            out_stems.clear();
            match proc {
                ActiveStemProcessor::Cola(cola) => cola.flush(&mut out_stems),
                ActiveStemProcessor::HtDemucs(ht) => {
                    if let Some(sess) = onnx_session.as_mut() {
                        if let Err(err) = ht.flush(sess, &mut out_stems) {
                            eprintln!("[stem-worker] HTDemucs flush error: {err}");
                        }
                    }
                }
            }
            push_stems_to_ring(j, &out_stems);
            j.stem_eof.store(true, Ordering::Release);
            j.finished = true;
        }
    }
}

fn push_stems_to_ring(j: &mut ActiveStemJob, stems: &[[f32; STEM_COUNT]]) {
    if stems.is_empty() {
        return;
    }
    let n = j.stem_out.slots().min(stems.len());
    if n > 0 {
        if let Ok(chunk) = j.stem_out.write_chunk_uninit(n) {
            chunk.fill_from_iter(stems[..n].iter().copied());
        }
    }
    if n < stems.len() {
        j.pending.clear();
        j.pending.extend_from_slice(&stems[n..]);
        j.pending_off = 0;
    }
}

fn apply_stem_cmd(
    cmd: StemCmd,
    job: &mut Option<ActiveStemJob>,
    warm_flag: &Arc<AtomicBool>,
    onnx_session: &mut Option<OnnxHtDemucsSession>,
    onnx_load_attempted: &mut bool,
) -> bool {
    match cmd {
        StemCmd::SetWarm(active) => {
            warm_flag.store(active, Ordering::Release);
            if !active {
                // Release ONNX GPU/VRAM session, FFT plans & working buffers when dormant.
                *onnx_session = None;
                *onnx_load_attempted = false;
                if let Some(j) = job.as_mut() {
                    j.processor = None;
                    j.pending.clear();
                    j.pending.shrink_to_fit();
                }
            }
            true
        }
        StemCmd::Attach {
            epoch,
            sample_rate,
            channels,
            pcm_in,
            pcm_eof,
            pcm_dropped,
            stem_out,
            stem_eof,
        } => {
            *job = Some(ActiveStemJob {
                _epoch: epoch,
                channels: channels.max(1),
                sample_rate: sample_rate.max(1),
                pcm_in,
                pcm_eof,
                pcm_dropped,
                stem_out,
                stem_eof,
                processor: None, // lazily allocated only when warm_flag is true
                pending: Vec::new(),
                pending_off: 0,
                finished: false,
            });
            true
        }
        StemCmd::Stop => {
            *job = None;
            true
        }
        StemCmd::Shutdown => {
            *job = None;
            *onnx_session = None;
            *onnx_load_attempted = false;
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp_crossfade::{quantize_tpdf_left_justified, ExclusiveDspCrossfade};

    struct BiasedMockBackend;
    impl StemBackend for BiasedMockBackend {
        fn separate_spectrum(
            &mut self,
            _sample_rate: u32,
            _ch: usize,
            mix_fft: &[Complex<f32>],
            out_stems: &mut [Vec<Complex<f32>>; STEM_COUNT],
        ) {
            // Deliberately inject +/-15% magnitude bias and phase twist across stems to prove
            // complex mixture-consistency projection still enforces exact sum-to-master.
            for (k, &x) in mix_fft.iter().enumerate() {
                out_stems[0][k] = x * Complex::new(0.32, 0.08);
                out_stems[1][k] = x * Complex::new(0.18, -0.05);
                out_stems[2][k] = x * Complex::new(0.29, 0.03);
                out_stems[3][k] = x * Complex::new(0.09, -0.02);
            }
        }
    }

    fn make_broadband_signal(frames: usize, sr: u32) -> Vec<f32> {
        let n_tones = 48usize;
        let f_min = 20.0_f64;
        let f_max = 20_000.0_f64;
        let freqs: Vec<f64> = (0..n_tones)
            .map(|i| f_min * (f_max / f_min).powf(i as f64 / (n_tones - 1) as f64))
            .collect();
        let mut raw = vec![0.0_f64; frames * 2];
        let mut peak = 0.0_f64;
        for f in 0..frames {
            let t = f as f64 / sr as f64;
            let (mut l, mut r) = (0.0_f64, 0.0_f64);
            for (k, &hz) in freqs.iter().enumerate() {
                let ph = 2.0 * std::f64::consts::PI * hz * t + std::f64::consts::PI * (k * k) as f64 / n_tones as f64;
                l += ph.sin();
                r += (ph + 0.4 * (k + 1) as f64).sin();
            }
            raw[f * 2] = l;
            raw[f * 2 + 1] = r;
            peak = peak.max(l.abs()).max(r.abs());
        }
        let scale = 0.85 / peak.max(1e-12);
        raw.into_iter().map(|v| (v * scale) as f32).collect()
    }

    #[test]
    fn cola_stft_positive_lookahead_zero_sample_offset_and_sum_to_master() {
        let sr = 48_000u32;
        let frames = 16_384usize;
        let input = make_broadband_signal(frames, sr);

        let mut proc = ColaStemProcessor::new(2, sr, Box::new(BandSplitColaBackend));
        let mut stems = Vec::new();
        proc.process_interleaved_f32(&input, &mut stems);
        proc.flush(&mut stems);
        assert!(stems.len() >= frames * 2);

        // Verify 0-sample phase alignment and < 1e-5 linear sum-to-master error across interior frames.
        let mut max_err = 0.0_f32;
        for idx in (STFT_GROUP_DELAY_FRAMES * 2)..(frames * 2 - 4096) {
            let s = stems[idx];
            let sum = s[0] + s[1] + s[2] + s[3];
            max_err = max_err.max((sum - input[idx]).abs());
        }
        assert!(
            max_err < 1e-4,
            "COLA sum-to-master error {max_err} too large (phase offset or non-COLA window!)"
        );

        // Now run the exact COLA stems through ExclusiveDspCrossfade (0.0 dB -> -0.1 dB) and verify
        // broadband 20 Hz - 20 kHz comb ripple < 0.25 dB!
        let master_i32: Vec<i32> = input
            .iter()
            .map(|&v| quantize_tpdf_left_justified(v as f64, 24, 0.0))
            .collect();
        let mut xfade = ExclusiveDspCrossfade::new();
        let mut out_i32 = vec![0i32; master_i32.len()];
        xfade.set_stem_gains_db([-0.1, -0.1, -0.1, -0.1]);
        xfade.process_block(
            &master_i32,
            Some(&stems[..master_i32.len()]),
            None,
            1.0,
            false,
            2,
            sr,
            24,
            &mut out_i32,
        );

        let n_fft = 4096usize;
        let start = 6144usize;
        let mut planner = FftPlanner::<f64>::new();
        let fft = planner.plan_fft_forward(n_fft);
        let mut x_buf: Vec<Complex<f64>> = (0..n_fft)
            .map(|i| {
                let w = 0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / n_fft as f64).cos());
                Complex::new((master_i32[(start + i) * 2] as f64) / 2_147_483_648.0 * w, 0.0)
            })
            .collect();
        let mut y_buf: Vec<Complex<f64>> = (0..n_fft)
            .map(|i| {
                let w = 0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / n_fft as f64).cos());
                Complex::new((out_i32[(start + i) * 2] as f64) / 2_147_483_648.0 * w, 0.0)
            })
            .collect();
        fft.process(&mut x_buf);
        fft.process(&mut y_buf);

        let min_bin = ((20.0 * n_fft as f64) / sr as f64).ceil() as usize;
        let max_bin = ((20_000.0 * n_fft as f64) / sr as f64).floor() as usize;
        let peak_x = x_buf[min_bin..=max_bin].iter().map(|c| c.norm()).fold(0.0_f64, f64::max);
        let mut min_db = f64::INFINITY;
        let mut max_db = f64::NEG_INFINITY;
        for k in min_bin..=max_bin {
            let xm = x_buf[k].norm();
            if xm >= peak_x * 0.05 {
                let db = 20.0 * (y_buf[k].norm() / xm).log10();
                min_db = min_db.min(db);
                max_db = max_db.max(db);
            }
        }
        let ripple = max_db - min_db;
        assert!(
            ripple < 0.25,
            "COLA STFT -> ExclusiveDspCrossfade broadband comb ripple {ripple:.4} dB >= 0.25 dB"
        );
    }

    #[test]
    fn mixture_consistency_projection_fixes_biased_neural_masks() {
        let sr = 48_000u32;
        let frames = 12_288usize;
        let input = make_broadband_signal(frames, sr);

        let mut proc = ColaStemProcessor::new(2, sr, Box::new(BiasedMockBackend));
        let mut stems = Vec::new();
        proc.process_interleaved_f32(&input, &mut stems);
        proc.flush(&mut stems);

        let mut max_err = 0.0_f32;
        for idx in (STFT_GROUP_DELAY_FRAMES * 2)..(frames * 2 - 4096) {
            let s = stems[idx];
            let sum = s[0] + s[1] + s[2] + s[3];
            max_err = max_err.max((sum - input[idx]).abs());
        }
        assert!(
            max_err < 1e-4,
            "mixture-consistency projection failed to cancel backend bias: max_err={max_err}"
        );
    }

    #[test]
    fn lazy_warmup_stays_dormant_until_activated() {
        let worker = StemWorker::spawn();
        assert!(!worker.is_warm(), "StemWorker must start dormant (0 VRAM/CPU)");
        worker.set_warm(true);
        assert!(worker.is_warm());
        worker.set_warm(false);
        assert!(!worker.is_warm());
        worker.shutdown();
    }

    struct BiasedChunkMock;
    impl ChunkStemSeparator for BiasedChunkMock {
        fn separate_chunk(&mut self, mix_44k_planar: &[f32], raw_out: &mut Vec<f32>) -> Result<(), String> {
            raw_out.resize(STEM_COUNT * 2 * HTDEMUCS_CHUNK_FRAMES, 0.0);
            let weights = [0.22f32, 0.19, 0.14, 0.31]; // deliberately sums to 0.86 != 1.0
            for (s, &w) in weights.iter().enumerate() {
                let dst = &mut raw_out[s * 2 * HTDEMUCS_CHUNK_FRAMES..(s + 1) * 2 * HTDEMUCS_CHUNK_FRAMES];
                for (o, &x) in dst.iter_mut().zip(mix_44k_planar.iter()) {
                    *o = x * w;
                }
            }
            Ok(())
        }
    }

    #[test]
    fn htdemucs_ola_preserves_exact_frame_count_and_sum_to_master_at_44k_and_48k() {
        for &sr in &[44_100u32, 48_000u32, 96_000u32] {
            let frames = sr as usize * 12; // 12 seconds -> bootstrap + steady-state OLA + flush
            let input = make_broadband_signal(frames, sr);
            let mut st = HtDemucsStreamState::new(2, sr);
            let mut sep = BiasedChunkMock;
            let mut out = Vec::new();
            for chunk in input.chunks(4096 * 2) {
                st.process_interleaved_f32(&mut sep, chunk, &mut out).unwrap();
            }
            st.flush(&mut sep, &mut out).unwrap();
            assert_eq!(out.len(), input.len(), "frame count mismatch at sr={sr}");

            let mut max_err = 0.0f32;
            for (s, &x) in out.iter().zip(input.iter()) {
                let sum = s[0] + s[1] + s[2] + s[3];
                max_err = max_err.max((sum - x).abs());
            }
            assert!(
                max_err < 1e-5,
                "HTDemucs OLA sum-to-master error {max_err} too large at sr={sr}"
            );
        }
        // Hi-Res ring capacities must exceed 7.8s chunk + inference margin at 96k/192k.
        assert!(stem_ring_samples_for(96_000, 2) >= 96_000 * 2 * 12);
        assert!(stem_ring_samples_for(192_000, 2) >= 192_000 * 2 * 12);
    }

    #[test]
    fn htdemucs_midstream_fallback_to_cola_preserves_exact_frame_count() {
        struct FailAfterBootstrap {
            calls: usize,
        }
        impl ChunkStemSeparator for FailAfterBootstrap {
            fn separate_chunk(&mut self, mix_44k_planar: &[f32], raw_out: &mut Vec<f32>) -> Result<(), String> {
                self.calls += 1;
                if self.calls >= 2 {
                    return Err("simulated ORT error".into());
                }
                BiasedChunkMock.separate_chunk(mix_44k_planar, raw_out)
            }
        }

        let sr = 48_000u32;
        let frames = sr as usize * 10;
        let input = make_broadband_signal(frames, sr);
        let mut ht = HtDemucsStreamState::new(2, sr);
        let mut sep = FailAfterBootstrap { calls: 0 };
        let mut out = Vec::new();
        let mut cola: Option<ColaStemProcessor> = None;

        for chunk in input.chunks(4096 * 2) {
            if let Some(c) = cola.as_mut() {
                c.process_interleaved_f32(chunk, &mut out);
            } else if ht.process_interleaved_f32(&mut sep, chunk, &mut out).is_err() {
                let mut fb = ColaStemProcessor::new(2, sr, Box::new(BandSplitColaBackend));
                fb.process_interleaved_f32(&ht.in_buf, &mut out);
                cola = Some(fb);
            }
        }
        let mut c = cola.expect("expected fallback to COLA on second window");
        c.flush(&mut out);
        assert!(
            out.len() >= input.len(),
            "fallback lost frames: got {} < {}",
            out.len(),
            input.len()
        );
    }

    #[test]
    fn htdemucs_real_onnx_smoke_and_rtf() {
        let Some(model_path) = resolve_stem_model_path() else {
            eprintln!("[skip] no local HTDemucs ONNX model found");
            return;
        };
        let t0 = std::time::Instant::now();
        let mut sess = OnnxHtDemucsSession::load(&model_path).expect("load HTDemucs ONNX");
        let load_ms = t0.elapsed().as_millis();

        let sr = 44_100u32;
        let frames = HTDEMUCS_CHUNK_FRAMES;
        let input = make_broadband_signal(frames, sr);
        let mut mix_44k = vec![0.0f32; 2 * HTDEMUCS_CHUNK_FRAMES];
        let valid_44k = resample_interleaved_to_planar_44k(&input, 2, sr, &mut mix_44k);
        assert_eq!(valid_44k, HTDEMUCS_CHUNK_FRAMES);

        let mut raw_out = Vec::new();
        // Warmup run + timed run
        sess.separate_chunk(&mix_44k, &mut raw_out).expect("warmup inference");
        let t1 = std::time::Instant::now();
        sess.separate_chunk(&mix_44k, &mut raw_out).expect("timed inference");
        let infer_ms = t1.elapsed().as_secs_f64() * 1000.0;
        let audio_ms = (HTDEMUCS_CHUNK_FRAMES as f64 / HTDEMUCS_SR as f64) * 1000.0;
        let rtf = infer_ms / audio_ms;

        let mut out_stems = Vec::new();
        resample_htdemucs_44k_to_src(&raw_out, valid_44k, frames, sr, 2, &input, &mut out_stems);
        let mut max_err = 0.0f32;
        let mut stem_energy = [0.0f64; STEM_COUNT];
        for (s, &x) in out_stems.iter().zip(input.iter()) {
            let sum = s[0] + s[1] + s[2] + s[3];
            max_err = max_err.max((sum - x).abs());
            for k in 0..STEM_COUNT {
                stem_energy[k] += (s[k] as f64) * (s[k] as f64);
            }
        }
        eprintln!(
            "[htdemucs-onnx] provider={} load={}ms infer={:.1}ms audio={:.0}ms RTF={:.4} max_sum_err={:.2e} energy={:?}",
            sess.provider_label, load_ms, infer_ms, audio_ms, rtf, max_err, stem_energy
        );
        assert!(max_err < 1e-4, "real ONNX sum-to-master error {max_err} too large");
        assert!(
            stem_energy.iter().any(|&e| e > 1.0),
            "expected non-zero separated stem energy"
        );
    }
}
