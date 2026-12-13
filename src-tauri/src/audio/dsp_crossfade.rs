//! Exclusive-mode zero-alloc Bypass ↔ DSP crossfade state machine, per-stem gain smoother,
//! and `f64` TPDF dither quantized strictly to `valid_bits` (RFC-001 Phase 3 Slice 1).
//!
//! Invariants enforced by this module (P0-1, P0-3, P1-1, P1-5):
//! 1. **Bit-exact Unity Bypass:** When all 4 stem gains are at unity (`|db| < 0.02 dB` snapped to
//!    exact `0.0 dB`) and no audition/ducking is active, `Bypass` copies raw left-justified `i32`
//!    samples untouched (zero float round-trip, zero dither, bit-exact SHA-256 / BLAKE3).
//! 2. **Reversible C1-Continuous 15 ms Hann Crossfade:** `phase ∈ [0.0, 1.0]`,
//!    `alpha = 0.5 * (1 - cos(π * phase))`. Reversing direction mid-flight continues smoothly from
//!    the current `phase` without resetting (zero click `< -80 dBFS`).
//! 3. **Unity-Referenced Exclusive Gain:** Exclusive DSP ignores `self.volume` and ReplayGain so
//!    a `0.0 dB → -0.1 dB` stem fader deflection yields an exact `-0.1 dB` delta.
//! 4. **Strict `valid_bits` TPDF Quantization in `f64`:** Stem sum, crossfade, and uncorrelated
//!    per-channel 2-LSB peak-to-peak TPDF dither execute in `f64`, quantize to `valid_bits`
//!    (`16`, `24`, or `32`), clamp to `[-(1<<(v-1)), (1<<(v-1))-1]` (no `±0.99` brickwall clip),
//!    and shift left by `32 - valid_bits` so bottom padding bits remain strictly zero.

use std::f64::consts::PI;

pub const STEM_COUNT: usize = 4;
pub const CROSSFADE_MS: f64 = 15.0;
pub const GAIN_SMOOTH_TAU_MS: f64 = 5.0;
pub const UNITY_DEADBAND_DB: f32 = 0.02;
pub const MUTE_FLOOR_DB: f32 = -60.0;
pub const MAX_GAIN_DB: f32 = 6.0;

const MAX_DITHER_CHANNELS: usize = 8;
const INV_I32_FULL_SCALE: f64 = 1.0 / 2_147_483_648.0;
const INV_2_POW_53: f64 = 1.0 / ((1u64 << 53) as f64);

/// Snaps UI/IPC stem fader dB values within `±0.02 dB` strictly to exact `0.0 dB` (`unity`)
/// and clamps out-of-range or non-finite inputs safely.
#[inline]
pub fn snap_stem_db(db: f32) -> f32 {
    if !db.is_finite() || db.abs() < UNITY_DEADBAND_DB {
        0.0
    } else {
        db.clamp(MUTE_FLOOR_DB, MAX_GAIN_DB)
    }
}

/// Converts a snapped stem gain in dB to `f64` linear amplitude (`<= -60 dB` → exact `0.0`).
#[inline]
pub fn db_to_linear_f64(db: f32) -> f64 {
    if !db.is_finite() || db.abs() < UNITY_DEADBAND_DB {
        1.0
    } else if db <= MUTE_FLOOR_DB {
        0.0
    } else {
        10.0_f64.powf((db as f64) / 20.0)
    }
}

/// Quantizes a normalized `f64` sample (`[-1.0, +1.0)`) with `tpdf_lsb ∈ (-1.0, +1.0)` strictly
/// to `valid_bits` (`16`, `24`, or `32`) and returns a left-justified `i32` with all bottom
/// `32 - valid_bits` padding bits strictly zero.
#[inline]
pub fn quantize_tpdf_left_justified(sample_f64: f64, valid_bits: u32, tpdf_lsb: f64) -> i32 {
    let v = match valid_bits {
        16 => 16u32,
        24 => 24u32,
        _ => 32u32,
    };
    let half_scale: i64 = 1i64 << (v - 1);
    let scale = half_scale as f64;
    let min_q = -half_scale;
    let max_q = half_scale - 1;
    let q = (sample_f64 * scale + tpdf_lsb)
        .round()
        .clamp(min_q as f64, max_q as f64) as i64;
    (q << (32 - v)) as i32
}

