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
        seek_count: u32,
    },
}

pub(crate) fn resolve_listen_mode(
    explicit_listen_mode: Option<&str>,
    omakase_session: Option<&str>,
    output_mode: &str,
) -> String {
    if omakase_session.is_some() {
        "omakase".to_string()
    } else if let Some(m) = explicit_listen_mode.map(str::trim).filter(|s| !s.is_empty()) {
        m.to_string()
    } else if output_mode == "32f DJ" {
        "pirate_radio".to_string()
    } else {
        "library".to_string()
    }
}

/// Maps a finished playback session into an online `MDTH` v1 reward in `[-1.0, 1.0]`.
/// Excludes `verify`, `audition_clip`, and `sample_jar` so deliberate phrase/clip auditioning
/// never pollutes full-track preference poles or transition weights.
pub(crate) fn compute_finish_taste_reward(
    mode: &str,
    listened_ms: u64,
    duration_ms: u64,
    completed: bool,
    seek_count: u32,
) -> Option<f32> {
    if matches!(mode, "verify" | "audition_clip" | "sample_jar") {
        return None;
    }
    if completed || (duration_ms > 0 && listened_ms.saturating_mul(100) >= duration_ms.saturating_mul(80)) {
        return Some(0.85);
    }
    if listened_ms >= 60_000 {
        return Some(0.45);
    }
    if listened_ms < 20_000 && duration_ms >= 30_000 && seek_count == 0 {
        return Some(-0.55);
    }
    None
}

pub(crate) fn qualifies_for_play_count(mode: &str, listened_ms: u64, duration_ms: u64, completed: bool) -> bool {
    if matches!(mode, "verify" | "audition_clip") {
        return false;
    }
    completed || listened_ms >= 30_000 || (duration_ms > 0 && (listened_ms as f64 / duration_ms as f64) >= 0.5)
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
                let mut open_events: std::collections::HashMap<u64, (String, String, String)> =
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
                                    open_events.insert(playback_seq, (track_id, id, mode));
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
                            seek_count,
                        } => {
                            if let Some((tid, eid, mode)) = open_events.remove(&playback_seq) {
                                if tid == track_id {
                                    let state = app_tel.state::<AppState>();
                                    if let Err(e) = state.with_telemetry(|t| {
                                        t.finish_play_with_seeks(&eid, listened_ms, duration_ms, completed, seek_count)
                                    }) {
                                        state.push_log("telemetry", &e);
                                    } else {
                                        if qualifies_for_play_count(&mode, listened_ms, duration_ms, completed) {
                                            if let Ok(mut proj) = state.projection.lock() {
                                                proj.increment_play_count(&track_id);
                                            }
                                        }
                                        if let Some(reward) =
                                            compute_finish_taste_reward(&mode, listened_ms, duration_ms, completed, seek_count)
                                        {
                                            let prev_id = state.last_observed_track_id.lock().ok().and_then(|g| g.clone());
                                            let _ = state.observe_taste_signal(&track_id, prev_id.as_deref(), reward);
                                            if reward > 0.0 {
                                                if let Ok(mut last) = state.last_observed_track_id.lock() {
                                                    *last = Some(track_id.clone());
                                                }
                                            }
                                        }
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
                listen_mode,
                omakase_session,
                varispeed_ratio,
            } => {
                if !is_ephemeral_pack_id(&track_id) {
                    let mode = resolve_listen_mode(
                        listen_mode.as_deref(),
                        omakase_session.as_deref(),
                        &output_mode,
                    );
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
            EngineEvent::TrackEnded { playback_seq, track_id, listened_ms, duration_ms, completed, seek_count } => {
                if !is_ephemeral_pack_id(&track_id) {
                    let _ = tel_tx.send(TelemetryJob::Finish {
                        playback_seq,
                        track_id: track_id.clone(),
                        listened_ms,
                        duration_ms,
                        completed,
                        seek_count,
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
    #[ts(type = "\"Shared\" | \"Bit-Perfect\" | \"DSP Active\" | \"DSP Pitch\" | \"32f DJ\"")]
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

#[cfg(test)]
mod taste_reward_tests {
    use super::compute_finish_taste_reward;

    #[test]
    fn audition_and_sample_jar_never_emit_taste_reward() {
        assert_eq!(compute_finish_taste_reward("audition_clip", 5_000, 240_000, false, 0), None);
        assert_eq!(compute_finish_taste_reward("sample_jar", 180_000, 240_000, true, 0), None);
        assert_eq!(compute_finish_taste_reward("verify", 240_000, 240_000, true, 0), None);
    }

    #[test]
    fn full_listen_maps_completion_sustained_and_early_skip() {
        assert_eq!(compute_finish_taste_reward("library", 240_000, 240_000, true, 0), Some(0.85));
        assert_eq!(compute_finish_taste_reward("omakase", 200_000, 240_000, false, 0), Some(0.85));
        assert_eq!(compute_finish_taste_reward("library", 75_000, 240_000, false, 1), Some(0.45));
        assert_eq!(compute_finish_taste_reward("library", 8_000, 240_000, false, 0), Some(-0.55));
        // Scrubbing within first 20s is not treated as an early skip.
        assert_eq!(compute_finish_taste_reward("library", 8_000, 240_000, false, 2), None);
    }
}
