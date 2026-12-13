//! Taste: ratings, Surprise Me / Omakase, sample roulette packs, loop search, stem jobs.

use super::*;

#[tauri::command]
pub fn rate_track(state: State<'_, AppState>, track_id: String, stars: Option<f64>) -> R<()> {
    state.with_telemetry(|t| t.rate_track(&track_id, stars, "manual"))?;
    if let Ok(mut proj) = state.projection.lock() {
        proj.update_rating(&track_id, stars);
    }
    if let Some(s) = stars {
        if s >= 4.0 {
            let reward = (((s - 3.0) / 2.0) as f32).clamp(0.5, 1.0);
            let _ = state.observe_taste_signal(&track_id, None, reward);
        } else if s <= 1.5 {
            let _ = state.observe_taste_signal(&track_id, None, -0.90);
        }
    }
    Ok(())
}

/// Surprise Me: picks (prior-weighted, disliked banned) and starts playback.
/// Optional `candidate_ids` scopes selection to the active Library filter.
#[tauri::command]
pub fn surprise_me(
    state: State<'_, AppState>,
    exclude: Option<String>,
    candidate_ids: Option<Vec<String>>,
) -> R<Option<OmakasePick>> {
    let scope_set: Option<std::collections::HashSet<String>> = candidate_ids.and_then(|v| {
        if v.is_empty() { None } else { Some(v.into_iter().collect()) }
    });
    let (candidates, seeds) = state.with_catalog(|c| {
        let seeds = c.preference_seeds().unwrap_or_default();
        let cand: Vec<(String, Option<String>, Option<f64>)> = c
            .tracks()?
            .into_iter()
            .filter(|t| scope_set.as_ref().map_or(true, |s| s.contains(&t.id)))
            .map(|t| (t.id, t.release_id, t.taste_prior))
            .collect();
        Ok((cand, seeds))
    })?;
    let pick = state.with_telemetry(|t| {
        let counts = t.play_counts()?;
        let ratings = t.ratings()?;
        t.pick_surprise_track(&candidates, &counts, &ratings, &seeds, exclude.as_deref())
    })?;
    if let Some(p) = &pick {
        let t = lookup(&state, &p.track_id)?;
        state.engine.send(EngineCmd::Load { track: playable(&t, Some(p.session_id.clone())), autoplay: true })?;
    }
    Ok(pick)
}

#[tauri::command]
pub fn reveal_omakase(state: State<'_, AppState>, session_id: String) -> R<Option<String>> {
    state.with_telemetry(|t| t.reveal_omakase(&session_id))
}

#[tauri::command]
pub fn rate_omakase(state: State<'_, AppState>, session_id: String, stars: f64) -> R<()> {
    let tid = state.with_telemetry(|t| t.rate_omakase(&session_id, stars))?;
    if let Some(track_id) = tid {
        if stars >= 4.0 {
            let reward = (((stars - 3.0) / 2.0) as f32).clamp(0.5, 1.0);
            let _ = state.observe_taste_signal(&track_id, None, reward);
        } else if stars <= 1.5 {
            let _ = state.observe_taste_signal(&track_id, None, -0.90);
        }
    }
    Ok(())
}

#[tauri::command]
pub fn stage_roulette(
    state: State<'_, AppState>,
    track_id: String,
    kind: Option<String>,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
) -> R<String> {
    let kind = kind.unwrap_or_else(|| "track".into());
    let (norm_start, norm_end) = match (start_ms, end_ms) {
        (Some(s), Some(e)) => {
            let a = s.max(0);
            let b = e.max(0);
            if b >= a { (Some(a), Some(b)) } else { (Some(b), Some(a)) }
        }
        (Some(s), None) => (Some(s.max(0)), None),
        _ => (None, None),
    };
    let (start_bar, end_bar) = if kind.starts_with("radio") || norm_start.is_some() {
        let pos = norm_start.unwrap_or(0) as u64;
        let end = norm_end.map(|e| e as u64);
        let (sb, eb) = state
            .with_catalog(|c| Ok(c.bar_window_for_range(&track_id, pos, end, 8)))
            .unwrap_or((0, 8));
        (Some(sb), Some(eb))
    } else {
        (None, None)
    };
    state.with_telemetry(|t| t.stage_roulette(&track_id, &kind, start_bar, end_bar, norm_start, norm_end))
}

#[tauri::command]
pub fn list_staged_roulette(state: State<'_, AppState>) -> R<Vec<crate::db::telemetry::StagedRouletteItem>> {
    state.with_telemetry(|t| t.list_staged_roulette())
}

#[tauri::command]
pub fn remove_staged_roulette(state: State<'_, AppState>, item_id: String) -> R<()> {
    state.with_telemetry(|t| t.remove_staged_roulette(&item_id))
}

#[tauri::command]
pub fn update_staged_lane(state: State<'_, AppState>, item_id: String, lane_hint: String) -> R<()> {
    state.with_telemetry(|t| t.update_staged_lane(&item_id, &lane_hint))
}

