//! Cross-platform audio output seam.
//!
//! * Windows: native `wasapi_out` with true bit-perfect integer WASAPI Exclusive mode and
//!   event-driven SharedFloat DSP.
//! * macOS / Linux: `cpal_out` (CoreAudio / PipeWire / ALSA) with lock-free `rtrb` ring feed.

#[cfg(windows)]
pub use super::wasapi_out::{
    is_device_invalidated_error, list_render_devices, pack_int, pack_int_into, select_endpoint,
    select_endpoint_named, unpack_int, AudioOutput, DeviceWatcher, Endpoint, MmcssProAudioGuard,
    OutKind,
};

#[cfg(not(windows))]
pub use super::cpal_out::{
    is_device_invalidated_error, list_render_devices, pack_int, pack_int_into, select_endpoint,
    select_endpoint_named, unpack_int, AudioOutput, DeviceWatcher, Endpoint, MmcssProAudioGuard,
    OutKind,
};

/// One render device, as `list_audio_devices` reports it. Defined once here (not per backend) so
/// every OS serialises (and, later, exports to TS) the same shape.
#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub is_default: bool,
    pub is_virtual: bool,
}

pub fn init_thread() {
    #[cfg(windows)]
    {
        let _ = wasapi::initialize_mta();
    }
}
