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

pub fn stem_cache_cap_bytes() -> u64 {
    crate::audio::stem_cache::stem_cache_cap_bytes()
}

fn stem_cache_stats_sync() -> StemCacheStats {
    let s = crate::audio::stem_cache::get_stem_cache_disk_stats();
    StemCacheStats {
        path: s.path,
        bytes: s.bytes,
        cap_bytes: s.cap_bytes,
        file_count: s.file_count,
    }
}

#[tauri::command]
pub async fn get_stem_cache_stats() -> R<StemCacheStats> {
    tauri::async_runtime::spawn_blocking(stem_cache_stats_sync)
        .await
        .map_err(|e| format!("stem cache stats task failed: {e}"))
}

#[tauri::command]
pub async fn prune_stem_cache(clear_all: bool) -> R<StemCacheStats> {
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = crate::audio::stem_cache::lock_stem_cache();
        let root = crate::paths::stems_root();
        let unc = crate::paths::assert_writable(&root)?;
        let target_bytes = if clear_all { 0 } else { stem_cache_cap_bytes() };
        crate::audio::stem_cache::prune_stem_cache_dir(&unc, target_bytes, None)?;
        Ok(stem_cache_stats_sync())
    })
    .await
    .map_err(|e| format!("stem prune task failed: {e}"))?
}

#[cfg(test)]
mod stem_cache_tests {
    #[test]
    fn prune_stem_cache_dir_evicts_oldest_and_preserves_root() {
        let dir = std::env::temp_dir().join(format!("music_deck_stem_prune_{}", uuid::Uuid::new_v4()));
        let sub_old = dir.join("old_track");
        let sub_new = dir.join("new_track");
        std::fs::create_dir_all(&sub_old).unwrap();
        std::fs::create_dir_all(&sub_new).unwrap();
        let f_old = sub_old.join("vocals.flac");
        let f_new = sub_new.join("vocals.flac");
        std::fs::write(&f_old, vec![1u8; 4000]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&f_new, vec![2u8; 3000]).unwrap();

        {
            let _guard = crate::audio::stem_cache::lock_stem_cache();
            crate::audio::stem_cache::prune_stem_cache_dir(&dir, 3500, None).unwrap();
        }
        assert!(!f_old.exists(), "oldest file should be evicted first");
        assert!(!sub_old.exists(), "emptied subdirectory should be removed");
        assert!(f_new.exists(), "newest file within cap must be kept");

        {
            let _guard = crate::audio::stem_cache::lock_stem_cache();
            crate::audio::stem_cache::prune_stem_cache_dir(&dir, 0, None).unwrap();
        }
        assert!(!f_new.exists(), "clear_all must evict all cached stem files");
        assert!(dir.is_dir(), "root directory itself must be preserved");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