#[derive(Serialize, ts_rs::TS)]
pub struct RoulettePackSummary {
    pub pack_name: String,
    pub pack_dir: String,
    pub als_path: Option<String>,
    pub adg_path: Option<String>,
    pub preview_path: Option<String>,
    pub modified_ms: u64,
    pub provenance: Value,
}

#[tauri::command]
pub fn list_roulette_packs() -> R<Vec<RoulettePackSummary>> {
    let root = crate::paths::packs_root();
    let unc_root = crate::paths::to_unc_path(&root);
    let Ok(entries) = std::fs::read_dir(&unc_root) else {
        return Ok(Vec::new());
    };
    let mut packs = Vec::new();
    for ent in entries.flatten() {
        let p = ent.path();
        if !p.is_dir() {
            continue;
        }
        let prov_path = p.join("provenance.json");
        let Ok(raw) = std::fs::read_to_string(&prov_path) else {
            continue;
        };
        let Ok(provenance) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let pack_name = ent.file_name().to_string_lossy().into_owned();
        let pack_dir = crate::paths::display_path(&p.to_string_lossy());
        let modified_ms = std::fs::metadata(&prov_path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let als_cand = p.join(format!("{pack_name}.als"));
        let adg_cand = p.join(format!("{pack_name}_16pad.adg"));
        let prev_cand = p.join("preview_mix.flac");
        packs.push(RoulettePackSummary {
            pack_name,
            pack_dir,
            als_path: als_cand.exists().then(|| crate::paths::display_path(&als_cand.to_string_lossy())),
            adg_path: adg_cand.exists().then(|| crate::paths::display_path(&adg_cand.to_string_lossy())),
            preview_path: prev_cand.exists().then(|| crate::paths::display_path(&prev_cand.to_string_lossy())),
            modified_ms,
            provenance,
        });
    }
    packs.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms));
    packs.truncate(40);
    Ok(packs)
}

#[tauri::command]
pub fn play_local_pack_audio(
    state: State<'_, AppState>,
    path: String,
    title: Option<String>,
    artist: Option<String>,
) -> R<()> {
    let in_packs = crate::paths::is_inside_root(&path, &crate::paths::packs_root());
    let in_stems = crate::paths::is_inside_root(&path, &crate::paths::stems_root());
    if !in_packs && !in_stems {
        return Err("audio path must be inside Ableton_Roulette_Packs or Music_Stems".into());
    }
    let display = crate::paths::display_path(&path);
    let track = PlayableTrack {
        id: format!("pack:{display}"),
        path: display,
        title: title.unwrap_or_else(|| "Roulette Preview".into()),
        artist: artist.unwrap_or_else(|| "Sample Jar".into()),
        album: "Ableton Roulette".into(),
        cue_start: None,
        cue_end: None,
        rg_gain_db: None,
        rg_peak: None,
        catalog_bit_depth: Some(16),
        omakase_session: None,
        listen_mode: Some("audition_clip".into()),
    };
    state.engine.send(EngineCmd::Load { track, autoplay: true })
}

#[tauri::command]
pub fn open_pack_in_shell(path: String) -> R<()> {
    if !crate::paths::is_inside_root(&path, &crate::paths::packs_root()) {
        return Err("path must be inside Ableton_Roulette_Packs".into());
    }
    let display = crate::paths::display_path(&path);
    let unc = crate::paths::to_unc_path(&display);
    if !unc.exists() {
        return Err(format!("path does not exist: {display}"));
    }
    crate::os_shell::open_local_path(&unc)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn search_loops(
    state: State<'_, AppState>,
    q: Option<String>,
    lane: Option<String>,
    bpm: Option<f64>,
    key: Option<String>,
    scene: Option<String>,
    label: Option<String>,
    bars: Option<u32>,
    limit: Option<u32>,
) -> R<Value> {
    let mut params: Vec<(String, String)> = Vec::new();
    if let Some(v) = q.filter(|s| !s.trim().is_empty()) {
        params.push(("q".into(), v));
    }
    if let Some(v) = lane.filter(|s| !s.trim().is_empty()) {
        params.push(("lane".into(), v));
    }
    if let Some(v) = bpm {
        params.push(("bpm".into(), format!("{v:.2}")));
    }
    if let Some(v) = key.filter(|s| !s.trim().is_empty()) {
        params.push(("key".into(), v));
    }
    if let Some(v) = scene.filter(|s| !s.trim().is_empty()) {
        params.push(("scene".into(), v));
    }
    if let Some(v) = label.filter(|s| !s.trim().is_empty()) {
        params.push(("label".into(), v));
    }
    if let Some(v) = bars {
        params.push(("bars".into(), v.to_string()));
    }
    if let Some(v) = limit {
        params.push(("limit".into(), v.to_string()));
    }
    let core = state.core.clone();
    core.search_loops(&params).await
}

#[tauri::command]
pub async fn request_stems(state: State<'_, AppState>, body: Value) -> R<Value> {
    let core = state.core.clone();
    core.request_stems(body).await
}

#[tauri::command]
pub async fn get_stem_job(state: State<'_, AppState>, job_id: String) -> R<Value> {
    let core = state.core.clone();
    core.get_stem_job(&job_id).await
}