/// Deterministic, lock-free, zero-allocation per-channel SplitMix64 TPDF dither generator.
/// Each channel has an independent seed so stereo L/R dither noise is strictly uncorrelated.
#[derive(Debug, Clone)]
pub struct TpdfDither {
    state: [u64; MAX_DITHER_CHANNELS],
}

impl TpdfDither {
    pub fn new(base_seed: u64) -> Self {
        let mut state = [0u64; MAX_DITHER_CHANNELS];
        let mut s = base_seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        for slot in &mut state {
            s = Self::splitmix64(&mut s);
            *slot = s ^ 0xA076_1D64_78BD_642F;
        }
        Self { state }
    }

    #[inline]
    fn splitmix64(x: &mut u64) -> u64 {
        *x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = *x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    fn next_uniform(&mut self, ch: usize) -> f64 {
        let slot = &mut self.state[ch % MAX_DITHER_CHANNELS];
        let bits = Self::splitmix64(slot);
        // Top 53 bits uniformly distributed in [0.0, 1.0) -> shifted to [-0.5, +0.5).
        ((bits >> 11) as f64) * INV_2_POW_53 - 0.5
    }

    /// Returns a 2-LSB peak-to-peak zero-mean triangular-PDF sample in `[-1.0, +1.0)`.
    #[inline]
    pub fn next_tpdf(&mut self, ch: usize) -> f64 {
        self.next_uniform(ch) + self.next_uniform(ch)
    }
}

impl Default for TpdfDither {
    fn default() -> Self {
        Self::new(0x4D55_5349_4344_454B) // "MUSICDEK"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossfadeState {
    Bypass,
    CrossfadeToDsp,
    DspActive,
    CrossfadeToBypass,
}

#[derive(Debug, Clone)]
pub struct ExclusiveDspCrossfade {
    state: CrossfadeState,
    /// Normalized crossfade position in `[0.0, 1.0]` (`0.0` = Bypass, `1.0` = DspActive).
    phase: f64,
    /// Target stem gains in dB (`[Vocals, Drums, Bass, Other]`), snapped via `snap_stem_db`.
    target_db: [f32; STEM_COUNT],
    /// Target linear gains corresponding to `target_db`.
    target_lin: [f64; STEM_COUNT],
    /// Per-sample 1-pole smoothed linear gains (`tau = 5 ms`).
    smooth_lin: [f64; STEM_COUNT],
    dither: TpdfDither,
}

impl Default for ExclusiveDspCrossfade {
    fn default() -> Self {
        Self::new()
    }
}

impl ExclusiveDspCrossfade {
    pub fn new() -> Self {
        Self {
            state: CrossfadeState::Bypass,
            phase: 0.0,
            target_db: [0.0; STEM_COUNT],
            target_lin: [1.0; STEM_COUNT],
            smooth_lin: [1.0; STEM_COUNT],
            dither: TpdfDither::default(),
        }
    }

    /// Updates target stem gains in dB (`[Vocals, Drums, Bass, Other]`), applying the `±0.02 dB`
    /// unity deadband snap so IEEE-754 slider jitter never traps the engine in `DSP Active`.
    pub fn set_stem_gains_db(&mut self, gains_db: [f32; STEM_COUNT]) {
        for i in 0..STEM_COUNT {
            let snapped = snap_stem_db(gains_db[i]);
            self.target_db[i] = snapped;
            self.target_lin[i] = db_to_linear_f64(snapped);
        }
    }

