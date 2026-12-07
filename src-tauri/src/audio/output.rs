//! Cross-platform audio output seam.
//!
//! * Windows: native `wasapi_out` with true bit-perfect integer WASAPI Exclusive mode and
//!   event-driven SharedFloat DSP.
//! * macOS / Linux: `cpal_out` (CoreAudio / PipeWire / ALSA) with lock-free `rtrb` ring feed.

#[cfg(windows)]
pub use super::wasapi_out::{
    list_render_devices, pack_int, select_endpoint, select_endpoint_named, unpack_int,
    AudioDeviceInfo, AudioOutput, Endpoint, OutKind,
};

#[cfg(not(windows))]
pub use super::cpal_out::{
    list_render_devices, pack_int, select_endpoint, select_endpoint_named, unpack_int,
    AudioDeviceInfo, AudioOutput, Endpoint, OutKind,
};

pub fn init_thread() {
    #[cfg(windows)]
    {
        let _ = wasapi::initialize_mta();
    }
}
