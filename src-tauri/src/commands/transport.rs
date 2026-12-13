//! Transport: play/queue/seek/volume/pitch, DAC lock, previews, audio devices, stem cache stats.

use super::*;

#[tauri::command]
pub fn play_track(
    state: State<'_, AppState>,
    track_id: String,
    autoplay: Option<bool>,
    omakase_session: Option<String>,
    listen_mode: Option<String>,
) -> R<()> {
    state.next_radio_intent();
    let t = lookup(&state, &track_id)?;
    state.engine.send(EngineCmd::Load {
        track: playable_with_mode(&t, omakase_session, listen_mode),
        autoplay: autoplay.unwrap_or(true),
    })
}

#[tauri::command]
pub fn queue_next(state: State<'_, AppState>, track_id: Option<String>) -> R<()> {
    let next = match track_id.as_deref() {
        Some(id) => Some(playable(&lookup(&state, id)?, None)),
        None => None,
    };
    state.engine.send(EngineCmd::QueueNext(next))
}

#[tauri::command]
pub fn transport(state: State<'_, AppState>, action: String) -> R<()> {
    let cmd = match action.as_str() {
        "play" => EngineCmd::Play,
        "pause" => EngineCmd::Pause,
        "toggle" => EngineCmd::Toggle,
        "stop" => {
            state.next_radio_intent();
            EngineCmd::Stop
        }
        other => return Err(format!("unknown transport action {other}")),
    };
    state.engine.send(cmd)
}

#[tauri::command]
pub fn seek(state: State<'_, AppState>, position_ms: u64) -> R<()> {
    state.engine.send(EngineCmd::Seek { ms: position_ms })
}

#[tauri::command]
pub fn set_volume(state: State<'_, AppState>, volume: f32) -> R<()> {
    state.engine.send(EngineCmd::SetVolume(volume))
}

#[tauri::command]
pub fn set_pitch(state: State<'_, AppState>, pitch: f32) -> R<()> {
    state.engine.send(EngineCmd::SetPitch(pitch))
}

#[tauri::command]
pub fn set_dac_lock(state: State<'_, AppState>, locked: bool) -> R<()> {
    if locked && state.engine.radio_status().active {
        return Err("Stop DJ Mode before enabling Bit-Perfect DAC Lock".into());
    }
    state.engine.send(EngineCmd::SetDacLock(locked))
}

#[tauri::command]
pub fn set_stem_gains(state: State<'_, AppState>, gains_db: Vec<f32>) -> R<()> {
    let mut g = [0.0f32; 4];
    for (i, v) in gains_db.into_iter().take(4).enumerate() {
        g[i] = v;
    }
    state.engine.send(EngineCmd::SetStemGains(g))
}

#[tauri::command]
pub fn set_stem_strip_open(state: State<'_, AppState>, open: bool) -> R<()> {
    state.engine.send(EngineCmd::SetStemStripOpen(open))
}

#[tauri::command]
pub fn preview_track(state: State<'_, AppState>, track_id: String, start_ratio: Option<f32>) -> R<()> {
    let t = lookup(&state, &track_id)?;
    state.engine.start_preview(playable(&t, None), start_ratio.unwrap_or(0.35))
}

#[tauri::command]
pub fn stop_preview(state: State<'_, AppState>) -> R<()> {
    state.engine.stop_preview()
}

#[tauri::command]
pub fn engine_status(state: State<'_, AppState>) -> EngineStatus {
    state.engine.status()
}

#[tauri::command]
pub fn list_audio_devices() -> R<Vec<crate::audio::output::AudioDeviceInfo>> {
    crate::audio::output::list_render_devices()
}

#[tauri::command]
pub fn set_audio_device(state: State<'_, AppState>, device: Option<String>) -> R<()> {
    state.engine.send(EngineCmd::SetDevice(device))
}

#[derive(Serialize, ts_rs::TS)]
pub struct StemCacheStats {
    pub path: String,
    pub bytes: u64,
    pub cap_bytes: u64,
    pub file_count: usize,
}

#[tauri::command]
pub fn get_stem_cache_stats() -> R<StemCacheStats> {
    const CAP_BYTES: u64 = 40 * 1024 * 1024 * 1024;
    let root = crate::paths::stems_root();
    let unc = crate::paths::to_unc_path(&root);
    let mut bytes = 0u64;
    let mut file_count = 0usize;
    if unc.is_dir() {
        let mut stack = vec![unc];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if let Ok(md) = ent.metadata() {
                        if md.is_dir() {
                            stack.push(p);
                        } else if md.is_file() {
                            bytes = bytes.saturating_add(md.len());
                            file_count += 1;
                        }
                    }
                }
            }
        }
    }
    Ok(StemCacheStats { path: root, bytes, cap_bytes: CAP_BYTES, file_count })
}
