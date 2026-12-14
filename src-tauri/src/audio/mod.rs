#[cfg(not(windows))]
pub mod cpal_out;
pub mod cuda_runtime;
pub mod decode_worker;
pub mod decoder;
pub mod dsp_crossfade;
pub mod engine;
pub mod media_controls;
pub mod output;
pub mod radio;
pub mod rt_metrics;
#[cfg(windows)]
pub mod smtc;
pub mod stem_cache;
pub mod stem_worker;
#[cfg(windows)]
pub mod wasapi_out;

/// `v`, or `fallback` when `v` is NaN/±inf. `clamp` keeps NaN as NaN, and serde_json writes a
/// non-finite float as `null`, so every float that can reach the engine or the wire goes through
/// this first (ipc-types-plan §4.7, W4).
pub fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}
