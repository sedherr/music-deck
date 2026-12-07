//! WASAPI render endpoints.
//!
//! Two output kinds:
//! * `SharedFloat` — 32-bit float, event-driven shared mode with OS autoconvert. Used by the
//!   DSP path (varispeed pitch, ReplayGain, volume, spectrum tap).
//! * `Exclusive { store_bits, valid_bits }` — event-driven exclusive mode at the source rate,
//!   negotiated over USB Audio 2.0-friendly integer containers. Samples are packed bit-exactly
//!   from left-justified `i32` (no dither, no gain, no float round-trip).
//!
//! All objects here are COM-bound and must stay on the audio actor thread that called
//! `wasapi::initialize_mta()`.

use wasapi::{
    get_default_device, AudioClient, AudioRenderClient, Device, DeviceCollection, Direction, Handle,
    SampleType, ShareMode, StreamMode, WaveFormat,
};

fn e<E: std::fmt::Display>(x: E) -> String {
    x.to_string()
}

/// Friendly-name fragments that identify virtual / loopback endpoints.
const VIRTUAL_MARKERS: &[&str] = &[
    "vb-audio",
    "voicemeeter",
    "cable input",
    "cable output",
    "virtual",
    "steam streaming",
    "nvidia broadcast",
    "sonar",
    "wave link",
    "krisp",
    "hi-fi cable",
    "obs ",
    "loopback",
];

pub fn is_virtual_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    VIRTUAL_MARKERS.iter().any(|m| n.contains(m))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub is_default: bool,
    pub is_virtual: bool,
}

/// Enumerates active Windows WASAPI render devices on a dedicated MTA thread.
pub fn list_render_devices() -> Result<Vec<AudioDeviceInfo>, String> {
    let h = std::thread::spawn(|| -> Result<Vec<AudioDeviceInfo>, String> {
        let _ = wasapi::initialize_mta();
        let def_name = get_default_device(&Direction::Render)
            .ok()
            .and_then(|d| d.get_friendlyname().ok());
        let coll = DeviceCollection::new(&Direction::Render).map_err(e)?;
        let n = coll.get_nbr_devices().map_err(e)?;
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let Ok(d) = coll.get_device_at_index(i) else { continue };
            let name = d.get_friendlyname().unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let is_default = def_name.as_deref() == Some(name.as_str());
            let is_virtual = is_virtual_name(&name);
            out.push(AudioDeviceInfo { name, is_default, is_virtual });
        }
        out.sort_by(|a, b| b.is_default.cmp(&a.is_default).then(a.is_virtual.cmp(&b.is_virtual)).then(a.name.cmp(&b.name)));
        Ok(out)
    });
    h.join().map_err(|_| "device enumeration thread panicked".to_string())?
}

pub struct Endpoint {
    pub device: Device,
    pub name: String,
    pub is_virtual: bool,
    /// Set when the default endpoint was virtual and a hardware DAC was chosen instead.
    pub fallback_note: Option<String>,
}

