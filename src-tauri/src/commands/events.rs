//! Engine event forwarding to the WebView and telemetry.

use super::*;

enum TelemetryJob {
    Begin {
        playback_seq: u64,
        track_id: String,
        mode: String,
        varispeed_ratio: f64,
        omakase_session: Option<String>,
    },
    Finish {
        playback_seq: u64,
        track_id: String,
        listened_ms: u64,
        duration_ms: u64,
        completed: bool,
    },
}

/// Forwards engine events to the WebView and records play/skip/retention telemetry on a
/// dedicated background worker so SQLite WAL writes never stall `audio://position` or `audio://status`.
pub fn forward_engine_events(app: AppHandle, rx: Receiver<EngineEvent>) {
    let (tel_tx, tel_rx) = mpsc::channel::<TelemetryJob>();
    {
        let app_tel = app.clone();
        let _ = std::thread::Builder::new()
            .name("telemetry-writer".into())
            .spawn(move || {
                let mut open_events: std::collections::HashMap<u64, (String, String)> =
                    std::collections::HashMap::new();
                for job in tel_rx {
                    match job {
                        TelemetryJob::Begin {
                            playback_seq,
                            track_id,
                            mode,
                            varispeed_ratio,
                            omakase_session,
                        } => {
                            let state = app_tel.state::<AppState>();
                            match state.with_telemetry(|t| {
                                t.begin_play_with_ratio(
                                    &track_id,
                                    &mode,
                                    varispeed_ratio,
                                    omakase_session.as_deref(),
                                )
                            }) {
                                Ok(id) => {
                                    if let Ok(mut proj) = state.projection.lock() {
                                        proj.increment_play_count(&track_id);
                                    }
                                    open_events.insert(playback_seq, (track_id, id));
                                    if open_events.len() > 64 {
                                        if let Some(&oldest) = open_events.keys().min() {
                                            open_events.remove(&oldest);
                                        }
                                    }
                                }
                                Err(e) => state.push_log("telemetry", &e),
                            }
                        }
                        TelemetryJob::Finish {
                            playback_seq,
                            track_id,
                            listened_ms,
                            duration_ms,
                            completed,
                        } => {
                            if let Some((tid, eid)) = open_events.remove(&playback_seq) {
                                if tid == track_id {
                                    let state = app_tel.state::<AppState>();
                                    if let Err(e) = state.with_telemetry(|t| {
                                        t.finish_play(&eid, listened_ms, duration_ms, completed)
                                    }) {
                                        state.push_log("telemetry", &e);
                                    }
                                }
                            }
                        }
                    }
                }
            });
    }

    for ev in rx {
        match ev {
            EngineEvent::Status(s) => {
                app.emit_event(crate::ipc_events::AUDIO_STATUS, &s);
            }
            EngineEvent::Position { track_id, position_ms, duration_ms } => {
                app.emit_event(crate::ipc_events::AUDIO_POSITION, &position_payload(&track_id, position_ms, duration_ms));
            }
            EngineEvent::TrackStarted {
                playback_seq,
                track_id,
                title,
                artist,
                output_mode,
                omakase_session,
                varispeed_ratio,
            } => {
                if !is_ephemeral_pack_id(&track_id) {
                    let mode = if output_mode == "32f DJ" {
                        "pirate_radio".to_string()
                    } else {
                        output_mode.clone()
                    };
                    let _ = tel_tx.send(TelemetryJob::Begin {
                        playback_seq,
                        track_id: track_id.clone(),
                        mode,
                        varispeed_ratio,
                        omakase_session: omakase_session.clone(),
                    });
                }
                app.emit_event(
                    crate::ipc_events::AUDIO_TRACK_STARTED,
                    &track_started_payload(playback_seq, &track_id, &title, &artist, &output_mode, &omakase_session),
                );
            }
            EngineEvent::TrackEnded { playback_seq, track_id, listened_ms, duration_ms, completed } => {
                if !is_ephemeral_pack_id(&track_id) {
                    let _ = tel_tx.send(TelemetryJob::Finish {
                        playback_seq,
                        track_id: track_id.clone(),
                        listened_ms,
                        duration_ms,
                        completed,
                    });
                }
                app.emit_event(
                    crate::ipc_events::AUDIO_TRACK_ENDED,
                    &track_ended_payload(playback_seq, &track_id, listened_ms, duration_ms, completed),
                );
            }
            EngineEvent::Spectrum(bands) => {
                app.emit_event(crate::ipc_events::AUDIO_SPECTRUM, &bands);
            }
            EngineEvent::RadioState(rs) => {
                app.emit_event(crate::ipc_events::RADIO_STATE, &rs);
            }
            EngineEvent::RadioNeedReplenish {
                gen,
                params,
                tail_track_id,
                tail_pitch_pct,
                tail_half_time,
                exclude_ids,
                disliked_track_id,
            } => {
                let app2 = app.clone();
                tauri::async_runtime::spawn(async move {
                    let st = app2.state::<AppState>();
                    let replace = disliked_track_id.is_some();
                    match plan_arc_with_fallback(
                        &st,
                        &params,
                        8,
                        tail_track_id.as_deref(),
                        Some(tail_pitch_pct),
                        tail_half_time,
                        &exclude_ids,
                        disliked_track_id.as_deref(),
                    )
                    .await
                    {
                        Ok((planner, arc)) => {
                            let _ = st.engine.send(EngineCmd::RadioAppendArc {
                                gen,
                                replace,
                                planner,
                                arc,
                            });
                        }
                        Err(e) => {
                            st.push_log("radio", &format!("arc replenish failed: {e}"));
                            let _ = st.engine.send(EngineCmd::RadioReplenishFailed { gen });
                        }
                    }
                });
            }
            EngineEvent::MediaKey(k) => {
                app.emit_event(crate::ipc_events::AUDIO_MEDIA_KEY, &k);
            }
            EngineEvent::Error(e) => {
                app.state::<AppState>().push_log("audio", &e);
                app.emit_event(crate::ipc_events::AUDIO_ERROR, &e);
            }
        }
    }
}

