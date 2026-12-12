//! Pirate Radio (DJ mode): arc planning, deck control, peaks, crates.

use super::*;

pub(super) async fn plan_arc_with_fallback(
    state: &AppState,
    params: &RadioParams,
    horizon: usize,
    current_track_id: Option<&str>,
    current_pitch_pct: Option<f32>,
    current_half_time: bool,
    exclude_ids: &[String],
    disliked_track_id: Option<&str>,
) -> R<(String, Vec<RadioArcItem>)> {
    let body = json!({
        "station": params.station,
        "crate_type": params.crate_type,
        "crate_value": params.crate_value,
        "seed_track_id": params.seed_track_id,
        "seed_query": params.seed_query,
        "current_track_id": current_track_id,
        "current_pitch_pct": current_pitch_pct,
        "current_half_time": current_half_time,
        "screw_bias_pct": params.screw_bias_pct,
        "arc_drift": params.arc_drift,
        "anchor_gravity": params.anchor_gravity,
        "unheard_ratio": params.unheard_ratio,
        "horizon": horizon,
        "exclude_track_ids": exclude_ids,
        "disliked_track_id": disliked_track_id,
    });
    if let Ok(v) = state.core.plan_radio_arc(body).await {
        match crate::audio::radio::parse_core_arc(&v) {
            Ok(Some(planned)) => return Ok(planned),
            Ok(None) => {}
            // Falling back is still right, but no longer silent.
            Err(e) => state.push_log("radio", &format!("{e}; using the built-in planner")),
        }
    }
    let (mut candidates, mut banned, mut anchors, crate_ids) = state.with_catalog(|c| {
        let cand = c.radio_candidates()?;
        let (b, a) = c.banned_and_anchor_seeds().unwrap_or_default();
        let cids = c
            .crate_track_ids(&params.crate_type, params.crate_value.as_deref().unwrap_or(""))
            .unwrap_or(None);
        Ok((cand, b, a, cids))
    })?;
    if let Some(ids) = crate_ids {
        let filtered: Vec<_> = candidates.iter().filter(|r| ids.contains(&r.id)).cloned().collect();
        if !filtered.is_empty() {
            candidates = filtered;
        }
    }
    for id in exclude_ids {
        banned.insert(id.clone());
    }
    if let Some(did) = disliked_track_id {
        banned.insert(did.to_string());
    }
    let (counts, ratings) = state.with_telemetry(|t| Ok((t.play_counts()?, t.ratings()?))).unwrap_or_default();
    for (tid, stars) in ratings {
        if stars <= 1.0 {
            banned.insert(tid);
        } else if stars >= 4.5 {
            anchors.insert(tid);
        }
    }
    let arc = plan_arc_sqlite(
        &candidates,
        &banned,
        &anchors,
        &counts,
        params,
        current_track_id,
        current_pitch_pct,
        current_half_time,
        horizon,
    );
    Ok(("sqlite_fallback".into(), arc))
}

