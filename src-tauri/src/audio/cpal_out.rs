//! Cross-platform audio output backend for macOS (CoreAudio) and Linux (PipeWire/ALSA) via `cpal`.
//!
//! Mirrors the exact push-buffer interface of `wasapi_out` so `audio/engine.rs` stays platform-clean.

#![cfg(not(windows))]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Producer, RingBuffer};

use super::output::AudioDeviceInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutKind {
    SharedFloat,
    Exclusive { store_bits: u32, valid_bits: u32 },
}

pub struct Endpoint {
    pub device: cpal::Device,
    pub name: String,
    pub is_virtual: bool,
    pub fallback_note: Option<String>,
}

const VIRTUAL_MARKERS: &[&str] = &[
    "blackhole",
    "loopback",
    "virtual",
    "soundflower",
    "null",
    "monitor",
    "obs ",
];

pub fn is_device_invalidated_error(_err: &str) -> bool {
    false
}

pub fn is_virtual_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    VIRTUAL_MARKERS.iter().any(|m| n.contains(m))
}

pub fn list_render_devices() -> Result<Vec<AudioDeviceInfo>, String> {
    let host = cpal::default_host();
    let def_name = host.default_output_device().and_then(|d| d.name().ok());
    let devices = host.output_devices().map_err(|e| format!("output_devices: {e}"))?;
    let mut out = Vec::new();
    for d in devices {
        let Ok(name) = d.name() else { continue };
        if name.is_empty() {
            continue;
        }
        let is_default = def_name.as_deref() == Some(name.as_str());
        let is_virtual = is_virtual_name(&name);
        out.push(AudioDeviceInfo { name, is_default, is_virtual });
    }
    out.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then(a.is_virtual.cmp(&b.is_virtual))
            .then(a.name.cmp(&b.name))
    });
    Ok(out)
}

pub fn select_endpoint(_prefer_hardware: bool) -> Result<Endpoint, String> {
    let host = cpal::default_host();
    let dev = host
        .default_output_device()
        .ok_or_else(|| "no default audio output device found".to_string())?;
    let name = dev.name().unwrap_or_else(|_| "Default output".into());
    let is_virtual = is_virtual_name(&name);
    Ok(Endpoint {
        device: dev,
        name,
        is_virtual,
        fallback_note: None,
    })
}

pub fn select_endpoint_named(prefer_hardware: bool, preferred_name: Option<&str>) -> Result<Endpoint, String> {
    if let Some(target) = preferred_name.map(str::trim).filter(|s| !s.is_empty()) {
        let host = cpal::default_host();
        if let Ok(devices) = host.output_devices() {
            for d in devices {
                if let Ok(name) = d.name() {
                    if name == target {
                        let is_virtual = is_virtual_name(&name);
                        return Ok(Endpoint {
                            device: d,
                            name,
                            is_virtual,
                            fallback_note: None,
                        });
                    }
                }
            }
        }
        let mut ep = select_endpoint(prefer_hardware)?;
        ep.fallback_note = Some(format!("selected device \"{target}\" unavailable; using \"{}\"", ep.name));
        return Ok(ep);
    }
    select_endpoint(prefer_hardware)
}

pub struct AudioOutput {
    _stream: cpal::Stream,
    prod: Producer<f32>,
    notify: Arc<(Mutex<bool>, Condvar)>,
    playing: Arc<AtomicBool>,
    flush_flag: Arc<AtomicBool>,
    pub kind: OutKind,
    pub sample_rate: u32,
    pub channels: usize,
    pub bytes_per_frame: usize,
    pub buffer_frames: usize,
    pub device_name: String,
    started: bool,
}

impl AudioOutput {
    pub fn open_shared(ep: &Endpoint, sample_rate: u32, channels: usize) -> Result<Self, String> {
        let ch = channels.clamp(1, 2) as u16;
        let default_cfg = ep
            .device
            .default_output_config()
            .map_err(|e| format!("default_output_config: {e}"))?;
        let sr = sample_rate.max(8000);
        let chosen_sr = if ep.device.supported_output_configs().ok().is_some_and(|mut it| {
            it.any(|r| r.channels() >= ch && sr >= r.min_sample_rate().0 && sr <= r.max_sample_rate().0)
        }) {
            sr
        } else {
            default_cfg.sample_rate().0
        };
        let cfg = cpal::StreamConfig {
            channels: ch,
            sample_rate: cpal::SampleRate(chosen_sr),
            buffer_size: cpal::BufferSize::Default,
        };

        let buffer_frames = (chosen_sr as usize / 20).max(1024); // ~50 ms ring
        let (prod, mut cons) = RingBuffer::<f32>::new(buffer_frames * ch as usize * 2);
        let notify = Arc::new((Mutex::new(false), Condvar::new()));
        let notify_cb = notify.clone();
        let playing = Arc::new(AtomicBool::new(false));
        let playing_cb = playing.clone();
        let flush_flag = Arc::new(AtomicBool::new(false));
        let flush_cb = flush_flag.clone();

        let stream = ep
            .device
            .build_output_stream(
                &cfg,
                move |data: &mut [f32], _| {
                    if flush_cb.swap(false, Ordering::AcqRel) {
                        while cons.pop().is_ok() {}
                    }
                    if !playing_cb.load(Ordering::Acquire) {
                        data.fill(0.0);
                        return;
                    }
                    for sample in data.iter_mut() {
                        *sample = cons.pop().unwrap_or(0.0);
                    }
                    let (lock, cv) = &*notify_cb;
                    if let Ok(mut ready) = lock.lock() {
                        *ready = true;
                        cv.notify_one();
                    }
                },
                |_err| {},
                None,
            )
            .map_err(|e| format!("build_output_stream: {e}"))?;
        stream.play().map_err(|e| format!("stream.play: {e}"))?;

        Ok(Self {
            _stream: stream,
            prod,
            notify,
            playing,
            flush_flag,
            kind: OutKind::SharedFloat,
            sample_rate: chosen_sr,
            channels: ch as usize,
            bytes_per_frame: 4 * ch as usize,
            buffer_frames,
            device_name: ep.name.clone(),
            started: false,
        })
    }