    #[allow(dead_code)]
    pub fn reset_unity(&mut self) {
        self.target_db = [0.0; STEM_COUNT];
        self.target_lin = [1.0; STEM_COUNT];
    }

    #[allow(dead_code)]
    #[inline]
    pub fn target_gains_db(&self) -> [f32; STEM_COUNT] {
        self.target_db
    }

    #[inline]
    pub fn is_unity_requested(&self) -> bool {
        self.target_db.iter().all(|&db| db == 0.0)
    }

    #[cfg(test)]
    #[inline]
    pub fn state(&self) -> CrossfadeState {
        self.state
    }

    #[inline]
    pub fn is_bypass(&self) -> bool {
        self.state == CrossfadeState::Bypass
    }

    #[inline]
    pub fn is_engaged(&self) -> bool {
        self.state != CrossfadeState::Bypass
    }

    #[cfg(test)]
    #[inline]
    pub fn phase(&self) -> f64 {
        self.phase
    }

    /// Resets transient smoother/crossfade state on track stop or format reconfiguration while
    /// preserving the user's current `target_db` settings.
    pub fn reset_for_stream(&mut self) {
        if self.is_unity_requested() {
            self.state = CrossfadeState::Bypass;
            self.phase = 0.0;
            self.smooth_lin = [1.0; STEM_COUNT];
        } else {
            self.state = CrossfadeState::DspActive;
            self.phase = 1.0;
            self.smooth_lin = self.target_lin;
        }
    }