#[tauri::command]
pub async fn radio_start(state: State<'_, AppState>, params: Option<RadioParams>) -> R<()> {
    let p = params.unwrap_or_default().sanitized();
    if let Some(ref seed) = p.seed_track_id {
        if is_ephemeral_pack_id(seed) {
            return Err("Auto DJ requires a catalog track — wait for library sync to finish".into());
        }
    }
    // P1-6: Version the originating intent BEFORE async planning & blocking deck preparation
    // so a later Stop, Load, or newer RadioStart cleanly cancels stale work before commit.
    let intent = state.next_radio_intent();
    let (planner, mut arc) = plan_arc_with_fallback(&state, &p, 8, None, None, false, &[], None).await?;
    if !state.is_radio_intent_current(intent) {
        return Ok(());
    }
    let a_meta = (!arc.is_empty()).then(|| arc.remove(0));
    let b_meta = (!arc.is_empty()).then(|| arc.remove(0));
    let a_row = a_meta
        .as_ref()
        .and_then(|m| state.with_catalog(|c| c.radio_track(&m.track_id)).ok().flatten());
    let b_row = b_meta
        .as_ref()
        .and_then(|m| state.with_catalog(|c| c.radio_track(&m.track_id)).ok().flatten());
    if a_meta.is_none() && b_meta.is_none() {
        return Err(format!("Auto DJ's {planner} planner returned no tracks for the selected crate"));
    }
    if a_row.is_none() && b_row.is_none() {
        // e.g. music-core planned from an index this app's local catalog doesn't hold.
        return Err(format!(
            "Auto DJ's {planner} planner picked tracks that aren't in this library's catalog; \
             wait for library sync, or check that music-core and Music Deck use the same index"
        ));
    }

    // P1-6: Move blocking audio decode/window prep off Tokio async worker threads.
    let (deck_a, deck_b) = tokio::task::spawn_blocking(move || {
        let prep = |meta: Option<RadioArcItem>, row: Option<crate::db::catalog::RadioCatalogRow>| -> Option<PreparedDeckTrack> {
            let (m, r) = (meta?, row?);
            let end_ms = (r.duration_ms.max(45_000) as u64).max(m.cue_out_ms.saturating_add(16_000));
            PreparedDeckTrack::open_window(&r, m, 0, end_ms).ok()
        };
        (prep(a_meta, a_row), prep(b_meta, b_row))
    })
    .await
    .map_err(|e| format!("radio deck prep join failed: {e}"))?;

    if !state.is_radio_intent_current(intent) {
        return Ok(());
    }
    if deck_a.is_none() && deck_b.is_none() {
        return Err("Auto DJ could not decode any candidate tracks from the selected crate".into());
    }
    // Deck A is the one on air at start. If only the second pick opened, put it on
    // Deck A so playback starts; the engine then cues the next arc item into Deck B.
    let (deck_a, deck_b) = match (deck_a, deck_b) {
        (None, Some(b)) => {
            state.push_log("radio", "Auto DJ could not open its first pick; starting from the second");
            (Some(b), None)
        }
        pair => pair,
    };
    state.engine.send(EngineCmd::RadioStart { params: p, planner, arc, deck_a, deck_b })
}

#[tauri::command]
pub fn radio_stop(state: State<'_, AppState>) -> R<()> {
    state.next_radio_intent();
    state.engine.send(EngineCmd::RadioStop)
}

#[tauri::command]
pub async fn radio_update_params(state: State<'_, AppState>, params: RadioParams) -> R<()> {
    let params = params.sanitized();
    let rs = state.engine.radio_status();
    let active_deck = if rs.active_deck == crate::audio::radio::DeckId::B { &rs.deck_b } else { &rs.deck_a };
    let cued_deck = if rs.active_deck == crate::audio::radio::DeckId::B { &rs.deck_a } else { &rs.deck_b };
    let mut exclude: Vec<String> = Vec::new();
    if let Some(ref id) = active_deck.track_id {
        exclude.push(id.clone());
    }
    if let Some(ref id) = cued_deck.track_id {
        exclude.push(id.clone());
    }
    let cur_id = rs.active.then(|| active_deck.track_id.as_deref()).flatten();
    let cur_pitch = cur_id.map(|_| active_deck.pitch_pct);
    let cur_ht = cur_id.is_some() && active_deck.half_time;
    let (planner, arc) = plan_arc_with_fallback(&state, &params, 6, cur_id, cur_pitch, cur_ht, &exclude, None).await?;
    state.engine.send(EngineCmd::RadioSetArc { params, planner, arc })
}

#[tauri::command]
pub fn radio_deck_control(state: State<'_, AppState>, action: RadioDeckAction) -> R<()> {
    if let RadioDeckAction::DislikeCut { track_id: Some(ref tid) } = action {
        let _ = state.with_telemetry(|t| t.rate_track(tid, Some(0.5), "pirate_radio"));
    }
    state.engine.send(EngineCmd::RadioDeckAction(action))
}

#[tauri::command]
pub fn radio_status(state: State<'_, AppState>) -> RadioStatePayload {
    state.engine.radio_status()
}

#[tauri::command]
pub fn load_radio_peaks(state: State<'_, AppState>, track_id: String) -> R<Response> {
    if let Some(peaks) = state.engine.deck_peaks(&track_id) {
        return Ok(Response::new((*peaks).clone()));
    }
    Ok(Response::new(state.with_catalog(|c| c.load_waveform_peaks(&track_id))?))
}

#[tauri::command]
pub async fn list_radio_crates(state: State<'_, AppState>) -> R<crate::db::catalog::RadioCrates> {
    if let Ok(v) = state.core.radio_crates().await {
        match serde_json::from_value(v) {
            Ok(crates) => return Ok(crates),
            // used to be passed to the UI as-is; now it falls back like an offline core
            Err(e) => state.push_log("radio", &format!("music-core crates rejected: {e}; using the catalog")),
        }
    }
    let counts = state.with_telemetry(|t| t.play_counts()).unwrap_or_default();
    state.with_catalog(|c| c.list_radio_crates(&counts))
}
