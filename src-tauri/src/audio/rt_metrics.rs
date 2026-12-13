//! Monotonic QPC deadline monitor for the hard real-time audio loop.
//!
//! Uses Windows `QueryPerformanceCounter` / `QueryPerformanceFrequency` directly
//! inside the RT render loop (falling back to monotonic `Instant` on non-Windows)
//! so deadline misses are measured without trusting OS shared-mode XRun counters.
//!
//! Tracks BOTH:
//! - Intra-callback active work duration (`max_render_ns`, `deadline_misses`)
//! - Inter-wakeup interval jitter (`inter_wakeup_max_ns`, `inter_wakeup_misses`),
//!   catching hardware buffer starvation even if a stall happens between `render_step` calls.
//! - End-to-end device-handoff latency (`last_handoff_ms`, `handoff_count`) from
//!   `IMMNotificationClient` ingress / `AUDCLNT_E_DEVICE_INVALIDATED` through `out.start()`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RtMetricsSnapshot {
    pub cycles_total: u64,
    pub deadline_misses: u64,
    pub max_render_ns: u64,
    pub last_period_ns: u64,
    pub underruns: u64,
    pub inter_wakeup_max_ns: u64,
    pub inter_wakeup_misses: u64,
    pub last_handoff_ms: f64,
    pub handoff_count: u64,
}

#[derive(Debug, Default)]
pub struct RtDeadlineMonitor {
    cycles_total: AtomicU64,
    deadline_misses: AtomicU64,
    max_render_ns: AtomicU64,
    last_period_ns: AtomicU64,
    underruns: AtomicU64,
    inter_wakeup_max_ns: AtomicU64,
    inter_wakeup_misses: AtomicU64,
    last_handoff_ns: AtomicU64,
    handoff_count: AtomicU64,
}

#[cfg(windows)]
pub fn qpc_frequency() -> u64 {
    static FREQ: OnceLock<u64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut freq: i64 = 0;
        unsafe {
            let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut freq);
        }
        freq.max(1) as u64
    })
}

#[cfg(windows)]
pub fn qpc_now_ticks() -> u64 {
    let mut counter: i64 = 0;
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut counter);
    }
    counter.max(0) as u64
}

#[cfg(not(windows))]
pub fn qpc_frequency() -> u64 {
    1_000_000_000
}

#[cfg(not(windows))]
pub fn qpc_now_ticks() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    let origin = EPOCH.get_or_init(std::time::Instant::now);
    origin.elapsed().as_nanos() as u64
}

pub fn deadline_ns_for_frames(frames: usize, sample_rate: u32) -> u64 {
    let sr = sample_rate.max(1) as u128;
    ((frames as u128) * 1_000_000_000u128 / sr) as u64
}

pub fn ticks_to_ns(delta_ticks: u64) -> u64 {
    let freq = qpc_frequency().max(1) as u128;
    ((delta_ticks as u128) * 1_000_000_000u128 / freq) as u64
}

pub fn elapsed_ns_since(start_ticks: u64) -> u64 {
    ticks_to_ns(qpc_now_ticks().saturating_sub(start_ticks))
}

impl RtDeadlineMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_cycle(&self, start_ticks: u64, frames: usize, sample_rate: u32) -> bool {
        let elapsed_ns = elapsed_ns_since(start_ticks);
        let deadline_ns = deadline_ns_for_frames(frames, sample_rate);
        self.record_elapsed_ns(elapsed_ns, deadline_ns)
    }

    pub fn record_elapsed_ns(&self, elapsed_ns: u64, deadline_ns: u64) -> bool {
        self.cycles_total.fetch_add(1, Ordering::Relaxed);
        self.last_period_ns.store(deadline_ns, Ordering::Relaxed);
        self.max_render_ns.fetch_max(elapsed_ns, Ordering::Relaxed);
        if deadline_ns > 0 && elapsed_ns > deadline_ns {
            self.deadline_misses.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// Dual QPC XRun detector: flags an inter-wakeup stall when the time between consecutive
    /// active render wakeups exceeds `2 * period_ns`.
    pub fn record_inter_wakeup(&self, delta_ns: u64, period_ns: u64) -> bool {
        self.inter_wakeup_max_ns.fetch_max(delta_ns, Ordering::Relaxed);
        if period_ns > 0 && delta_ns > period_ns.saturating_mul(2) {
            self.inter_wakeup_misses.fetch_add(1, Ordering::Relaxed);
            self.deadline_misses.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// Records end-to-end device handoff latency (from `IMMNotificationClient` ingress or
    /// `AUDCLNT_E_DEVICE_INVALIDATED` detection through `out.start()` completion).
    pub fn record_handoff_ns(&self, elapsed_ns: u64) {
        self.last_handoff_ns.store(elapsed_ns, Ordering::Relaxed);
        self.handoff_count.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_underrun(&self) {
        self.underruns.fetch_add(1, Ordering::Relaxed);
    }

    #[allow(dead_code)]
    pub fn snapshot(&self) -> RtMetricsSnapshot {
        RtMetricsSnapshot {
            cycles_total: self.cycles_total.load(Ordering::Relaxed),
            deadline_misses: self.deadline_misses.load(Ordering::Relaxed),
            max_render_ns: self.max_render_ns.load(Ordering::Relaxed),
            last_period_ns: self.last_period_ns.load(Ordering::Relaxed),
            underruns: self.underruns.load(Ordering::Relaxed),
            inter_wakeup_max_ns: self.inter_wakeup_max_ns.load(Ordering::Relaxed),
            inter_wakeup_misses: self.inter_wakeup_misses.load(Ordering::Relaxed),
            last_handoff_ms: self.last_handoff_ns.load(Ordering::Relaxed) as f64 / 1_000_000.0,
            handoff_count: self.handoff_count.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qpc_clock_is_monotonic_and_detects_deadline_miss() {
        assert!(qpc_frequency() > 0, "QPC frequency must be positive");
        let t1 = qpc_now_ticks();
        let t2 = qpc_now_ticks();
        assert!(t2 >= t1, "QPC clock must be monotonic");

        // 256 frames @ 48 kHz = 5.333333 ms = 5_333_333 ns
        let deadline = deadline_ns_for_frames(256, 48_000);
        assert_eq!(deadline, 5_333_333);

        let mon = RtDeadlineMonitor::new();
        assert!(!mon.record_elapsed_ns(1_200_000, deadline));
        assert!(mon.record_elapsed_ns(6_100_000, deadline));
        assert!(!mon.record_inter_wakeup(5_400_000, deadline));
        assert!(mon.record_inter_wakeup(12_000_000, deadline));
        mon.record_handoff_ns(42_500_000);
        mon.record_underrun();

        let snap = mon.snapshot();
        assert_eq!(snap.cycles_total, 2);
        assert_eq!(snap.deadline_misses, 2, "must count both work miss and inter-wakeup miss");
        assert_eq!(snap.inter_wakeup_misses, 1);
        assert_eq!(snap.inter_wakeup_max_ns, 12_000_000);
        assert_eq!(snap.max_render_ns, 6_100_000);
        assert_eq!(snap.last_period_ns, deadline);
        assert_eq!(snap.underruns, 1);
        assert_eq!(snap.handoff_count, 1);
        assert!((snap.last_handoff_ms - 42.5).abs() < 1e-6);
    }
}