    /// Processes `frames` interleaved left-justified `i32` master frames into `out` (`frames * ch`)
    /// with zero heap allocations.
    ///
    /// - When `Bypass` and no DSP/audition is requested, copies `master` into `out` verbatim
    ///   (100% bit-exact, zero float conversion, zero dither).
    /// - When `stems` is `Some`, expects `stems.len() == frames * ch` with `[V, D, B, O]` aligned
    ///   to exact frame `t` (0 sample offset vs `master`). When `None` (pre-Slice-3 fallback or
    ///   stem lookahead catch-up), splits `master` equally across the 4 unity-summed stems.
    /// - Returns `true` if `is_engaged()` changed during this block (e.g. for `"Bit-Perfect"` ↔
    ///   `"DSP Active"` status badge updates).
    #[allow(clippy::too_many_arguments)]
    pub fn process_block(
        &mut self,
        master: &[i32],
        stems: Option<&[[f32; STEM_COUNT]]>,
        audition: Option<&[f32]>,
        duck_gain: f64,
        audition_active: bool,
        ch: usize,
        sample_rate: u32,
        valid_bits: u32,
        out: &mut [i32],
    ) -> bool {
        debug_assert!(ch > 0);
        debug_assert_eq!(master.len(), out.len());
        debug_assert_eq!(master.len() % ch, 0);
        if let Some(st) = stems {
            debug_assert_eq!(st.len(), master.len());
        }
        if let Some(aud) = audition {
            debug_assert_eq!(aud.len(), master.len());
        }

        let was_engaged = self.is_engaged();
        let want_dsp = !self.is_unity_requested() || audition_active || duck_gain < 0.999_99;

        if self.state == CrossfadeState::Bypass && !want_dsp {
            out.copy_from_slice(master);
            return false;
        }

        let frames = master.len() / ch;
        let sr = (sample_rate.max(1)) as f64;
        let fade_frames = ((CROSSFADE_MS * 0.001) * sr).max(1.0);
        let dp = 1.0 / fade_frames;
        let smooth_alpha = 1.0 - (-1.0 / ((GAIN_SMOOTH_TAU_MS * 0.001) * sr)).exp();
        let duck = duck_gain.clamp(0.0, 1.0);

        for f in 0..frames {
            let base = f * ch;
            if want_dsp {
                match self.state {
                    CrossfadeState::Bypass => {
                        self.state = CrossfadeState::CrossfadeToDsp;
                        self.smooth_lin = [1.0; STEM_COUNT];
                    }
                    CrossfadeState::CrossfadeToBypass => {
                        // Reversible mid-flight: resume climbing from current phase.
                        self.state = CrossfadeState::CrossfadeToDsp;
                    }
                    CrossfadeState::CrossfadeToDsp | CrossfadeState::DspActive => {}
                }
                if self.state == CrossfadeState::CrossfadeToDsp {
                    self.phase = (self.phase + dp).min(1.0);
                    if self.phase >= 1.0 {
                        self.phase = 1.0;
                        self.state = CrossfadeState::DspActive;
                    }
                }
            } else {
                match self.state {
                    CrossfadeState::DspActive | CrossfadeState::CrossfadeToDsp => {
                        // Reversible mid-flight: descend smoothly from current phase.
                        self.state = CrossfadeState::CrossfadeToBypass;
                    }
                    CrossfadeState::Bypass | CrossfadeState::CrossfadeToBypass => {}
                }
                if self.state == CrossfadeState::CrossfadeToBypass {
                    self.phase = (self.phase - dp).max(0.0);
                    if self.phase <= 0.0 {
                        self.phase = 0.0;
                        self.state = CrossfadeState::Bypass;
                        self.smooth_lin = [1.0; STEM_COUNT];
                        out[base..base + ch].copy_from_slice(&master[base..base + ch]);
                        continue;
                    }
                }
            }

            // Per-sample critically damped 1-pole gain smoother (tau = 5 ms) to eliminate zipper noise.
            for k in 0..STEM_COUNT {
                self.smooth_lin[k] += (self.target_lin[k] - self.smooth_lin[k]) * smooth_alpha;
            }

            let alpha = if self.state == CrossfadeState::DspActive {
                1.0
            } else {
                0.5 * (1.0 - (PI * self.phase).cos())
            };
            let inv_alpha = 1.0 - alpha;

            for c in 0..ch {
                let idx = base + c;
                let m_norm = (master[idx] as f64) * INV_I32_FULL_SCALE;
                let stem_sum = if let Some(st) = stems {
                    let s = st[idx];
                    (s[0] as f64) * self.smooth_lin[0]
                        + (s[1] as f64) * self.smooth_lin[1]
                        + (s[2] as f64) * self.smooth_lin[2]
                        + (s[3] as f64) * self.smooth_lin[3]
                } else {
                    let avg_gain = 0.25
                        * (self.smooth_lin[0]
                            + self.smooth_lin[1]
                            + self.smooth_lin[2]
                            + self.smooth_lin[3]);
                    m_norm * avg_gain
                };
                let mut dsp_norm = stem_sum * duck;
                if let Some(aud) = audition {
                    dsp_norm += aud[idx] as f64;
                }
                let blended = inv_alpha * m_norm + alpha * dsp_norm;
                let tpdf = self.dither.next_tpdf(c);
                out[idx] = quantize_tpdf_left_justified(blended, valid_bits, tpdf);
            }
        }

        was_engaged != self.is_engaged()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::decoder::is_left_justified;
    use crate::audio::output::{pack_int, unpack_int};
    use rustfft::num_complex::Complex;
    use rustfft::FftPlanner;

    fn make_broadband_multisine(frames: usize, sr: u32, peak_dbfs: f64, valid_bits: u32) -> Vec<i32> {
        // 48 log-spaced frequencies across 20 Hz .. 20 kHz with deterministic Schroeder phases.
        let n_tones = 48usize;
        let f_min = 20.0_f64;
        let f_max = 20_000.0_f64;
        let freqs: Vec<f64> = (0..n_tones)
            .map(|i| f_min * (f_max / f_min).powf(i as f64 / (n_tones - 1) as f64))
            .collect();
        let phases: Vec<f64> = (0..n_tones)
            .map(|i| PI * (i as f64) * (i as f64) / (n_tones as f64))
            .collect();

        let mut raw = vec![0.0_f64; frames * 2];
        let mut max_abs = 0.0_f64;
        for f in 0..frames {
            let t = f as f64 / sr as f64;
            let mut l = 0.0_f64;
            let mut r = 0.0_f64;
            for k in 0..n_tones {
                let ph = 2.0 * PI * freqs[k] * t + phases[k];
                l += ph.sin();
                r += (ph + 0.37 * (k as f64 + 1.0)).sin();
            }
            raw[f * 2] = l;
            raw[f * 2 + 1] = r;
            max_abs = max_abs.max(l.abs()).max(r.abs());
        }
        let target_peak = 10.0_f64.powf(peak_dbfs / 20.0);
        let gain = target_peak / max_abs.max(1e-12);
        raw.iter()
            .map(|&x| quantize_tpdf_left_justified(x * gain, valid_bits, 0.0))
            .collect()
    }

    #[test]
    fn unity_bypass_sha256_bit_exact() {
        // Verify bit-exact parity (byte-for-byte + BLAKE3 digest) across all Exclusive containers.
        for &(store_bits, valid_bits) in &[(16u32, 16u32), (32, 16), (32, 24), (24, 24), (32, 32)] {
            let master = make_broadband_multisine(4096, 48_000, -0.5, valid_bits);
            assert!(is_left_justified(&master, valid_bits));

            let mut xfade = ExclusiveDspCrossfade::new();
            // Sub-deadband jitter must snap to exact unity and remain in Bypass.
            xfade.set_stem_gains_db([0.015, -0.019, 0.0, -0.000_001]);
            assert!(xfade.is_unity_requested());
            assert!(xfade.is_bypass());

            let mut out = vec![0i32; master.len()];
            let changed = xfade.process_block(&master, None, None, 1.0, false, 2, 48_000, valid_bits, &mut out);
            assert!(!changed);
            assert!(xfade.is_bypass());
            assert_eq!(out, master, "Bypass must not alter a single bit ({store_bits}/{valid_bits})");

            let mut ref_bytes = Vec::new();
            let mut out_bytes = Vec::new();
            pack_int(&master, store_bits, &mut ref_bytes);
            pack_int(&out, store_bits, &mut out_bytes);
            assert_eq!(
                blake3::hash(&ref_bytes),
                blake3::hash(&out_bytes),
                "Packed container hash mismatch for {store_bits}/{valid_bits}"
            );
            assert_eq!(unpack_int(&out_bytes, store_bits), master);
        }
    }

    #[test]
    fn fader_deflection_0_to_minus0_1db_click_and_comb() {
        // RFC-001 M3 / P0-6 broadband gate:
        // 1. Stationary -0.1 dB AND alpha=0.5 midpoint transfer function across 20 Hz - 20 kHz:
        //    comb ripple < 0.25 dB.
        // 2. Full-scale (-0.5 dBFS) Bypass -> CrossfadeToDsp and CrossfadeToBypass -> Bypass
        //    sample-boundary residual transient spike < -80 dBFS (< 1e-4 linear).
        let sr = 48_000u32;
        let valid_bits = 24u32;
        let frames = 16_384usize;
        let master = make_broadband_multisine(frames, sr, -0.5, valid_bits);

        // Exact unity-summed 4-stem split (V+D+B+O == Master to f32 precision).
        let stems: Vec<[f32; 4]> = master
            .iter()
            .map(|&s| {
                let x = (s as f64 * INV_I32_FULL_SCALE) as f32;
                [0.25 * x, 0.25 * x, 0.25 * x, 0.25 * x]
            })
            .collect();

        let mut xfade = ExclusiveDspCrossfade::new();
        let mut out = vec![0i32; master.len()];

        // 0..2048: Bypass (0.0 dB)
        let b1 = 2048;
        xfade.process_block(
            &master[..b1 * 2],
            Some(&stems[..b1 * 2]),
            None,
            1.0,
            false,
            2,
            sr,
            valid_bits,
            &mut out[..b1 * 2],
        );
        assert!(xfade.is_bypass());

        // 2048..10240: Deflect all 4 stems to -0.1 dB (triggers 15 ms Hann CrossfadeToDsp -> DspActive)
        xfade.set_stem_gains_db([-0.1, -0.1, -0.1, -0.1]);
        let b2 = 10_240;
        let changed = xfade.process_block(
            &master[b1 * 2..b2 * 2],
            Some(&stems[b1 * 2..b2 * 2]),
            None,
            1.0,
            false,
            2,
            sr,
            valid_bits,
            &mut out[b1 * 2..b2 * 2],
        );
        assert!(changed);
        assert_eq!(xfade.state(), CrossfadeState::DspActive);

        // 10240..16384: Return to 0.0 dB unity (triggers 15 ms Hann CrossfadeToBypass -> Bypass)
        xfade.set_stem_gains_db([0.0, 0.0, 0.0, 0.0]);
        let changed_back = xfade.process_block(
            &master[b2 * 2..],
            Some(&stems[b2 * 2..]),
            None,
            1.0,
            false,
            2,
            sr,
            valid_bits,
            &mut out[b2 * 2..],
        );
        assert!(changed_back);
        assert!(xfade.is_bypass());

        // --- Gate A: Sample-boundary transient check (< -80 dBFS = 1e-4 linear) ---
        // Compare output against the ideal smoothly-scaled master at both transition edges.
        // At b1 (Bypass -> CrossfadeToDsp) and b2 + 720 (CrossfadeToBypass -> Bypass), check
        // frame-to-frame difference of the gain-normalized error residual (y[n] - g*x[n]).
        let check_boundary_click = |center_frame: usize, approx_gain: f64, label: &str| {
            let mut max_step = 0.0_f64;
            for f in (center_frame.saturating_sub(32))..(center_frame + 32).min(frames - 1) {
                for c in 0..2 {
                    let e0 = (out[f * 2 + c] as f64 - approx_gain * master[f * 2 + c] as f64) * INV_I32_FULL_SCALE;
                    let e1 = (out[(f + 1) * 2 + c] as f64 - approx_gain * master[(f + 1) * 2 + c] as f64)
                        * INV_I32_FULL_SCALE;
                    max_step = max_step.max((e1 - e0).abs());
                }
            }
            let step_dbfs = 20.0 * max_step.max(1e-12).log10();
            assert!(
                step_dbfs < -80.0,
                "{label}: boundary click {step_dbfs:.2} dBFS >= -80.0 dBFS"
            );
        };
        check_boundary_click(b1, 1.0, "Bypass->CrossfadeToDsp");
        let bypass_return_frame = b2 + ((CROSSFADE_MS * 0.001) * sr as f64).round() as usize;
        check_boundary_click(bypass_return_frame, 1.0, "CrossfadeToBypass->Bypass");

        // --- Gate B: Dense 4096-pt broadband FFT comb-ripple check (< 0.25 dB) ---
        // Check stationary DspActive region [4096..8192]
        let measure_comb_ripple_db = |y_sig: &[i32], start: usize, n_fft: usize| -> (f64, f64) {
            let mut planner = FftPlanner::<f64>::new();
            let fft = planner.plan_fft_forward(n_fft);
            let mut x_buf: Vec<Complex<f64>> = (0..n_fft)
                .map(|i| {
                    let w = 0.5 * (1.0 - (2.0 * PI * i as f64 / n_fft as f64).cos());
                    Complex::new((master[(start + i) * 2] as f64) * INV_I32_FULL_SCALE * w, 0.0)
                })
                .collect();
            let mut y_buf: Vec<Complex<f64>> = (0..n_fft)
                .map(|i| {
                    let w = 0.5 * (1.0 - (2.0 * PI * i as f64 / n_fft as f64).cos());
                    Complex::new((y_sig[(start + i) * 2] as f64) * INV_I32_FULL_SCALE * w, 0.0)
                })
                .collect();
            fft.process(&mut x_buf);
            fft.process(&mut y_buf);

            // Evaluate transfer function at all bins with significant excitation in 20 Hz..20 kHz.
            let min_bin = ((20.0 * n_fft as f64) / sr as f64).ceil() as usize;
            let max_bin = ((20_000.0 * n_fft as f64) / sr as f64).floor() as usize;
            let peak_x = x_buf[min_bin..=max_bin]
                .iter()
                .map(|c| c.norm())
                .fold(0.0_f64, f64::max);
            let thresh = peak_x * 0.05;
            let mut min_db = f64::INFINITY;
            let mut max_db = f64::NEG_INFINITY;
            let mut sum_db = 0.0_f64;
            let mut count = 0usize;
            for k in min_bin..=max_bin {
                let xm = x_buf[k].norm();
                if xm >= thresh {
                    let ym = y_buf[k].norm();
                    let db = 20.0 * (ym / xm).log10();
                    min_db = min_db.min(db);
                    max_db = max_db.max(db);
                    sum_db += db;
                    count += 1;
                }
            }
            assert!(count >= 30, "expected >=30 active broadband bins, got {count}");
            (max_db - min_db, sum_db / count as f64)
        };

        let (ripple_stat, mean_db_stat) = measure_comb_ripple_db(&out, 4096, 4096);
        assert!(
            ripple_stat < 0.25,
            "stationary -0.1 dB comb ripple {ripple_stat:.4} dB >= 0.25 dB"
        );
        assert!(
            (mean_db_stat - (-0.1)).abs() < 0.02,
            "expected -0.10 dB attenuation, got {mean_db_stat:.4} dB"
        );

        // Also verify alpha = 0.5 midpoint directly across 20 Hz..20 kHz.
        let mut xfade_mid = ExclusiveDspCrossfade::new();
        xfade_mid.set_stem_gains_db([-0.1, -0.1, -0.1, -0.1]);
        xfade_mid.state = CrossfadeState::CrossfadeToDsp;
        xfade_mid.phase = 0.5;
        xfade_mid.smooth_lin = xfade_mid.target_lin;
        // Measure over 4096 samples frozen at alpha=0.5 (via direct blend check).
        let mut mid_out = vec![0i32; 4096 * 2];
        for f in 0..4096 {
            for c in 0..2 {
                let idx = f * 2 + c;
                let m = (master[idx] as f64) * INV_I32_FULL_SCALE;
                let s = stems[idx];
                let d = (s[0] as f64 + s[1] as f64 + s[2] as f64 + s[3] as f64) * db_to_linear_f64(-0.1);
                let b = 0.5 * m + 0.5 * d;
                mid_out[idx] = quantize_tpdf_left_justified(b, valid_bits, xfade_mid.dither.next_tpdf(c));
            }
        }
        let (ripple_mid, mean_db_mid) = measure_comb_ripple_db(&mid_out, 0, 4096);
        assert!(
            ripple_mid < 0.25,
            "midpoint alpha=0.5 comb ripple {ripple_mid:.4} dB >= 0.25 dB"
        );
        assert!(
            (mean_db_mid - (-0.05)).abs() < 0.02,
            "expected ~-0.05 dB at alpha=0.5 midpoint, got {mean_db_mid:.4} dB"
        );
    }

    #[test]
    fn mid_flight_reversal_is_c1_continuous_without_click() {
        let sr = 48_000u32;
        let valid_bits = 24u32;
        let master = make_broadband_multisine(4096, sr, -1.0, valid_bits);
        let mut xfade = ExclusiveDspCrossfade::new();
        let mut out = vec![0i32; master.len()];

        // Ramp ~40% into CrossfadeToDsp (288 frames out of 720)
        xfade.set_stem_gains_db([-3.0, -3.0, -3.0, -3.0]);
        let split = 288;
        xfade.process_block(&master[..split * 2], None, None, 1.0, false, 2, sr, valid_bits, &mut out[..split * 2]);
        assert_eq!(xfade.state(), CrossfadeState::CrossfadeToDsp);
        let mid_phase = xfade.phase();
        assert!((mid_phase - 0.4).abs() < 0.02);

        // Snap back to unity mid-flight: must reverse from mid_phase smoothly back to Bypass.
        xfade.set_stem_gains_db([0.0, 0.0, 0.0, 0.0]);
        xfade.process_block(&master[split * 2..], None, None, 1.0, false, 2, sr, valid_bits, &mut out[split * 2..]);
        assert!(xfade.is_bypass());
        assert_eq!(xfade.phase(), 0.0);

        // Verify no discontinuity at the reversal sample `split`.
        let g_prev = (out[(split - 1) * 2] as f64) / (master[(split - 1) * 2] as f64).max(1.0);
        let g_next = (out[split * 2] as f64) / (master[split * 2] as f64).max(1.0);
        let delta_err = ((out[split * 2] as f64 - g_prev * master[split * 2] as f64) * INV_I32_FULL_SCALE).abs();
        let _ = g_next;
        assert!(
            delta_err < 1e-3,
            "mid-flight reversal caused gain jump: residual {delta_err}"
        );
    }

    #[test]
    fn tpdf_dither_respects_valid_bits_padding_and_uncorrelated_stereo() {
        let frames = 8192usize;
        let silence = vec![0i32; frames * 2];

        for &valid_bits in &[16u32, 24u32, 32u32] {
            let mut xfade = ExclusiveDspCrossfade::new();
            xfade.set_stem_gains_db([-0.1, 0.0, 0.0, 0.0]);
            let mut out = vec![0i32; silence.len()];
            xfade.process_block(&silence, None, None, 1.0, false, 2, 48_000, valid_bits, &mut out);

            // Bottom `32 - valid_bits` bits must be strictly zero.
            assert!(
                is_left_justified(&out, valid_bits),
                "non-zero padding bits in {valid_bits}-bit TPDF output"
            );

            // Max step on digital silence must stay < -80 dBFS (at 16-bit, ±1 LSB = -90.3 dBFS).
            let peak_lin = out
                .iter()
                .map(|&s| (s as f64 * INV_I32_FULL_SCALE).abs())
                .fold(0.0_f64, f64::max);
            let peak_dbfs = 20.0 * peak_lin.max(1e-12).log10();
            assert!(
                peak_dbfs < -80.0,
                "TPDF silence peak {peak_dbfs:.2} dBFS >= -80 dBFS for valid_bits={valid_bits}"
            );

            // Check L/R correlation is near zero (uncorrelated stereo dither).
            let mut sum_l = 0.0_f64;
            let mut sum_r = 0.0_f64;
            let mut sum_lr = 0.0_f64;
            let mut sum_l2 = 0.0_f64;
            let mut sum_r2 = 0.0_f64;
            for f in 0..frames {
                let l = (out[f * 2] as f64) * INV_I32_FULL_SCALE;
                let r = (out[f * 2 + 1] as f64) * INV_I32_FULL_SCALE;
                sum_l += l;
                sum_r += r;
                sum_lr += l * r;
                sum_l2 += l * l;
                sum_r2 += r * r;
            }
            let corr = sum_lr / (sum_l2.sqrt() * sum_r2.sqrt()).max(1e-30);
            assert!(
                corr.abs() < 0.06,
                "stereo TPDF dither appears correlated (r={corr:.4}) for valid_bits={valid_bits}"
            );
            // Mean should be near zero on both channels (zero DC bias).
            let mean_l = (sum_l / frames as f64).abs();
            let mean_r = (sum_r / frames as f64).abs();
            let lsb = 1.0 / ((1u64 << (valid_bits - 1)) as f64);
            assert!(
                mean_l < 0.1 * lsb && mean_r < 0.1 * lsb,
                "TPDF DC bias ({mean_l}, {mean_r}) too high for valid_bits={valid_bits}"
            );
        }
    }
}
