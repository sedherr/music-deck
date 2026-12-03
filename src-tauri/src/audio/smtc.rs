//! Windows `SystemMediaTransportControls` (media keys, lock-screen / volume-flyout card).
//!
//! A `MediaPlayer` is created only as the SMTC host; its own playback pipeline is never fed
//! (its `CommandManager` is disabled), so it never touches the DAC — the Rust engine stays
//! the single hardware owner.

use std::sync::mpsc::Sender;

use windows::core::HSTRING;
use windows::Foundation::TypedEventHandler;
use windows::Media::Playback::MediaPlayer;
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls, SystemMediaTransportControlsButton,
    SystemMediaTransportControlsButtonPressedEventArgs,
};

use super::engine::{EngineCmd, EngineEvent};

pub struct Smtc {
    _player: MediaPlayer,
    controls: SystemMediaTransportControls,
}

impl Smtc {
    pub fn new(cmd_tx: Sender<EngineCmd>, evt_tx: Sender<EngineEvent>) -> windows::core::Result<Self> {
        let player = MediaPlayer::new()?;
        player.CommandManager()?.SetIsEnabled(false)?;
        let controls = player.SystemMediaTransportControls()?;
        controls.SetIsEnabled(true)?;
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsNextEnabled(true)?;
        controls.SetIsPreviousEnabled(true)?;
        controls.SetIsStopEnabled(true)?;
        controls.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;

        let handler = TypedEventHandler::<SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs>::new(
            move |_sender, args| {
                if let Some(args) = args.as_ref() {
                    let b = args.Button()?;
                    if b == SystemMediaTransportControlsButton::Play {
                        let _ = cmd_tx.send(EngineCmd::Play);
                    } else if b == SystemMediaTransportControlsButton::Pause {
                        let _ = cmd_tx.send(EngineCmd::Pause);
                    } else if b == SystemMediaTransportControlsButton::Stop {
                        let _ = cmd_tx.send(EngineCmd::Pause);
                    } else if b == SystemMediaTransportControlsButton::Next {
                        let _ = evt_tx.send(EngineEvent::MediaKey("next".into()));
                    } else if b == SystemMediaTransportControlsButton::Previous {
                        let _ = evt_tx.send(EngineEvent::MediaKey("previous".into()));
                    }
                }
                Ok(())
            },
        );
        controls.ButtonPressed(&handler)?;
        Ok(Self { _player: player, controls })
    }

    pub fn set_playing(&self, playing: bool) {
        let status = if playing { MediaPlaybackStatus::Playing } else { MediaPlaybackStatus::Paused };
        let _ = self.controls.SetPlaybackStatus(status);
    }

    pub fn set_stopped(&self) {
        let _ = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Stopped);
    }

    pub fn set_metadata(&self, title: &str, artist: &str, album: &str) {
        let _ = (|| -> windows::core::Result<()> {
            let updater = self.controls.DisplayUpdater()?;
            updater.SetType(MediaPlaybackType::Music)?;
            let music = updater.MusicProperties()?;
            music.SetTitle(&HSTRING::from(title))?;
            music.SetArtist(&HSTRING::from(artist))?;
            music.SetAlbumTitle(&HSTRING::from(album))?;
            updater.Update()
        })();
    }
}
