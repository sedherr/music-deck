//! Cross-platform audio output seam.
//!
//! * Windows: native `wasapi_out` with true bit-perfect integer WASAPI Exclusive mode and
//!   event-driven SharedFloat DSP.
//! * macOS / Linux: `cpal_out` (CoreAudio / PipeWire / ALSA) with lock-free `rtrb` ring feed.

#[cfg(windows)]
pub use super::wasapi_out::{
    list_render_devices, pack_int, select_endpoint, select_endpoint_named, unpack_int, AudioOutput,
    Endpoint, OutKind,
};

#[cfg(not(windows))]
pub use super::cpal_out::{
    list_render_devices, pack_int, select_endpoint, select_endpoint_named, unpack_int, AudioOutput,
    Endpoint, OutKind,
};

/// One render device, as `list_audio_devices` reports it. Defined once here (not per backend) so
/// every OS serialises (and, later, exports to TS) the same shape.
#[derive(Debug, Clone, serde::Serialize)]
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

#[cfg(test)]
mod tests {
    /// Wire golden, run on every CI OS: both backends now return this one struct.
    #[test]
    fn audio_device_info_wire_shape() {
        let d = super::AudioDeviceInfo { name: "Speakers (Realtek®)".into(), is_default: true, is_virtual: false };
        assert_eq!(
            serde_json::to_value(&d).unwrap(),
            serde_json::json!({ "name": "Speakers (Realtek®)", "is_default": true, "is_virtual": false })
        );
    }
}