// The three playback event payloads. Unlike the snake_case IPC structs these use camelCase keys
// (the UI reads `trackId`, `positionMs`); the wire goldens pin that.

/// `audio://position`.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct AudioPositionEvent {
    pub track_id: String,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
}

/// `audio://track-started`.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct TrackStartedEvent {
    pub playback_seq: u64,
    pub track_id: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    #[ts(type = "\"Shared\" | \"Bit-Perfect\" | \"DSP Pitch\" | \"32f DJ\"")]
    pub output_mode: String,
    pub omakase_session: Option<String>,
}

/// `audio://track-ended`.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct TrackEndedEvent {
    pub playback_seq: u64,
    pub track_id: String,
    pub listened_ms: u64,
    pub duration_ms: u64,
    pub completed: bool,
}

pub(crate) fn position_payload(track_id: &str, position_ms: u64, duration_ms: Option<u64>) -> AudioPositionEvent {
    AudioPositionEvent { track_id: track_id.to_string(), position_ms, duration_ms }
}

pub(crate) fn track_started_payload(
    playback_seq: u64,
    track_id: &str,
    title: &Option<String>,
    artist: &Option<String>,
    output_mode: &str,
    omakase_session: &Option<String>,
) -> TrackStartedEvent {
    TrackStartedEvent {
        playback_seq,
        track_id: track_id.to_string(),
        title: title.clone(),
        artist: artist.clone(),
        output_mode: output_mode.to_string(),
        omakase_session: omakase_session.clone(),
    }
}

pub(crate) fn track_ended_payload(playback_seq: u64, track_id: &str, listened_ms: u64, duration_ms: u64, completed: bool) -> TrackEndedEvent {
    TrackEndedEvent { playback_seq, track_id: track_id.to_string(), listened_ms, duration_ms, completed }
}
