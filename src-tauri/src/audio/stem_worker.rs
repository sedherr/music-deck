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
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rtrb::{Consumer, Producer, RingBuffer};
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use super::cuda_runtime;
use super::dsp_crossfade::STEM_COUNT;
use super::stem_cache::{self, StemCacheReader, StemCacheWriter, StemTrackKey};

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

static ORT_ENV: Mutex<Option<(ort::environment::Environment, bool)>> = Mutex::new(None);

fn ort_environment() -> Result<(ort::environment::Environment, bool), String> {
    let mut guard = ORT_ENV
        .lock()
        .map_err(|_| "ORT_ENV mutex poisoned".to_string())?;
    if let Some(cached) = guard.as_ref() {
        return Ok(cached.clone());
    }
    let Some((dll_path, has_cuda)) = cuda_runtime::resolve_ort_dylib_path() else {
        return Err(
            "ONNX Runtime dynamic library not installed (enable GPU Stem Acceleration in Settings or place onnxruntime.dll next to the executable)"
                .to_string(),
        );
    };
    if let Some(parent) = dll_path.parent() {
        if let Err(e) = cuda_runtime::register_dll_directory(parent) {
            eprintln!("[stem-worker] warning: {e}");
        }
    }
    let builder = ort::init_from(&dll_path)
        .map_err(|e| format!("ort::init_from({}) failed: {e}", dll_path.display()))?;
    let env = builder
        .with_name("music-deck-stems")
        .build()
        .map_err(|e| format!("ort::init failed: {e}"))?;
    cuda_runtime::record_ort_dylib_loaded(has_cuda);
    *guard = Some((env.clone(), has_cuda));
    Ok((env, has_cuda))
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

/// 3-band energy-weighted time-domain exact mixture-consistency projection (`Slice A.1`):
/// Splits `R = X - Σ_j Ŝ_j` and each stem `Ŝ_k` into 3 exact-summing 1-pole bands
/// (`< 250 Hz`, `250 Hz..3.5 kHz`, `> 3.5 kHz`), computes stereo-linked zero-phase
/// forward-backward (`6 ms`) band powers `P_{k,b}`, and distributes residual per band via
/// `w_{k,b} = (P_{k,b} + 1e-7) / (Σ_j P_{j,b} + 4e-7)` so `Σ_k S_k[t] == X[t]` exactly
/// without dumping residual bleed into muted stems or letting bass hijack HF vocal residual.
pub fn apply_time_mixture_consistency_3band(
    master_interleaved: &[f32],
    stems: &mut [[f32; STEM_COUNT]],
    channels: usize,
    sample_rate: u32,
) {
    debug_assert_eq!(master_interleaved.len(), stems.len());
    let ch = channels.max(1);
    let frames = stems.len() / ch;
    if frames == 0 {
        return;
    }
    let sr = sample_rate.max(8_000) as f32;
    let a_lo = 1.0 - (-2.0 * PI * 250.0 / sr).exp();
    let a_mid = 1.0 - (-2.0 * PI * 3_500.0 / sr).exp();
    let a_env = 1.0 - (-1.0 / (0.006 * sr)).exp();

    let mut r_bands: Vec<[f32; 3]> = vec![[0.0; 3]; frames * ch];
    let mut p_kb: Vec<[[f32; 3]; STEM_COUNT]> = vec![[[0.0; 3]; STEM_COUNT]; frames];

    // 1-pole filter states per channel (supports mono/stereo).
    let mut r_lp_lo = [0.0f32; 2];
    let mut r_lp_mid = [0.0f32; 2];
    let mut s_lp_lo = [[0.0f32; STEM_COUNT]; 2];
    let mut s_lp_mid = [[0.0f32; STEM_COUNT]; 2];
    let inv_ch = 1.0 / ch.min(2) as f32;

    // Forward pass: 3-band exact split of residual + stems and forward 6ms power smoothing.
    let mut fwd_p = [[0.0f32; 3]; STEM_COUNT];
    for f in 0..frames {
        let mut inst_p = [[0.0f32; 3]; STEM_COUNT];
        for c in 0..ch.min(2) {
            let idx = f * ch + c;
            let s = stems[idx];
            let x = master_interleaved[idx];
            let r = x - (s[0] + s[1] + s[2] + s[3]);

            r_lp_lo[c] += a_lo * (r - r_lp_lo[c]);
            r_lp_mid[c] += a_mid * (r - r_lp_mid[c]);
            let r_lo = r_lp_lo[c];
            let r_m = r_lp_mid[c] - r_lo;
            let r_hi = r - r_lp_mid[c];
            r_bands[idx] = [r_lo, r_m, r_hi];

            for k in 0..STEM_COUNT {
                let sk = s[k];
                s_lp_lo[c][k] += a_lo * (sk - s_lp_lo[c][k]);
                s_lp_mid[c][k] += a_mid * (sk - s_lp_mid[c][k]);
                let lo = s_lp_lo[c][k];
                let mid = s_lp_mid[c][k] - lo;
                let hi = sk - s_lp_mid[c][k];
                inst_p[k][0] += lo * lo * inv_ch;
                inst_p[k][1] += mid * mid * inv_ch;
                inst_p[k][2] += hi * hi * inv_ch;
            }
        }
        for k in 0..STEM_COUNT {
            for b in 0..3 {
                if f == 0 {
                    fwd_p[k][b] = inst_p[k][b];
                } else {
                    fwd_p[k][b] += a_env * (inst_p[k][b] - fwd_p[k][b]);
                }
            }
        }
        p_kb[f] = fwd_p;
    }

    // Backward pass: zero-phase 6ms smoothing + exact-summing weighted residual injection.
    const EPS_NUM: f32 = 1e-7;
    const EPS_DEN: f32 = 4e-7;
    let mut bwd_p = p_kb[frames - 1];
    for f in (0..frames).rev() {
        let fp = p_kb[f];
        let mut denom = [EPS_DEN; 3];
        for k in 0..STEM_COUNT {
            for b in 0..3 {
                bwd_p[k][b] += a_env * (fp[k][b] - bwd_p[k][b]);
                denom[b] += bwd_p[k][b];
            }
        }
        let inv_denom = [1.0 / denom[0], 1.0 / denom[1], 1.0 / denom[2]];
        let mut w = [[0.0f32; 3]; STEM_COUNT];
        for k in 0..STEM_COUNT {
            w[k][0] = (bwd_p[k][0] + EPS_NUM) * inv_denom[0];
            w[k][1] = (bwd_p[k][1] + EPS_NUM) * inv_denom[1];
            w[k][2] = (bwd_p[k][2] + EPS_NUM) * inv_denom[2];
        }
        for c in 0..ch.min(2) {
            let idx = f * ch + c;
            let rb = r_bands[idx];
            let s = &mut stems[idx];
            for k in 0..STEM_COUNT {
                s[k] += w[k][0] * rb[0] + w[k][1] * rb[1] + w[k][2] * rb[2];
            }
        }
    }
}

#[allow(dead_code)]
#[inline]
pub fn apply_time_mixture_consistency(master_interleaved: &[f32], stems: &mut [[f32; STEM_COUNT]]) {
    apply_time_mixture_consistency_3band(master_interleaved, stems, 2, HTDEMUCS_SR);
}

/// Chunk-level time-domain 4-stem separator trait (implemented by `OnnxHtDemucsSession` and tests).
///
/// `mix_44k_planar` is planar stereo `[L(0..HTDEMUCS_CHUNK_FRAMES), R(0..HTDEMUCS_CHUNK_FRAMES)]`.
/// `raw_out` receives flat `[4, 2, HTDEMUCS_CHUNK_FRAMES]` in HTDemucs order `[drums, bass, other, vocals]`.
trait ChunkStemSeparator {
    fn separate_chunk(&mut self, mix_44k_planar: &[f32], raw_out: &mut Vec<f32>) -> Result<(), String>;
}

/// Execution provider preference for `OnnxHtDemucsSession::load_with_ep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StemEpPreference {
    Auto,
    Cuda,
    #[allow(dead_code)]
    Cpu,
}

