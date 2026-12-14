//! Every event the backend sends to the UI (docs/ipc-types-plan.md §5.2).
//!
//! Each channel is a typed constant, so the compiler checks the payload of every emit, and
//! `scripts/check-ipc-contract.mjs` checks these constants against `EventMap` in src/commands.ts.
//! Emit only through [`EmitEvent::emit_event`]; the same script rejects a raw `.emit(` elsewhere.

use std::marker::PhantomData;

use serde::Serialize;
use serde_json::Value;
use tauri::Emitter;

use crate::audio::cuda_runtime::CudaRuntimeProgress;
use crate::audio::engine::EngineStatus;
use crate::audio::radio::RadioStatePayload;
use crate::commands::{
    AudioPositionEvent, TrackEndedEvent, TrackStartedEvent, UpdateProgressEvent,
};
use crate::core_client::CoreStatus;
use crate::db::indexer::ScanProgress;
use crate::file_ops::MoveProgress;
use crate::scout::ScoutProgress;

/// An event channel whose payload is a `T`.
pub struct Channel<T: ?Sized> {
    pub name: &'static str,
    payload: PhantomData<fn(&T)>,
}

impl<T: ?Sized> Clone for Channel<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: ?Sized> Copy for Channel<T> {}

impl<T: ?Sized> Channel<T> {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            payload: PhantomData,
        }
    }
}

/// `app.emit_event(CHANNEL, &payload)`: the only way the backend sends an event.
pub trait EmitEvent {
    /// Sends `payload` on `channel` to every window. Errors are ignored, as they were at each
    /// site before: an event the UI misses is superseded by the next one.
    fn emit_event<T: Serialize + ?Sized>(&self, channel: Channel<T>, payload: &T);
}

impl<E: Emitter<tauri::Wry>> EmitEvent for E {
    fn emit_event<T: Serialize + ?Sized>(&self, channel: Channel<T>, payload: &T) {
        let _ = self.emit(channel.name, payload);
    }
}

pub const AUDIO_STATUS: Channel<EngineStatus> = Channel::new("audio://status");
pub const AUDIO_POSITION: Channel<AudioPositionEvent> = Channel::new("audio://position");
pub const AUDIO_TRACK_STARTED: Channel<TrackStartedEvent> = Channel::new("audio://track-started");
pub const AUDIO_TRACK_ENDED: Channel<TrackEndedEvent> = Channel::new("audio://track-ended");
pub const AUDIO_SPECTRUM: Channel<[f32]> = Channel::new("audio://spectrum");
/// `"next"` | `"previous"` | `"toggle"` (from global hotkeys and the OS media controls).
pub const AUDIO_MEDIA_KEY: Channel<str> = Channel::new("audio://media-key");
pub const AUDIO_ERROR: Channel<str> = Channel::new("audio://error");
pub const RADIO_STATE: Channel<RadioStatePayload> = Channel::new("radio://state");
pub const SHELL_INBOX_UPDATED: Channel<u64> = Channel::new("shell://inbox-updated");
/// A `music-core` WebSocket event, passed through.
pub const CORE_EVENT: Channel<Value> = Channel::new("core://event");
/// A `music-core` sync response, passed through.
pub const CORE_SYNC: Channel<Value> = Channel::new("core://sync");
pub const CORE_STATUS: Channel<CoreStatus> = Channel::new("core://status");
pub const CORE_ERROR: Channel<str> = Channel::new("core://error");
pub const UPDATE_PROGRESS: Channel<UpdateProgressEvent> = Channel::new("update-progress");
pub const CUDA_RUNTIME_PROGRESS: Channel<CudaRuntimeProgress> = Channel::new("cuda-runtime://progress");
pub const INDEXER_PROGRESS: Channel<ScanProgress> = Channel::new("indexer://progress");
pub const LIBRARY_UPDATED: Channel<ScanProgress> = Channel::new("library://updated");
pub const SCOUT_PROGRESS: Channel<ScoutProgress> = Channel::new("scout://progress");
pub const MOVE_PROGRESS: Channel<MoveProgress> = Channel::new("file-ops://move-progress");
/// Number of playlist entries relinked after a move or its undo.
pub const PLAYLISTS_UPDATED: Channel<usize> = Channel::new("playlists://updated");