/// Picks the render endpoint. If `preferred_name` is set, looks up that device first;
/// otherwise falls back to the Windows default (or best hardware DAC when `prefer_hardware`).
pub fn select_endpoint_named(prefer_hardware: bool, preferred_name: Option<&str>) -> Result<Endpoint, String> {
    if let Some(target) = preferred_name.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(coll) = DeviceCollection::new(&Direction::Render) {
            if let Ok(n) = coll.get_nbr_devices() {
                for i in 0..n {
                    let Ok(d) = coll.get_device_at_index(i) else { continue };
                    let name = d.get_friendlyname().unwrap_or_default();
                    if name == target {
                        let is_virtual = is_virtual_name(&name);
                        return Ok(Endpoint { device: d, name, is_virtual, fallback_note: None });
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

/// Picks the render endpoint. When `prefer_hardware` is set (DAC lock) and the Windows
/// default endpoint is virtual, falls back to the best active hardware endpoint
/// (USB / DAC names first).
pub fn select_endpoint(prefer_hardware: bool) -> Result<Endpoint, String> {
    let def = get_default_device(&Direction::Render).map_err(e)?;
    let def_name = def.get_friendlyname().unwrap_or_else(|_| "Default output".into());
    let def_virtual = is_virtual_name(&def_name);
    if !prefer_hardware || !def_virtual {
        return Ok(Endpoint { device: def, name: def_name, is_virtual: def_virtual, fallback_note: None });
    }
    let coll = DeviceCollection::new(&Direction::Render).map_err(e)?;
    let n = coll.get_nbr_devices().map_err(e)?;
    let mut best: Option<(i32, u32, String)> = None;
    for i in 0..n {
        let Ok(d) = coll.get_device_at_index(i) else { continue };
        let name = d.get_friendlyname().unwrap_or_default();
        if name.is_empty() || is_virtual_name(&name) {
            continue;
        }
        let l = name.to_ascii_lowercase();
        let score = if l.contains("dac") || l.contains("usb") || l.contains("xmos") {
            3
        } else if l.contains("spdif") || l.contains("digital") {
            2
        } else if l.contains("speaker") || l.contains("headphone") {
            1
        } else {
            0
        };
        if best.as_ref().map_or(true, |b| score > b.0) {
            best = Some((score, i, name));
        }
    }
    match best {
        Some((_, idx, name)) => {
            let device = coll.get_device_at_index(idx).map_err(e)?;
            Ok(Endpoint {
                device,
                fallback_note: Some(format!("default endpoint \"{def_name}\" is virtual; using hardware \"{name}\"")),
                name,
                is_virtual: false,
            })
        }
        None => Ok(Endpoint {
            device: def,
            name: def_name.clone(),
            is_virtual: true,
            fallback_note: Some(format!("no hardware endpoint found; staying on virtual \"{def_name}\"")),
        }),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutKind {
    SharedFloat,
    Exclusive { store_bits: u32, valid_bits: u32 },
}

pub struct AudioOutput {
    client: AudioClient,
    render: AudioRenderClient,
    event: Handle,
    pub kind: OutKind,
    pub sample_rate: u32,
    pub channels: usize,
    pub bytes_per_frame: usize,
    pub buffer_frames: usize,
    pub device_name: String,
    started: bool,
}

/// Container negotiation order per source word length. Every entry has
/// `valid_bits >= source_bits`, so packing is always lossless.
pub fn exclusive_candidates(source_bits: u32) -> &'static [(u32, u32)] {
    match source_bits {
        16 => &[(16, 16), (32, 16), (32, 24), (24, 24), (32, 32)],
        24 => &[(32, 24), (24, 24), (32, 32)],
        _ => &[(32, 32)],
    }
}

impl AudioOutput {
    pub fn open_shared(ep: &Endpoint, sample_rate: u32, channels: usize) -> Result<Self, String> {
        let mut client = ep.device.get_iaudioclient().map_err(e)?;
        let fmt = WaveFormat::new(32, 32, &SampleType::Float, sample_rate as usize, channels, None);
        let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 400_000 };
        client
            .initialize_client(&fmt, &Direction::Render, &mode)
            .map_err(|x| format!("shared init {sample_rate} Hz: {x}"))?;
        Self::finish(client, OutKind::SharedFloat, sample_rate, channels, 4, &ep.name)
    }

    /// Negotiates an exclusive integer format for `source_bits` at `sample_rate`.
    pub fn open_exclusive(ep: &Endpoint, sample_rate: u32, channels: usize, source_bits: u32) -> Result<Self, String> {
        let mut tried: Vec<String> = Vec::new();
        for &(store, valid) in exclusive_candidates(source_bits) {
            let fmt = WaveFormat::new(store as usize, valid as usize, &SampleType::Int, sample_rate as usize, channels, None);
            let probe = ep.device.get_iaudioclient().map_err(e)?;
            if let Err(err) = probe.is_supported(&fmt, &ShareMode::Exclusive) {
                tried.push(format!("{store}/{valid} unsupported ({err})"));
                continue;
            }
            let (def_period, min_period) = probe.get_device_period().map_err(e)?;
            drop(probe);
            for period in [def_period, min_period.max(def_period / 2)] {
                let mut client = ep.device.get_iaudioclient().map_err(e)?;
                match client.initialize_client(&fmt, &Direction::Render, &StreamMode::EventsExclusive { period_hns: period }) {
                    Ok(()) => {
                        return Self::finish(
                            client,
                            OutKind::Exclusive { store_bits: store, valid_bits: valid },
                            sample_rate,
                            channels,
                            (store / 8) as usize,
                            &ep.name,
                        );
                    }
                    Err(err) => tried.push(format!("{store}/{valid} @ {period} hns: {err}")),
                }
            }
        }
        Err(format!("exclusive negotiation failed for {source_bits}-bit/{sample_rate} Hz: {}", tried.join("; ")))
    }

    #[allow(unused_mut)]
    fn finish(
        mut client: AudioClient,
        kind: OutKind,
        sample_rate: u32,
        channels: usize,
        bytes_per_sample: usize,
        device_name: &str,
    ) -> Result<Self, String> {
        let event = client.set_get_eventhandle().map_err(e)?;
        let render = client.get_audiorenderclient().map_err(e)?;
        let buffer_frames = client.get_buffer_size().map_err(e)? as usize;
        Ok(Self {
            client,
            render,
            event,
            kind,
            sample_rate,
            channels,
            bytes_per_frame: bytes_per_sample * channels,
            buffer_frames,
            device_name: device_name.to_string(),
            started: false,
        })
    }

    #[allow(dead_code)]
    pub fn is_exclusive(&self) -> bool {
        matches!(self.kind, OutKind::Exclusive { .. })
    }

    pub fn available_frames(&self) -> Result<usize, String> {
        self.client.get_available_space_in_frames().map(|n| n as usize).map_err(e)
    }

    pub fn write(&mut self, bytes: &[u8], frames: usize) -> Result<(), String> {
        if frames == 0 {
            return Ok(());
        }
        debug_assert_eq!(bytes.len(), frames * self.bytes_per_frame);
        self.render.write_to_device(frames, bytes, None).map_err(e)
    }

    pub fn write_silence(&mut self, frames: usize) -> Result<(), String> {
        let buf = vec![0u8; frames * self.bytes_per_frame];
        self.write(&buf, frames)
    }

    /// Blocks until the device requests data (or `timeout_ms` elapses).
    pub fn wait(&self, timeout_ms: u32) -> bool {
        self.event.wait_for_event(timeout_ms).is_ok()
    }

    pub fn start(&mut self) -> Result<(), String> {
        if !self.started {
            // Prefill so the first period is not an underrun.
            let n = self.available_frames().unwrap_or(0);
            if n > 0 {
                self.write_silence(n)?;
            }
            self.client.start_stream().map_err(e)?;
            self.started = true;
        }
        Ok(())
    }

    pub fn pause(&mut self) -> Result<(), String> {
        if self.started {
            self.client.stop_stream().map_err(e)?;
            self.started = false;
        }
        Ok(())
    }

    /// Drops queued device audio (used on seek / track change).
    pub fn flush(&mut self) -> Result<(), String> {
        let was = self.started;
        self.pause()?;
        self.client.reset_stream().map_err(e)?;
        if was {
            self.start()?;
        }
        Ok(())
    }

    pub fn is_started(&self) -> bool {
        self.started
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        if self.started {
            let _ = self.client.stop_stream();
        }
    }
}

/// Bit-exact packing of left-justified `i32` into a little-endian integer container.
pub fn pack_int(samples: &[i32], store_bits: u32, out: &mut Vec<u8>) {
    out.reserve(samples.len() * (store_bits as usize / 8));
    match store_bits {
        32 => samples.iter().for_each(|s| out.extend_from_slice(&s.to_le_bytes())),
        24 => samples.iter().for_each(|s| out.extend_from_slice(&s.to_le_bytes()[1..4])),
        16 => samples.iter().for_each(|s| out.extend_from_slice(&s.to_le_bytes()[2..4])),
        other => panic!("unsupported container width {other}"),
    }
}

/// Inverse of [`pack_int`] (used by the verifier to prove the round trip is lossless).
pub fn unpack_int(bytes: &[u8], store_bits: u32) -> Vec<i32> {
    match store_bits {
        32 => bytes.chunks_exact(4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect(),
        24 => bytes.chunks_exact(3).map(|b| i32::from_le_bytes([0, b[0], b[1], b[2]])).collect(),
        16 => bytes.chunks_exact(2).map(|b| i32::from_le_bytes([0, 0, b[0], b[1]])).collect(),
        other => panic!("unsupported container width {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_roundtrip_is_exact() {
        let src16: Vec<i32> = [-32768i32, -1, 0, 1, 32767].iter().map(|s| s << 16).collect();
        let src24: Vec<i32> = [-8_388_608i32, -1, 0, 1, 8_388_607].iter().map(|s| s << 8).collect();
        for (src, widths) in [(&src16, [16u32, 24, 32]), (&src24, [24, 32, 32])] {
            for w in widths {
                let mut b = Vec::new();
                pack_int(src, w, &mut b);
                assert_eq!(&unpack_int(&b, w), src);
            }
        }
    }
}