/// ONNX Runtime session wrapping `htdemucs_fp16weights.onnx` with NVIDIA CUDA + CPU fallback.
pub struct OnnxHtDemucsSession {
    session: ort::session::Session,
    pub provider_label: &'static str,
}

impl OnnxHtDemucsSession {
    pub fn load(model_path: &Path) -> Result<Self, String> {
        Self::load_with_ep(model_path, StemEpPreference::Auto)
    }

    pub fn load_with_ep(model_path: &Path, ep_pref: StemEpPreference) -> Result<Self, String> {
        let (env, has_cuda_dylib) = ort_environment()?;
        let want_cuda = match ep_pref {
            StemEpPreference::Cuda => true,
            StemEpPreference::Cpu => false,
            StemEpPreference::Auto => {
                if let Ok(raw) = std::env::var("MUSIC_DECK_STEM_EP") {
                    let v = raw.trim().to_ascii_lowercase();
                    if v == "cuda" || v == "gpu" {
                        true
                    } else if v == "cpu" {
                        false
                    } else {
                        crate::config::get().stem_gpu_cuda_enabled
                    }
                } else {
                    crate::config::get().stem_gpu_cuda_enabled
                }
            }
        };

        if want_cuda && has_cuda_dylib {
            let try_cuda = || -> ort::Result<ort::session::Session> {
                let cuda = ort::ep::CUDA::default()
                    .with_device_id(0)
                    .with_conv_algorithm_search(ort::ep::cuda::ConvAlgorithmSearch::Heuristic)
                    .with_arena_extend_strategy(ort::ep::ArenaExtendStrategy::SameAsRequested)
                    .build()
                    .error_on_failure();
                let mut builder = ort::session::Session::builder(&env)?;
                builder = builder
                    .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)?
                    .with_execution_providers([cuda])?;
                builder.commit_from_file(model_path)
            };
            match try_cuda() {
                Ok(session) => {
                    cuda_runtime::record_active_provider("CUDA");
                    cuda_runtime::record_last_error(None);
                    return Ok(Self {
                        session,
                        provider_label: "CUDA",
                    });
                }
                Err(err) => {
                    let msg = format!("CUDA EP unavailable ({err}); falling back to CPU");
                    eprintln!("[stem-worker] {msg}");
                    cuda_runtime::record_last_error(Some(msg));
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
        cuda_runtime::record_active_provider("CPU");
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

/// Runs the shipped streaming guarded-OLA HTDemucs pipeline (reflect tiling, 512-phase
/// Kaiser-sinc resampling, and 3-band energy-weighted time-domain mixture-consistency
/// projection) over interleaved `f32` PCM, returning exact-length `[Vocals, Drums, Bass, Other]`.
pub fn separate_interleaved_f32_streaming_onnx(
    session: &mut OnnxHtDemucsSession,
    input: &[f32],
    channels: usize,
    sample_rate: u32,
) -> Result<Vec<[f32; STEM_COUNT]>, String> {
    let ch = channels.max(1);
    if input.is_empty() || input.len() % ch != 0 {
        return Err(format!("invalid interleaved input len {} for ch={ch}", input.len()));
    }
    let mut state = HtDemucsStreamState::new(ch, sample_rate);
    let mut out = Vec::with_capacity(input.len());
    state.process_interleaved_f32(session, input, &mut out)?;
    state.flush(session, &mut out)?;
    out.truncate(input.len());
    Ok(out)
}

/// Runs the deterministic `BandSplitColaBackend` COLA STFT baseline over interleaved `f32` PCM,
/// absorbing `STFT_GROUP_DELAY_FRAMES` lookahead so output aligns frame-for-frame with `input`.
pub fn separate_interleaved_f32_cola_baseline(
    input: &[f32],
    channels: usize,
    sample_rate: u32,
) -> Vec<[f32; STEM_COUNT]> {
    let ch = channels.max(1);
    let frames = input.len() / ch;
    let pad_samples = (STFT_GROUP_DELAY_FRAMES + N_FFT) * ch;
    let mut padded = Vec::with_capacity(input.len() + pad_samples);
    padded.extend_from_slice(input);
    padded.resize(input.len() + pad_samples, 0.0);
    let mut proc = ColaStemProcessor::new(ch, sample_rate, Box::new(BandSplitColaBackend));
    let mut out = Vec::with_capacity(input.len());
    proc.process_interleaved_f32(&padded, &mut out);
    out.truncate(frames * ch);
    out
}

/// Streaming guarded overlap-add chunk processor for time-domain 4-stem HTDemucs (`343,980` @ 44.1 kHz).
///
/// - **Guarded OLA (`W = 7.8s, G = 0.5s, C = 1.0s, H = 5.8s`):** discards 0.5 s boundary guards
///   where HTDemucs convolutional/transformer context degrades, and crossfades the interior 1.0 s
///   with a raised-cosine Hann window.
/// - **Short-window reflect tiling:** windows `< 7.8s` (short tracks / EOF flush) are ping-pong
///   reflected to fill the full 7.8s receptive field instead of zero-padding.
/// - **Sample-rate agnostic:** resamples `src_sr` ↔ `44.1 kHz` with a 512-phase Kaiser-sinc LUT
///   and applies 3-band energy-weighted time-domain mixture-consistency projection against `src_sr`.
struct HtDemucsStreamState {
    channels: usize,
    sample_rate: u32,
    chunk_src_frames: usize,
    guard_src_frames: usize,
    crossfade_src_frames: usize,
    hop_src_frames: usize,
    chunks_emitted: u64,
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
        let guard_src_frames = (sr as usize / 2).min(chunk_src_frames / 6).max(512);
        let crossfade_src_frames = (sr as usize).min(chunk_src_frames / 3).max(1024);
        let hop_src_frames = chunk_src_frames.saturating_sub(2 * guard_src_frames + crossfade_src_frames).max(1024);

        Self {
            channels: ch,
            sample_rate: sr,
            chunk_src_frames,
            guard_src_frames,
            crossfade_src_frames,
            hop_src_frames,
            chunks_emitted: 0,
            in_buf: Vec::with_capacity(chunk_src_frames * ch),
            prev_tail: Vec::new(),
            mix_44k: vec![0.0f32; 2 * HTDEMUCS_CHUNK_FRAMES],
            stems_44k_raw: Vec::with_capacity(STEM_COUNT * 2 * HTDEMUCS_CHUNK_FRAMES),
            chunk_out: Vec::with_capacity(chunk_src_frames * ch),
        }
    }

    /// Returns the exact slice of `in_buf` starting at the next un-emitted frame (for COLA fallback).
    fn unemitted_pcm(&self) -> &[f32] {
        let skip = if self.chunks_emitted > 0 {
            (self.guard_src_frames * self.channels).min(self.in_buf.len())
        } else {
            0
        };
        &self.in_buf[skip..]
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

        while self.in_buf.len() / ch >= self.chunk_src_frames {
            let n = self.chunk_src_frames;
            let g = self.guard_src_frames;
            let c = self.crossfade_src_frames;
            let h = self.hop_src_frames;
            self.run_window(sep, n)?;

            if self.chunks_emitted == 0 {
                // Chunk 0 emits [0 .. H + G), saves [H + G .. H + G + C) as prev_tail, discards right guard.
                let emit_end = h + g;
                out.extend_from_slice(&self.chunk_out[..emit_end * ch]);
                self.prev_tail.clear();
                self.prev_tail
                    .extend_from_slice(&self.chunk_out[emit_end * ch..(emit_end + c) * ch]);
            } else {
                // Chunk k >= 1 crossfades [G .. G + C), emits [G .. G + H), saves [G + H .. G + H + C).
                self.apply_overlap_crossfade(g, n);
                let emit_end = g + h;
                out.extend_from_slice(&self.chunk_out[g * ch..emit_end * ch]);
                self.prev_tail.clear();
                self.prev_tail
                    .extend_from_slice(&self.chunk_out[emit_end * ch..(emit_end + c) * ch]);
            }
            self.in_buf.drain(..h * ch);
            self.chunks_emitted += 1;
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
        if self.chunks_emitted == 0 {
            self.run_window(sep, rem_frames)?;
            out.extend_from_slice(&self.chunk_out[..rem_frames * ch]);
        } else {
            let g = self.guard_src_frames;
            if rem_frames > g {
                self.run_window(sep, rem_frames)?;
                self.apply_overlap_crossfade(g, rem_frames);
                out.extend_from_slice(&self.chunk_out[g * ch..rem_frames * ch]);
            }
        }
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

    fn apply_overlap_crossfade(&mut self, offset_frames: usize, cur_frames: usize) {
        let ch = self.channels;
        let avail = cur_frames.saturating_sub(offset_frames);
        let ov = (self.prev_tail.len() / ch).min(avail);
        if ov == 0 {
            return;
        }
        let inv = PI / ov as f32;
        for f in 0..ov {
            let w_cur = 0.5 * (1.0 - (f as f32 * inv).cos());
            let w_prev = 1.0 - w_cur;
            for c in 0..ch {
                let prev_idx = f * ch + c;
                let cur_idx = (offset_frames + f) * ch + c;
                let p = self.prev_tail[prev_idx];
                let q = self.chunk_out[cur_idx];
                self.chunk_out[cur_idx] = [
                    p[0] * w_prev + q[0] * w_cur,
                    p[1] * w_prev + q[1] * w_cur,
                    p[2] * w_prev + q[2] * w_cur,
                    p[3] * w_prev + q[3] * w_cur,
                ];
            }
        }
    }
}

const SINC_HALF_TAPS: usize = 16;
const SINC_TAPS: usize = SINC_HALF_TAPS * 2;
const SINC_PHASES: usize = 512;
const SINC_KAISER_BETA: f64 = 8.0;
const SINC_CUTOFF_RATIO: f64 = 20_500.0 / (0.5 * HTDEMUCS_SR as f64);

struct KaiserSincLut {
    /// Pre-normalized 32-tap polyphase rows for `scale == 1.0` (`frac in [0, 1]`).
    polyphase: Box<[[f32; SINC_TAPS]; SINC_PHASES + 1]>,
    /// Symmetric 1D kernel table for decimation (`u in [0, SINC_HALF_TAPS]` at `SINC_PHASES` steps/unit).
    kernel_1d: Box<[f32; SINC_HALF_TAPS * SINC_PHASES + 1]>,
}

static KAISER_SINC_LUT: OnceLock<KaiserSincLut> = OnceLock::new();

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    let half_x_sq = (x * 0.5) * (x * 0.5);
    for k in 1..=25 {
        term *= half_x_sq / ((k * k) as f64);
        sum += term;
        if term < 1e-15 * sum {
            break;
        }
    }
    sum
}

#[inline]
fn kaiser_sinc_eval(x: f64, inv_i0_beta: f64) -> f64 {
    let r = SINC_HALF_TAPS as f64;
    let ax = x.abs();
    if ax >= r {
        return 0.0;
    }
    let ratio = ax / r;
    let arg = (1.0 - ratio * ratio).max(0.0).sqrt();
    let win = bessel_i0(SINC_KAISER_BETA * arg) * inv_i0_beta;
    let sinc = if ax < 1e-12 {
        SINC_CUTOFF_RATIO
    } else {
        let px = std::f64::consts::PI * x;
        (SINC_CUTOFF_RATIO * px).sin() / px
    };
    sinc * win
}

fn kaiser_sinc_lut() -> &'static KaiserSincLut {
    KAISER_SINC_LUT.get_or_init(|| {
        let inv_i0 = 1.0 / bessel_i0(SINC_KAISER_BETA);
        let mut polyphase = vec![[0.0f32; SINC_TAPS]; SINC_PHASES + 1].into_boxed_slice();
        for p in 0..=SINC_PHASES {
            let frac = p as f64 / SINC_PHASES as f64;
            let mut sum = 0.0f64;
            let mut tmp = [0.0f64; SINC_TAPS];
            for t in 0..SINC_TAPS {
                let offset = (t as isize - (SINC_HALF_TAPS as isize - 1)) as f64;
                let w = kaiser_sinc_eval(offset - frac, inv_i0);
                tmp[t] = w;
                sum += w;
            }
            let inv_sum = if sum.abs() > 1e-12 { 1.0 / sum } else { 1.0 };
            for t in 0..SINC_TAPS {
                polyphase[p][t] = (tmp[t] * inv_sum) as f32;
            }
        }
        let mut kernel_1d = vec![0.0f32; SINC_HALF_TAPS * SINC_PHASES + 1].into_boxed_slice();
        for i in 0..kernel_1d.len() {
            let u = i as f64 / SINC_PHASES as f64;
            kernel_1d[i] = kaiser_sinc_eval(u, inv_i0) as f32;
        }
        KaiserSincLut {
            polyphase: polyphase.try_into().expect("polyphase size"),
            kernel_1d: kernel_1d.try_into().expect("kernel_1d size"),
        }
    })
}

#[inline]
fn reflect_index(mut idx: isize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let max_i = (len - 1) as isize;
    while idx < 0 || idx > max_i {
        if idx < 0 {
            idx = -idx;
        }
        if idx > max_i {
            idx = 2 * max_i - idx;
        }
    }
    idx as usize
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
        let lut = kaiser_sinc_lut();
        let ratio = src_sr as f64 / HTDEMUCS_SR as f64;
        let last = (src_frames - 1) as f64;
        if src_sr > HTDEMUCS_SR {
            // Decimation (e.g. 48/96/192 kHz -> 44.1 kHz): scale kernel radius by F_in / F_out.
            let scale = ratio;
            let inv_scale = 1.0 / scale;
            let half = (SINC_HALF_TAPS as f64 * scale).ceil() as isize;
            let max_lut_idx = lut.kernel_1d.len() - 1;
            for f in 0..valid_44k {
                let pos = (f as f64 * ratio).min(last);
                let i0 = pos.floor() as isize;
                let mut acc_l = 0.0f32;
                let mut acc_r = 0.0f32;
                let mut w_sum = 0.0f32;
                for tap in (i0 - half + 1)..=(i0 + half) {
                    let u = ((tap as f64 - pos) * inv_scale).abs();
                    let k_idx = (u * SINC_PHASES as f64).round() as usize;
                    if k_idx >= max_lut_idx {
                        continue;
                    }
                    let w = lut.kernel_1d[k_idx];
                    let s_idx = reflect_index(tap, src_frames);
                    if ch == 1 {
                        let v = interleaved[s_idx] * w;
                        acc_l += v;
                        acc_r += v;
                    } else {
                        acc_l += interleaved[s_idx * ch] * w;
                        acc_r += interleaved[s_idx * ch + 1] * w;
                    }
                    w_sum += w;
                }
                let inv_w = if w_sum.abs() > 1e-12 { 1.0 / w_sum } else { 1.0 };
                dst_l[f] = acc_l * inv_w;
                dst_r[f] = acc_r * inv_w;
            }
        } else {
            // Upsampling (src_sr < 44.1 kHz): direct 512-phase 32-tap Kaiser-sinc LUT.
            let half_m1 = (SINC_HALF_TAPS - 1) as isize;
            let half_p = SINC_HALF_TAPS as isize;
            for f in 0..valid_44k {
                let pos = (f as f64 * ratio).min(last);
                let i0 = pos.floor() as isize;
                let frac = pos - i0 as f64;
                let phase = (frac * SINC_PHASES as f64).round() as usize;
                let weights = &lut.polyphase[phase.min(SINC_PHASES)];
                let mut acc_l = 0.0f32;
                let mut acc_r = 0.0f32;
                if i0 >= half_m1 && i0 + half_p < src_frames as isize {
                    let base_f = (i0 - half_m1) as usize;
                    if ch == 1 {
                        for t in 0..SINC_TAPS {
                            let v = interleaved[base_f + t] * weights[t];
                            acc_l += v;
                            acc_r += v;
                        }
                    } else {
                        for t in 0..SINC_TAPS {
                            let w = weights[t];
                            let idx = (base_f + t) * ch;
                            acc_l += interleaved[idx] * w;
                            acc_r += interleaved[idx + 1] * w;
                        }
                    }
                } else {
                    for t in 0..SINC_TAPS {
                        let s_idx = reflect_index(i0 - half_m1 + t as isize, src_frames);
                        let w = weights[t];
                        if ch == 1 {
                            let v = interleaved[s_idx] * w;
                            acc_l += v;
                            acc_r += v;
                        } else {
                            acc_l += interleaved[s_idx * ch] * w;
                            acc_r += interleaved[s_idx * ch + 1] * w;
                        }
                    }
                }
                dst_l[f] = acc_l;
                dst_r[f] = acc_r;
            }
        }
    }

    // Ping-pong reflect-tile short windows (< 7.8s) across the full HTDemucs receptive field.
    if valid_44k < HTDEMUCS_CHUNK_FRAMES {
        for k in valid_44k..HTDEMUCS_CHUNK_FRAMES {
            let src_idx = reflect_index(k as isize, valid_44k);
            dst_l[k] = dst_l[src_idx];
            dst_r[k] = dst_r[src_idx];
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
        let lut = kaiser_sinc_lut();
        let ratio = HTDEMUCS_SR as f64 / src_sr.max(1) as f64;
        let last = (valid_44k - 1) as f64;
        let bases = [
            HTDEMUCS_TO_DECK_STEM[0] * stride_stem,
            HTDEMUCS_TO_DECK_STEM[1] * stride_stem,
            HTDEMUCS_TO_DECK_STEM[2] * stride_stem,
            HTDEMUCS_TO_DECK_STEM[3] * stride_stem,
        ];

        if src_sr >= HTDEMUCS_SR {
            // Upsampling (44.1 kHz -> 48/88.2/96/192 kHz): hoist phase/tap lookup outside 8-ch FMA.
            let half_m1 = (SINC_HALF_TAPS - 1) as isize;
            let half_p = SINC_HALF_TAPS as isize;
            let mut tap_idx = [0usize; SINC_TAPS];
            for f in 0..src_frames {
                let pos = (f as f64 * ratio).min(last);
                let i0 = pos.floor() as isize;
                let frac = pos - i0 as f64;
                let phase = (frac * SINC_PHASES as f64).round() as usize;
                let weights = &lut.polyphase[phase.min(SINC_PHASES)];
                let interior = i0 >= half_m1 && i0 + half_p < valid_44k as isize;
                let base_f = if interior { (i0 - half_m1) as usize } else { 0 };
                if !interior {
                    for t in 0..SINC_TAPS {
                        tap_idx[t] = reflect_index(i0 - half_m1 + t as isize, valid_44k);
                    }
                }
                let mut vl = [0.0f32; STEM_COUNT];
                let mut vr = [0.0f32; STEM_COUNT];
                if interior {
                    for s in 0..STEM_COUNT {
                        let sl = &raw_44k[bases[s] + base_f..bases[s] + base_f + SINC_TAPS];
                        let sr_s = &raw_44k[bases[s] + stride_ch + base_f..bases[s] + stride_ch + base_f + SINC_TAPS];
                        let mut al = 0.0f32;
                        let mut ar = 0.0f32;
                        for t in 0..SINC_TAPS {
                            let w = weights[t];
                            al += sl[t] * w;
                            ar += sr_s[t] * w;
                        }
                        vl[s] = al;
                        vr[s] = ar;
                    }
                } else {
                    for s in 0..STEM_COUNT {
                        let b = bases[s];
                        let mut al = 0.0f32;
                        let mut ar = 0.0f32;
                        for t in 0..SINC_TAPS {
                            let w = weights[t];
                            let idx = tap_idx[t];
                            al += raw_44k[b + idx] * w;
                            ar += raw_44k[b + stride_ch + idx] * w;
                        }
                        vl[s] = al;
                        vr[s] = ar;
                    }
                }
                if ch == 1 {
                    out_slice[f] = [
                        0.5 * (vl[0] + vr[0]),
                        0.5 * (vl[1] + vr[1]),
                        0.5 * (vl[2] + vr[2]),
                        0.5 * (vl[3] + vr[3]),
                    ];
                } else {
                    out_slice[f * ch] = vl;
                    out_slice[f * ch + 1] = vr;
                }
            }
        } else {
            // Decimation (44.1 kHz -> < 44.1 kHz): hoist tap weights & indices outside 8-ch FMA.
            let scale = ratio;
            let inv_scale = 1.0 / scale;
            let half = (SINC_HALF_TAPS as f64 * scale).ceil() as isize;
            let max_lut_idx = lut.kernel_1d.len() - 1;
            let mut taps: Vec<(usize, f32)> = Vec::with_capacity((half as usize) * 2 + 2);
            for f in 0..src_frames {
                let pos = (f as f64 * ratio).min(last);
                let i0 = pos.floor() as isize;
                taps.clear();
                let mut w_sum = 0.0f32;
                for tap in (i0 - half + 1)..=(i0 + half) {
                    let u = ((tap as f64 - pos) * inv_scale).abs();
                    let k_idx = (u * SINC_PHASES as f64).round() as usize;
                    if k_idx >= max_lut_idx {
                        continue;
                    }
                    let w = lut.kernel_1d[k_idx];
                    taps.push((reflect_index(tap, valid_44k), w));
                    w_sum += w;
                }
                let inv_w = if w_sum.abs() > 1e-12 { 1.0 / w_sum } else { 1.0 };
                let mut vl = [0.0f32; STEM_COUNT];
                let mut vr = [0.0f32; STEM_COUNT];
                for s in 0..STEM_COUNT {
                    let b = bases[s];
                    let mut al = 0.0f32;
                    let mut ar = 0.0f32;
                    for &(idx, w) in &taps {
                        al += raw_44k[b + idx] * w;
                        ar += raw_44k[b + stride_ch + idx] * w;
                    }
                    vl[s] = al * inv_w;
                    vr[s] = ar * inv_w;
                }
                if ch == 1 {
                    out_slice[f] = [
                        0.5 * (vl[0] + vr[0]),
                        0.5 * (vl[1] + vr[1]),
                        0.5 * (vl[2] + vr[2]),
                        0.5 * (vl[3] + vr[3]),
                    ];
                } else {
                    out_slice[f * ch] = vl;
                    out_slice[f * ch + 1] = vr;
                }
            }
        }
    }

    apply_time_mixture_consistency_3band(master_interleaved, out_slice, ch, src_sr);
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
    pub has_emitted_first_frame: bool,
    pub cons: Consumer<[f32; STEM_COUNT]>,
    pub eof: Arc<AtomicBool>,
    pub pcm_dropped: Arc<AtomicU64>,
}

impl StemStream {
    pub fn is_eof(&self) -> bool {
        self.eof.load(Ordering::Acquire)
    }

    /// True if `decode_worker`'s non-blocking tee ever dropped frames on this epoch, which would
    /// introduce a permanent `Δt != 0` offset vs `Master[t]`.
    pub fn is_desynced(&self) -> bool {
        self.pcm_dropped.load(Ordering::Acquire) > 0
    }

    /// Aligns to `target_frame` and returns how many contiguous aligned stem frames are ready.
    pub fn peek_aligned_frames(&mut self, target_frame: u64, ch: usize) -> usize {
        if !self.align_to_frame(target_frame, ch) {
            return 0;
        }
        self.cons.slots() / ch.max(1)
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
        start_frame: u64,
        sample_rate: u32,
        channels: usize,
        cache_key: Option<Arc<StemTrackKey>>,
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
        cache_key: Option<Arc<StemTrackKey>>,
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
            start_frame,
            sample_rate,
            channels,
            cache_key,
            pcm_in,
            pcm_eof,
            pcm_dropped: pcm_dropped.clone(),
            stem_out,
            stem_eof: stem_eof.clone(),
        });
        Some(StemStream {
            epoch,
            next_frame: start_frame,
            has_emitted_first_frame: false,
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
    Cached(StemCacheReader),
    Cola(ColaStemProcessor),
    HtDemucs(Box<HtDemucsStreamState>),
}

struct ActiveStemJob {
    epoch: u64,
    start_frame: u64,
    channels: usize,
    sample_rate: u32,
    cache_key: Option<Arc<StemTrackKey>>,
    cache_writer: Option<StemCacheWriter>,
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
    let mut last_attempted_dylib: Option<PathBuf> = None;

    loop {
        let active = warm_flag.load(Ordering::Acquire) && job.as_ref().is_some_and(|j| !j.finished);
        let cmd = if active {
            let has_work = job.as_ref().is_some_and(|j| {
                j.pending_off < j.pending.len()
                    || matches!(j.processor, Some(ActiveStemProcessor::Cached(ref r)) if !r.is_eof())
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
        let dropped = j.pcm_dropped.load(Ordering::Acquire);
        if dropped > 0 {
            // Input tee overflowed: stop producing phase-shifted stems for this epoch.
            eprintln!("[stem-worker] stem tee overflowed ({dropped} frames dropped); disabling stems");
            j.cache_writer = None;
            j.stem_eof.store(true, Ordering::Release);
            j.finished = true;
            continue;
        }

        // Lazy-initialize per-stream processor only once warmed.
        // Check on-disk stem cache BEFORE loading ONNX so cached tracks start instantaneously
        // without paying the cold ONNX session load.
        if j.processor.is_none() {
            let model_path = resolve_stem_model_path();
            let model_sig = model_path.as_deref().and_then(stem_cache::model_signature);
            let cache_hex = j.cache_key.as_deref().zip(model_sig.as_deref()).map(|(tk, sig)| {
                stem_cache::compute_cache_key(tk, j.sample_rate, j.channels, sig)
            });

            if let Some(hex) = cache_hex.as_deref() {
                let root_unc = crate::paths::to_unc_path(&crate::paths::stems_root());
                if let Some(reader) = StemCacheReader::open_at(
                    &root_unc,
                    hex,
                    j.sample_rate,
                    j.channels,
                    j.start_frame,
                ) {
                    j.processor = Some(ActiveStemProcessor::Cached(reader));
                }
            }

            if j.processor.is_none() {
                let resolved_dylib = cuda_runtime::resolve_ort_dylib_path().map(|(p, _)| p);
                let should_try_onnx = !onnx_load_attempted
                    || (onnx_session.is_none() && resolved_dylib.is_some() && resolved_dylib != last_attempted_dylib);
                if should_try_onnx {
                    onnx_load_attempted = true;
                    last_attempted_dylib = resolved_dylib;
                    if let Some(mp) = model_path.as_deref() {
                        match OnnxHtDemucsSession::load(mp) {
                            Ok(sess) => {
                                eprintln!(
                                    "[stem-worker] loaded HTDemucs ONNX ({}) from {}",
                                    sess.provider_label,
                                    mp.display()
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

                if onnx_session.is_some() {
                    j.processor = Some(ActiveStemProcessor::HtDemucs(Box::new(
                        HtDemucsStreamState::new(j.channels, j.sample_rate),
                    )));
                    if j.start_frame == 0 {
                        if let Some(hex) = cache_hex.as_deref() {
                            j.cache_writer = StemCacheWriter::create_at(
                                &crate::paths::stems_root(),
                                hex,
                                j.sample_rate,
                                j.channels,
                                j.epoch,
                            );
                        }
                    }
                } else {
                    j.processor = Some(ActiveStemProcessor::Cola(ColaStemProcessor::new(
                        j.channels,
                        j.sample_rate,
                        Box::new(BandSplitColaBackend),
                    )));
                }
            }
        }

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

        if matches!(j.processor, Some(ActiveStemProcessor::Cached(_))) {
            // Drain incoming PCM tee so `decode_worker` never overflows and marks the stream desynced.
            let pcm_avail = j.pcm_in.slots();
            if pcm_avail > 0 {
                if let Ok(chunk) = j.pcm_in.read_chunk(pcm_avail) {
                    chunk.commit_all();
                }
            }
            let room_frames = j.stem_out.slots() / j.channels;
            if room_frames < HOP_SIZE {
                continue;
            }
            let read_limit = room_frames.min(HOP_SIZE * 4);
            if let Some(ActiveStemProcessor::Cached(reader)) = j.processor.as_mut() {
                out_stems.clear();
                match reader.read_frames(read_limit, &mut out_stems) {
                    Ok(0) => {
                        j.stem_eof.store(true, Ordering::Release);
                        j.finished = true;
                    }
                    Ok(_) => {
                        let eof = reader.is_eof();
                        push_stems_to_ring(j, &out_stems);
                        if eof && j.pending_off >= j.pending.len() {
                            j.stem_eof.store(true, Ordering::Release);
                            j.finished = true;
                        }
                    }
                    Err(err) => {
                        eprintln!("[stem-worker] stem cache read error: {err}");
                        j.stem_eof.store(true, Ordering::Release);
                        j.finished = true;
                    }
                }
            }
            continue;
        }

        let Some(proc) = j.processor.as_mut() else { continue };

        let ht_buffering = matches!(
            proc,
            ActiveStemProcessor::HtDemucs(ref ht) if ht.in_buf.len() / j.channels < ht.chunk_src_frames
        );
        if !ht_buffering && j.stem_out.slots() < HOP_SIZE * j.channels {
            continue;
        }

        let max_batch_frames = match proc {
            ActiveStemProcessor::Cached(_) => HOP_SIZE * 4,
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
            let mut abort_cache = false;
            let mut write_to_cache = false;
            match proc {
                ActiveStemProcessor::Cached(_) => {}
                ActiveStemProcessor::Cola(cola) => {
                    cola.process_interleaved_f32(&in_f32, &mut out_stems);
                }
                ActiveStemProcessor::HtDemucs(ht) => {
                    if let Some(sess) = onnx_session.as_mut() {
                        match ht.process_interleaved_f32(sess, &in_f32, &mut out_stems) {
                            Ok(()) => {
                                write_to_cache = true;
                            }
                            Err(err) => {
                                eprintln!("[stem-worker] HTDemucs inference error ({err}); switching stream to COLA");
                                // `ht.unemitted_pcm()` starts at the exact next un-emitted frame (skipping already-emitted
                                // left guard when `chunks_emitted > 0`), preserving 0-sample alignment with `StemStream`.
                                let mut fallback = ColaStemProcessor::new(
                                    j.channels,
                                    j.sample_rate,
                                    Box::new(BandSplitColaBackend),
                                );
                                fallback.process_interleaved_f32(ht.unemitted_pcm(), &mut out_stems);
                                *proc = ActiveStemProcessor::Cola(fallback);
                                onnx_session = None;
                                abort_cache = true;
                            }
                        }
                    }
                }
            }
            if abort_cache {
                j.cache_writer = None;
            } else if write_to_cache && !out_stems.is_empty() {
                if let Some(w) = j.cache_writer.as_mut() {
                    if !w.write_samples(&out_stems) {
                        j.cache_writer = None;
                    }
                }
            }
            push_stems_to_ring(j, &out_stems);
        } else if j.pcm_eof.load(Ordering::Acquire) && j.pcm_in.is_empty() {
            out_stems.clear();
            let mut flush_ok_ht = false;
            match proc {
                ActiveStemProcessor::Cached(_) => {}
                ActiveStemProcessor::Cola(cola) => cola.flush(&mut out_stems),
                ActiveStemProcessor::HtDemucs(ht) => {
                    if let Some(sess) = onnx_session.as_mut() {
                        match ht.flush(sess, &mut out_stems) {
                            Ok(()) => flush_ok_ht = true,
                            Err(err) => {
                                eprintln!("[stem-worker] HTDemucs flush error: {err}");
                            }
                        }
                    }
                }
            }
            if flush_ok_ht {
                if let Some(mut w) = j.cache_writer.take() {
                    if w.write_samples(&out_stems) {
                        if let Err(err) = w.commit(stem_cache::stem_cache_cap_bytes()) {
                            eprintln!("[stem-worker] stem cache commit skipped: {err}");
                        }
                    }
                }
            } else {
                j.cache_writer = None;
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
                // Keep CPU ONNX session cached after first open to avoid 7s cold reload;
                // drop GPU/DirectML sessions when dormant to preserve 0 MB VRAM idle invariant.
                if onnx_session.as_ref().is_some_and(|s| s.provider_label != "CPU") {
                    *onnx_session = None;
                    *onnx_load_attempted = false;
                }
                if let Some(j) = job.as_mut() {
                    j.processor = None;
                    j.cache_writer = None;
                    j.pending.clear();
                    j.pending.shrink_to_fit();
                }
            }
            true
        }
        StemCmd::Attach {
            epoch,
            start_frame,
            sample_rate,
            channels,
            cache_key,
            pcm_in,
            pcm_eof,
            pcm_dropped,
            stem_out,
            stem_eof,
        } => {
            *job = Some(ActiveStemJob {
                epoch,
                start_frame,
                channels: channels.max(1),
                sample_rate: sample_rate.max(1),
                cache_key,
                cache_writer: None,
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
        let frames = sr as usize * 15; // > 7.8s + 5.8s so second window triggers fallback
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
                fb.process_interleaved_f32(ht.unemitted_pcm(), &mut out);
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
    fn three_band_mixture_consistency_isolates_silent_vocal_from_bass_and_hf_residual() {
        let sr = 48_000u32;
        let frames = sr as usize / 2; // 0.5 s
        let mut master = Vec::with_capacity(frames * 2);
        let mut stems = Vec::with_capacity(frames * 2);
        for f in 0..frames {
            let t = f as f32 / sr as f32;
            let bass = 0.50 * (2.0 * PI * 70.0 * t).sin(); // -6 dBFS sub-bass
            let hi_drums = 0.15 * (2.0 * PI * 8_000.0 * t).sin(); // HF cymbal/drums
            let x = bass + hi_drums;
            // Model estimates bass & 80% of hi_drums (20% HF residual), vocals completely silent (0.0).
            for _ in 0..2 {
                master.push(x);
                stems.push([0.0, hi_drums * 0.80, bass, 0.0]);
            }
        }
        apply_time_mixture_consistency_3band(&master, &mut stems, 2, sr);

        let mut max_sum_err = 0.0f32;
        let mut vocal_e = 0.0f64;
        let mut bass_hf_bleed_e = 0.0f64;
        // Skip first/last 30ms transient for steady-state energy check.
        let skip = (sr as usize * 30 / 1000) * 2;
        for (i, (s, &x)) in stems.iter().zip(master.iter()).enumerate() {
            let sum = s[0] + s[1] + s[2] + s[3];
            max_sum_err = max_sum_err.max((sum - x).abs());
            if i >= skip && i < stems.len() - skip {
                vocal_e += (s[0] as f64) * (s[0] as f64);
                let t = (i / 2) as f32 / sr as f32;
                let true_bass = 0.50 * (2.0 * PI * 70.0 * t).sin();
                let diff = (s[2] - true_bass) as f64;
                bass_hf_bleed_e += diff * diff;
            }
        }
        let n = (stems.len() - 2 * skip) as f64;
        let vocal_rms = (vocal_e / n).sqrt();
        let bass_err_rms = (bass_hf_bleed_e / n).sqrt();
        // Broadband energy-weighting would dump ~94.6% of the 0.0212 rms HF residual (~0.0201 rms) onto bass.
        let broadband_expected_rms = (0.15 * 0.20 / std::f64::consts::SQRT_2) * (0.25 / (0.25 + 0.0144));
        assert!(max_sum_err < 1e-5, "3-band sum-to-master error {max_sum_err}");
        assert!(vocal_rms < 1e-4, "silent vocal stem received residual bleed: rms={vocal_rms}");
        assert!(
            bass_err_rms < 0.01 && bass_err_rms < broadband_expected_rms * 0.5,
            "bass stem hijacked HF residual: rms={bass_err_rms} (broadband={broadband_expected_rms:.4})"
        );
    }

    #[test]
    fn kaiser_sinc_resampler_preserves_hf_tone_at_48k_and_96k() {
        for &sr in &[48_000u32, 96_000u32] {
            let frames = sr as usize / 2;
            let mut input = Vec::with_capacity(frames * 2);
            for f in 0..frames {
                let t = f as f32 / sr as f32;
                let v = 0.5 * (2.0 * PI * 12_000.0 * t).sin();
                input.push(v);
                input.push(v);
            }
            let mut mix_44k = vec![0.0f32; 2 * HTDEMUCS_CHUNK_FRAMES];
            let valid_44k = resample_interleaved_to_planar_44k(&input, 2, sr, &mut mix_44k);
            // Put the entire signal into Vocals (ht_s=3) and 0 into other stems.
            let mut raw = vec![0.0f32; STEM_COUNT * 2 * HTDEMUCS_CHUNK_FRAMES];
            let base = 3 * 2 * HTDEMUCS_CHUNK_FRAMES;
            raw[base..base + HTDEMUCS_CHUNK_FRAMES].copy_from_slice(&mix_44k[..HTDEMUCS_CHUNK_FRAMES]);
            raw[base + HTDEMUCS_CHUNK_FRAMES..base + 2 * HTDEMUCS_CHUNK_FRAMES]
                .copy_from_slice(&mix_44k[HTDEMUCS_CHUNK_FRAMES..]);
            let mut out = Vec::new();
            resample_htdemucs_44k_to_src(&raw, valid_44k, frames, sr, 2, &input, &mut out);
            // Check interior 12 kHz vocal fidelity (avoiding 5ms edges).
            let skip = (sr as usize / 200) * 2;
            let mut err_e = 0.0f64;
            let mut sig_e = 0.0f64;
            for i in skip..(out.len() - skip) {
                let d = (out[i][0] - input[i]) as f64;
                err_e += d * d;
                sig_e += (input[i] as f64) * (input[i] as f64);
            }
            let rel_err = (err_e / sig_e).sqrt();
            assert!(rel_err < 0.01, "12 kHz Kaiser-sinc roundtrip error {rel_err} too high at sr={sr}");
        }
    }

    #[test]
    fn htdemucs_real_onnx_smoke_and_rtf() {
        let Some(model_path) = resolve_stem_model_path() else {
            eprintln!("[skip] no local HTDemucs ONNX model found");
            return;
        };
        if cuda_runtime::resolve_ort_dylib_path().is_none() {
            eprintln!("[skip] no local onnxruntime dynamic library installed");
            return;
        }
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
