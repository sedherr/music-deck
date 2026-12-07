//! Cross-platform OS media transport controls.
//!
//! * Windows: native WinRT `SystemMediaTransportControls` (`smtc.rs`).
//! * macOS / Linux: `souvlaki` (`MPNowPlayingInfoCenter` / MPRIS D-Bus) with graceful fallback.

use std::sync::mpsc::Sender;

use super::engine::{EngineCmd, EngineEvent};

#[cfg(windows)]
pub struct MediaControls(super::smtc::Smtc);

#[cfg(windows)]
impl MediaControls {
    pub fn new(cmd_tx: Sender<EngineCmd>, evt_tx: Sender<EngineEvent>) -> Result<Self, String> {
        super::smtc::Smtc::new(cmd_tx, evt_tx)
            .map(Self)
            .map_err(|e| e.to_string())
    }

    pub fn set_playing(&self, playing: bool) {
        self.0.set_playing(playing);
    }

    pub fn set_stopped(&self) {
        self.0.set_stopped();
    }

    pub fn set_metadata(&self, title: &str, artist: &str, album: &str) {
        self.0.set_metadata(title, artist, album);
    }
}

#[cfg(not(windows))]
pub struct MediaControls {
    inner: std::sync::Mutex<souvlaki::MediaControls>,
}

#[cfg(not(windows))]
impl MediaControls {
    pub fn new(cmd_tx: Sender<EngineCmd>, evt_tx: Sender<EngineEvent>) -> Result<Self, String> {
        let cfg = souvlaki::PlatformConfig {
            dbus_name: "music_deck",
            display_name: "music-deck",
            hwnd: None,
        };
        let mut ctrl = souvlaki::MediaControls::new(cfg).map_err(|e| format!("{e:?}"))?;
        ctrl.attach(move |ev: souvlaki::MediaControlEvent| match ev {
            souvlaki::MediaControlEvent::Play => {
                let _ = cmd_tx.send(EngineCmd::Play);
            }
            souvlaki::MediaControlEvent::Pause | souvlaki::MediaControlEvent::Stop => {
                let _ = cmd_tx.send(EngineCmd::Pause);
            }
            souvlaki::MediaControlEvent::Toggle => {
                let _ = cmd_tx.send(EngineCmd::Toggle);
            }
            souvlaki::MediaControlEvent::Next => {
                let _ = evt_tx.send(EngineEvent::MediaKey("next".into()));
            }
            souvlaki::MediaControlEvent::Previous => {
                let _ = evt_tx.send(EngineEvent::MediaKey("previous".into()));
            }
            _ => {}
        })
        .map_err(|e| format!("{e:?}"))?;
        Ok(Self {
            inner: std::sync::Mutex::new(ctrl),
        })
    }

    pub fn set_playing(&self, playing: bool) {
        if let Ok(mut g) = self.inner.lock() {
            let pb = if playing {
                souvlaki::MediaPlayback::Playing { progress: None }
            } else {
                souvlaki::MediaPlayback::Paused { progress: None }
            };
            let _ = g.set_playback(pb);
        }
    }

    pub fn set_stopped(&self) {
        if let Ok(mut g) = self.inner.lock() {
            let _ = g.set_playback(souvlaki::MediaPlayback::Stopped);
        }
    }

    pub fn set_metadata(&self, title: &str, artist: &str, album: &str) {
        if let Ok(mut g) = self.inner.lock() {
            let _ = g.set_metadata(souvlaki::MediaMetadata {
                title: Some(title),
                artist: Some(artist),
                album: Some(album),
                ..Default::default()
            });
        }
    }
}
