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

use super::output::AudioDeviceInfo;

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
            for period in exclusive_period_candidates(sample_rate, def_period, min_period) {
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
        let mut remaining = frames;
        let max_chunk_frames = (STATIC_SILENCE_BYTES / self.bytes_per_frame.max(1)).max(1);
        while remaining > 0 {
            let chunk = remaining.min(max_chunk_frames);
            let bytes = silence_bytes(chunk * self.bytes_per_frame);
            self.write(bytes, chunk)?;
            remaining -= chunk;
        }
        Ok(())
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

/// Bit-exact packing of left-justified `i32` into a pre-sized little-endian byte slice
/// (zero allocation on the RT render thread). Returns bytes written.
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

/// Bit-exact packing of left-justified `i32` into a little-endian integer container.
pub fn pack_int(samples: &[i32], store_bits: u32, out: &mut Vec<u8>) {
    let bps = (store_bits / 8) as usize;
    let start = out.len();
    let total = samples.len() * bps;
    out.resize(start + total, 0);
    pack_int_into(samples, store_bits, &mut out[start..start + total]);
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

pub const STATIC_SILENCE_BYTES: usize = 262_144;
static STATIC_SILENCE_BUF: [u8; STATIC_SILENCE_BYTES] = [0u8; STATIC_SILENCE_BYTES];

/// Returns a zero-filled static byte slice (up to `STATIC_SILENCE_BYTES`) for zero-alloc silence writes.
pub fn silence_bytes(len: usize) -> &'static [u8] {
    &STATIC_SILENCE_BUF[..len.min(STATIC_SILENCE_BYTES)]
}

/// Returns candidate exclusive WASAPI periods in 100-ns units, preferring pinned 256-frame periods.
pub fn exclusive_period_candidates(sample_rate: u32, def_period: i64, min_period: i64) -> Vec<i64> {
    let sr = sample_rate.max(1) as u64;
    let pinned_256 = ((256u64 * 10_000_000 + sr / 2) / sr) as i64;
    let first = pinned_256.max(min_period);
    let half_def = min_period.max(def_period / 2);
    let mut out = Vec::with_capacity(3);
    for p in [first, half_def, def_period] {
        if p > 0 && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Returns true when a WASAPI error indicates `AUDCLNT_E_DEVICE_INVALIDATED` (0x88890004).
pub fn is_device_invalidated_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("0x88890004")
        || lower.contains("audclnt_e_device_invalidated")
        || lower.contains("device invalidated")
}

// -------------------------------------------------------------------- Windows IMMNotificationClient

use windows::core::{implement, w, PCWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    eConsole, eMultimedia, eRender, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, DEVICE_STATE,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

/// RAII guard elevating the current OS thread to Windows MMCSS `"Pro Audio"` real-time priority.
pub struct MmcssProAudioGuard {
    handle: Option<HANDLE>,
}

impl MmcssProAudioGuard {
    pub fn enter() -> Self {
        let mut task_index: u32 = 0;
        let handle = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task_index).ok() };
        Self { handle }
    }
}

impl Drop for MmcssProAudioGuard {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}

#[implement(IMMNotificationClient)]
struct DefaultDeviceCallback {
    on_default_render_changed: Box<dyn Fn() + Send + Sync>,
}

impl IMMNotificationClient_Impl for DefaultDeviceCallback_Impl {
    fn OnDeviceStateChanged(&self, _pwstrdeviceid: &PCWSTR, _dwnewstate: DEVICE_STATE) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _pwstrdeviceid: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _pwstrdeviceid: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _pwstrdefaultdeviceid: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender && (role == eConsole || role == eMultimedia) {
            (self.on_default_render_changed)();
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _pwstrdeviceid: &PCWSTR, _key: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Subscribes to Windows `IMMNotificationClient::OnDefaultDeviceChanged` for render endpoints
/// so the audio actor can cleanly hand off Exclusive/Shared streams when the user switches devices.
pub struct DeviceWatcher {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl DeviceWatcher {
    pub fn new(on_default_render_changed: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(e)?;
            let client: IMMNotificationClient = DefaultDeviceCallback {
                on_default_render_changed: Box::new(on_default_render_changed),
            }
            .into();
            enumerator
                .RegisterEndpointNotificationCallback(&client)
                .map_err(e)?;
            Ok(Self { enumerator, client })
        }
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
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

    #[test]
    fn static_silence_buffer_serves_zeroes_without_heap_alloc() {
        let s = silence_bytes(4096);
        assert_eq!(s.len(), 4096);
        assert!(s.iter().all(|&b| b == 0));
    }

    #[test]
    fn exclusive_period_candidates_prefer_pinned_256f() {
        let cands = exclusive_period_candidates(48_000, 100_000, 30_000);
        assert_eq!(cands[0], 53_333, "256f @ 48kHz = 53_333 hns must be first");
        assert!(cands.contains(&100_000), "def_period fallback must be retained");

        let clamped = exclusive_period_candidates(48_000, 100_000, 60_000);
        assert_eq!(clamped[0], 60_000, "must respect min_period when larger than 256f");
    }

    #[test]
    fn detects_device_invalidated_error() {
        assert!(is_device_invalidated_error("HRESULT 0x88890004: AUDCLNT_E_DEVICE_INVALIDATED"));
        assert!(is_device_invalidated_error("write failed: 0x88890004"));
        assert!(is_device_invalidated_error("device invalidated during stream"));
        assert!(!is_device_invalidated_error("buffer size mismatch"));
    }
}