    pub fn open_exclusive(_ep: &Endpoint, _sample_rate: u32, _channels: usize, _valid_bits: u32) -> Result<Self, String> {
        Err("Bit-perfect Exclusive mode is only supported on Windows WASAPI".into())
    }

    pub fn available_frames(&self) -> Result<usize, String> {
        Ok(self.prod.slots() / self.channels.max(1))
    }

    pub fn write(&mut self, bytes: &[u8], frames: usize) -> Result<(), String> {
        if frames == 0 {
            return Ok(());
        }
        let samples = frames * self.channels;
        for i in 0..samples {
            let off = i * 4;
            if off + 4 > bytes.len() {
                break;
            }
            let v = f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
            let _ = self.prod.push(v);
        }
        Ok(())
    }

    pub fn write_silence(&mut self, frames: usize) -> Result<(), String> {
        for _ in 0..(frames * self.channels) {
            let _ = self.prod.push(0.0);
        }
        Ok(())
    }

    pub fn wait(&self, timeout_ms: u32) -> bool {
        let (lock, cv) = &*self.notify;
        if let Ok(mut ready) = lock.lock() {
            if !*ready {
                let res = cv.wait_timeout(ready, Duration::from_millis(timeout_ms as u64));
                if let Ok((mut guard, _)) = res {
                    *guard = false;
                }
            } else {
                *ready = false;
            }
        }
        true
    }

    pub fn is_started(&self) -> bool {
        self.started
    }

    pub fn start(&mut self) -> Result<(), String> {
        self.playing.store(true, Ordering::Release);
        self.started = true;
        Ok(())
    }

    pub fn pause(&mut self) -> Result<(), String> {
        self.playing.store(false, Ordering::Release);
        self.started = false;
        Ok(())
    }

    pub fn flush(&mut self) -> Result<(), String> {
        self.flush_flag.store(true, Ordering::Release);
        Ok(())
    }
}

/// Zero-alloc slice packing mirror for non-Windows builds.
pub fn pack_int_into(samples: &[i32], store_bits: u32, dst: &mut [u8]) -> usize {
    let bps = (store_bits / 8) as usize;
    let total = samples.len() * bps;
    debug_assert!(dst.len() >= total);
    match store_bits {
        32 => {
            for (s, chunk) in samples.iter().zip(dst[..total].chunks_exact_mut(4)) {
                chunk.copy_from_slice(&s.to_le_bytes());
            }
        }
        24 => {
            for (s, chunk) in samples.iter().zip(dst[..total].chunks_exact_mut(3)) {
                chunk.copy_from_slice(&s.to_le_bytes()[1..4]);
            }
        }
        16 => {
            for (s, chunk) in samples.iter().zip(dst[..total].chunks_exact_mut(2)) {
                chunk.copy_from_slice(&s.to_le_bytes()[2..4]);
            }
        }
        other => panic!("unsupported container width {other}"),
    }
    total
}

/// No-op MMCSS guard on non-Windows platforms.
pub struct MmcssProAudioGuard;

/// No-op device-change watcher on non-Windows platforms.
#[allow(dead_code)]
pub struct DeviceWatcher;

#[allow(dead_code)]
impl DeviceWatcher {
    pub fn new(_on_default_render_changed: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        Ok(Self)
    }
}

impl MmcssProAudioGuard {
    pub fn enter() -> Self {
        Self
    }
}

pub fn pack_int(samples: &[i32], store_bits: u32, out: &mut Vec<u8>) {
    out.clear();
    match store_bits {
        16 => {
            out.reserve(samples.len() * 2);
            for &s in samples {
                out.extend_from_slice(&((s >> 16) as i16).to_le_bytes());
            }
        }
        24 => {
            out.reserve(samples.len() * 3);
            for &s in samples {
                let b = s.to_le_bytes();
                out.extend_from_slice(&b[1..4]);
            }
        }
        _ => {
            out.reserve(samples.len() * 4);
            for &s in samples {
                out.extend_from_slice(&s.to_le_bytes());
            }
        }
    }
}

#[allow(dead_code)]
pub fn unpack_int(bytes: &[u8], store_bits: u32) -> Vec<i32> {
    match store_bits {
        16 => bytes
            .chunks_exact(2)
            .map(|c| (i16::from_le_bytes([c[0], c[1]]) as i32) << 16)
            .collect(),
        24 => bytes
            .chunks_exact(3)
            .map(|c| i32::from_le_bytes([0, c[0], c[1], c[2]]))
            .collect(),
        _ => bytes
            .chunks_exact(4)
            .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
    }
}
