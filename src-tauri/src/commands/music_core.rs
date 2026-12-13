//! music-core bridge: neighbours, semantic search, geodesic paths, sync/health/enrichment.

use super::*;

#[tauri::command]
pub async fn track_neighbors(state: State<'_, AppState>, track_id: String, k: Option<usize>) -> R<Vec<SearchHit>> {
    use std::collections::{HashMap, HashSet};

    let limit = k.unwrap_or(8).clamp(1, 30);
    let ratings = state.with_telemetry(|t| t.ratings()).unwrap_or_default();

    // Try true 512-D CLAP CSLS neighbors from music-core first when online.
    if state.core.snapshot().reachable {
        let disliked: Vec<String> = ratings
            .iter()
            .filter_map(|(id, &r)| (r <= 1.0).then(|| id.clone()))
            .collect();
        let core = state.core.clone();
        if let Ok(hits) = core.track_neighbors(&track_id, limit, &disliked).await {
            if !hits.is_empty() {
                let live_ids: HashSet<String> = state
                    .with_catalog(|c| Ok(c.tracks()?.into_iter().map(|t| t.id).collect()))
                    .unwrap_or_default();
                let filtered: Vec<SearchHit> = hits
                    .into_iter()
                    .filter(|h| {
                        h.track_id != track_id
                            && (live_ids.is_empty() || live_ids.contains(&h.track_id))
                            && !ratings.get(&h.track_id).copied().is_some_and(|r| r <= 1.0)
                    })
                    .take(limit)
                    .collect();
                if !filtered.is_empty() {
                    return Ok(filtered);
                }
            }
        }
    }

    // Local hybrid MDVC v1 OPQ-RPQ64 + QD=8 cold f16 sidecar parity/fallback (offline-first).
    if let Some(sidecar) = state.get_or_load_vector_sidecar() {
        let _ = state.ensure_projection_loaded();
        let seed_info = state.projection.lock().ok().and_then(|proj| {
            let bridge = proj.sidecar_bridge()?;
            let dense = proj.dense_id(&track_id)?;
            let slot = bridge.proj_to_slot(crate::db::smart_crate::ProjDenseId(dense))?;
            let src_track = proj.track_by_dense(dense)?.clone();
            Some((slot.0, src_track))
        });
        if let Some((seed_slot, src_track)) = seed_info {
            if let Ok(Some(anchor_vec)) = sidecar.read_slot_anchor_vector(seed_slot) {
                if let Ok(res) = sidecar.search(&anchor_vec, (limit * 4).max(32), None, None, None) {
                    let taste_head_snap = state.taste_head.lock().ok().and_then(|g| g.clone());
                    let src_release = src_track.release_id.as_deref();
                    let src_album_key = (
                        src_track.artist.to_ascii_lowercase(),
                        src_track.album.to_ascii_lowercase(),
                    );
                    let src_artist_key = src_track
                        .creator
                        .as_deref()
                        .or(src_track.moniker.as_deref())
                        .or(Some(src_track.artist.as_str()))
                        .map(|s| s.to_ascii_lowercase());

                    let mut scored_hits: Vec<(f32, Track)> = Vec::new();
                    if let Ok(proj) = state.projection.lock() {
                        if let Some(bridge) = proj.sidecar_bridge() {
                            for h in res.hits {
                                if h.slot_id == seed_slot {
                                    continue;
                                }
                                let Some(p_id) = bridge.slot_to_proj(crate::db::smart_crate::SidecarSlotId(h.slot_id)) else {
                                    continue;
                                };
                                let Some(cand) = proj.track_by_dense(p_id.0) else {
                                    continue;
                                };
                                if cand.id == track_id || ratings.get(&cand.id).copied().is_some_and(|r| r <= 1.0) {
                                    continue;
                                }
                                if let (Some(sr), Some(cr)) = (src_release, cand.release_id.as_deref()) {
                                    if sr == cr {
                                        continue;
                                    }
                                }
                                if !src_album_key.1.is_empty()
                                    && cand.artist.to_ascii_lowercase() == src_album_key.0
                                    && cand.album.to_ascii_lowercase() == src_album_key.1
                                {
                                    continue;
                                }
                                let mut final_score = h.score;
                                if let Some(ref th) = taste_head_snap {
                                    if th.activation_alpha() > 0.0 {
                                        if let Ok(Some(cand_vec)) = sidecar.read_slot_anchor_vector(h.slot_id) {
                                            let bd = th.score_candidate(&cand_vec, Some(&anchor_vec));
                                            final_score += 0.15 * bd.combined_boost;
                                        }
                                    }
                                }
                                scored_hits.push((final_score, cand.clone()));
                            }
                        }
                    }
                    scored_hits.sort_by(|a, b| b.0.total_cmp(&a.0));
                    let mut seen_artists: HashSet<String> = HashSet::new();
                    if let Some(sa) = src_artist_key {
                        seen_artists.insert(sa);
                    }
                    let mut out: Vec<SearchHit> = Vec::with_capacity(limit);
                    for (sc, cand) in scored_hits {
                        if out.len() >= limit {
                            break;
                        }
                        let akey = cand
                            .creator
                            .as_deref()
                            .or(cand.moniker.as_deref())
                            .unwrap_or(cand.artist.as_str())
                            .to_ascii_lowercase();
                        if !akey.is_empty() && !seen_artists.insert(akey) {
                            continue;
                        }
                        out.push(SearchHit {
                            track_id: cand.id,
                            score: Some(sc as f64),
                        });
                    }
                    if !out.is_empty() {
                        return Ok(out);
                    }
                }
            }
        }
    }

    // Seamless offline fallback: local 3D UMAP neighborhood scorer.
    let (tracks, umap_pts) = {
        let tracks = state.with_catalog(|c| c.tracks())?;
        let umap_pts = state.with_catalog(|c| c.load_umap_points()).unwrap_or_default();
        (tracks, umap_pts)
    };
    let by_id: HashMap<&str, &Track> = tracks.iter().map(|t| (t.id.as_str(), t)).collect();
    let pt_by_id: HashMap<&str, (f32, f32, f32)> = umap_pts.iter().map(|p| (p.id.as_str(), (p.x, p.y, p.z))).collect();

    let src = by_id.get(track_id.as_str()).copied();
    let src_release = src.and_then(|t| t.release_id.as_deref());
    let src_album_key = src.map(|t| (t.artist.to_ascii_lowercase(), t.album.to_ascii_lowercase()));
    let src_artist_key = src
        .and_then(|t| t.creator.as_deref().or(t.moniker.as_deref()).or(Some(t.artist.as_str())))
        .map(|s| s.to_ascii_lowercase());

    // Snap to an indexed sibling if this track lacks a direct UMAP point.
    let anchor_id: &str = if pt_by_id.contains_key(track_id.as_str()) {
        track_id.as_str()
    } else if let Some(s) = src {
        tracks
            .iter()
            .find(|t| pt_by_id.contains_key(t.id.as_str()) && s.release_id.is_some() && t.release_id == s.release_id)
            .or_else(|| tracks.iter().find(|t| pt_by_id.contains_key(t.id.as_str()) && s.moniker.is_some() && t.moniker == s.moniker))
            .map(|t| t.id.as_str())
            .unwrap_or(track_id.as_str())
    } else {
        track_id.as_str()
    };

    let Some(&(ax, ay, az)) = pt_by_id.get(anchor_id) else {
        return Ok(Vec::new());
    };

    let mut scored: Vec<(f32, &str)> = Vec::with_capacity(umap_pts.len());
    for p in &umap_pts {
        if p.id == track_id || p.id == anchor_id {
            continue;
        }
        let Some(&cand) = by_id.get(p.id.as_str()) else {
            continue;
        };
        if ratings.get(&p.id).copied().is_some_and(|r| r <= 1.0) {
            continue;
        }
        // Exclude tracks from the same release or same artist+album so neighbors are genuine discoveries.
        if let (Some(sr), Some(cr)) = (src_release, cand.release_id.as_deref()) {
            if sr == cr {
                continue;
            }
        }
        if let Some((ref sa, ref salb)) = src_album_key {
            if !salb.is_empty() && cand.artist.to_ascii_lowercase() == *sa && cand.album.to_ascii_lowercase() == *salb {
                continue;
            }
        }
        let dx = p.x - ax;
        let dy = p.y - ay;
        let dz = p.z - az;
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2.is_finite() {
            scored.push((d2, p.id.as_str()));
        }
    }
    scored.sort_by(|a, b| a.0.total_cmp(&b.0));

    // Diversify: at most 1 neighbor per artist/creator, and prefer different artists from the source track first.
    let mut seen_artists: HashSet<String> = HashSet::new();
    if let Some(sa) = src_artist_key {
        seen_artists.insert(sa);
    }
    let mut picked: Vec<(f32, &str)> = Vec::with_capacity(limit);
    let mut fallback: Vec<(f32, &str)> = Vec::new();

    for (d2, id) in scored {
        if picked.len() >= limit {
            break;
        }
        let Some(&cand) = by_id.get(id) else { continue };
        let akey = cand
            .creator
            .as_deref()
            .or(cand.moniker.as_deref())
            .unwrap_or(cand.artist.as_str())
            .to_ascii_lowercase();
        if seen_artists.insert(akey) {
            picked.push((d2, id));
        } else if fallback.len() < limit {
            fallback.push((d2, id));
        }
    }
    for item in fallback {
        if picked.len() >= limit {
            break;
        }
        picked.push(item);
    }

    // Calibrate distance to a realistic 40%–95% similarity range relative to local neighborhood scale.
    let out = picked
        .into_iter()
        .enumerate()
        .map(|(rank, (d2, id))| {
            let dist = d2.sqrt() as f64;
            let raw = (-dist * 0.45).exp();
            // Gentle rank spread so close neighbors don't all collapse to the exact same integer %.
            let sim = (raw * 0.94 - (rank as f64) * 0.012).clamp(0.42, 0.95);
            SearchHit { track_id: id.to_string(), score: Some(sim) }
        })
        .collect();
    Ok(out)
}

#[tauri::command]
pub async fn semantic_search(state: State<'_, AppState>, query: String, k: Option<usize>) -> R<Vec<SearchHit>> {
    let want = k.unwrap_or(50);
    let fetch_k = (want * 3).max(60);
    let core = state.core.clone();
    let hits = core.semantic_search(&query, fetch_k).await?;
    let live_ids: std::collections::HashSet<String> = state.with_catalog(|c| {
        Ok(c.tracks()?.into_iter().map(|t| t.id).collect())
    })?;
    Ok(hits.into_iter().filter(|h| live_ids.contains(&h.track_id)).take(want).collect())
}

#[tauri::command]
pub async fn geodesic(
    state: State<'_, AppState>,
    from: String,
    to: String,
    hops: Option<usize>,
    avoid_negative_poles: Option<bool>,
) -> R<Vec<String>> {
    use std::collections::{HashMap, HashSet};

    let avoid = avoid_negative_poles.unwrap_or(true);
    let (by_id, indexed_ids, ratings) = {
        let tracks = state.with_catalog(|c| c.tracks())?;
        let umap_pts = state.with_catalog(|c| c.load_umap_points()).unwrap_or_default();
        let ratings = state.with_telemetry(|t| t.ratings()).unwrap_or_default();
        let by_id: HashMap<String, Track> = tracks.into_iter().map(|t| (t.id.clone(), t)).collect();
        let indexed_ids: HashSet<String> = umap_pts.into_iter().map(|p| p.id).collect();
        (by_id, indexed_ids, ratings)
    };

    let snap_indexed = |id: &str| -> String {
        if indexed_ids.contains(id) {
            return id.to_string();
        }
        let Some(src) = by_id.get(id) else {
            return id.to_string();
        };
        if let Some(rid) = &src.release_id {
            if let Some(t) = by_id.values().find(|t| indexed_ids.contains(&t.id) && t.release_id.as_ref() == Some(rid)) {
                return t.id.clone();
            }
        }
        if let Some(m) = &src.moniker {
            if let Some(t) = by_id.values().find(|t| indexed_ids.contains(&t.id) && t.moniker.as_ref() == Some(m)) {
                return t.id.clone();
            }
        }
        if let Some(l) = &src.label {
            if let Some(t) = by_id.values().find(|t| indexed_ids.contains(&t.id) && t.label.as_ref() == Some(l)) {
                return t.id.clone();
            }
        }
        if let Some(g) = &src.genre {
            if let Some(t) = by_id.values().find(|t| indexed_ids.contains(&t.id) && t.genre.as_ref() == Some(g)) {
                return t.id.clone();
            }
        }
        id.to_string()
    };

    let want_len = hops.unwrap_or(7).max(1) + 1;
    let q_from = snap_indexed(&from);
    let q_to = snap_indexed(&to);
    let core = state.core.clone();
    let raw_path = core.geodesic(&q_from, &q_to, want_len - 1, avoid).await?;

    let mut out = Vec::with_capacity(raw_path.len() + 2);
    let mut seen = HashSet::new();
    let push_unique = |id: String, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if seen.insert(id.clone()) {
            out.push(id);
        }
    };

    if by_id.contains_key(&from) {
        push_unique(from.clone(), &mut out, &mut seen);
    }
    for id in raw_path {
        if !by_id.contains_key(&id) || id == from || id == to || id == q_from || id == q_to {
            continue;
        }
        if avoid && ratings.get(&id).copied().is_some_and(|r| r <= 1.0) {
            continue;
        }
        push_unique(id, &mut out, &mut seen);
    }
    if by_id.contains_key(&to) {
        push_unique(to, &mut out, &mut seen);
    }
    while out.len() > want_len && out.len() > 2 {
        out.remove(out.len() / 2);
    }
    Ok(out)
}

#[tauri::command]
pub async fn core_sync(state: State<'_, AppState>) -> R<Value> {
    let core = state.core.clone();
    core.ensure_daemon_running().await;
    core.sync_incremental().await
}

#[tauri::command]
pub async fn core_health(state: State<'_, AppState>) -> R<Value> {
    let core = state.core.clone();
    core.health().await
}

#[tauri::command]
pub async fn core_enrich_delta(state: State<'_, AppState>) -> R<Value> {
    let core = state.core.clone();
    core.enrich_delta().await
}

#[tauri::command]
pub fn core_status(state: State<'_, AppState>) -> CoreStatus {
    state.core.snapshot()
}

/// Rich hybrid search / curation hit carrying local `MDTH` v1 provenance chips and harmonic metadata.
#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct HybridTrackHit {
    pub track_id: String,
    pub score: f64,
    pub provenance: Vec<crate::db::taste_head::ProvenanceChip>,
    pub unheard: bool,
    pub delta_camelot: Option<u8>,
}

#[tauri::command]
pub async fn local_sidecar_status(app: AppHandle) -> R<crate::db::taste_head::LocalSidecarStatus> {
    tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().current_local_sidecar_status())
        .await
        .map_err(|e| format!("local_sidecar_status task failed: {e}"))
}

#[tauri::command]
pub async fn get_taste_head_status(app: AppHandle) -> R<crate::db::taste_head::TasteHeadStatus> {
    tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().current_taste_head_status())
        .await
        .map_err(|e| format!("get_taste_head_status task failed: {e}"))
}

#[tauri::command]
pub fn set_taste_head_paused(
    state: State<'_, AppState>,
    paused: bool,
) -> R<crate::db::taste_head::TasteHeadStatus> {
    state.ensure_taste_head_loaded();
    let sidecar_enc = state.get_or_load_vector_sidecar().map(|s| s.encoder_id_blake3());
    let mut guard = state
        .taste_head
        .lock()
        .map_err(|_| "taste_head lock poisoned".to_string())?;
    let head = guard
        .as_mut()
        .ok_or_else(|| "taste head unavailable".to_string())?;
    head.set_paused(paused);
    if let Err(e) = state.persist_taste_head(head) {
        state.push_log("taste_head", &e);
    }
    Ok(head.status(sidecar_enc, AppState::taste_head_file_bytes()))
}

#[tauri::command]
pub fn reset_taste_head(state: State<'_, AppState>) -> R<crate::db::taste_head::TasteHeadStatus> {
    state.ensure_taste_head_loaded();
    let sidecar_enc = state.get_or_load_vector_sidecar().map(|s| s.encoder_id_blake3());
    let mut guard = state
        .taste_head
        .lock()
        .map_err(|_| "taste_head lock poisoned".to_string())?;
    let head = guard
        .as_mut()
        .ok_or_else(|| "taste head unavailable".to_string())?;
    head.reset();
    if let Err(e) = state.persist_taste_head(head) {
        state.push_log("taste_head", &e);
    }
    if let Ok(mut last) = state.last_observed_track_id.lock() {
        *last = None;
    }
    Ok(head.status(sidecar_enc, AppState::taste_head_file_bytes()))
}

#[tauri::command]
pub fn record_taste_feedback(
    state: State<'_, AppState>,
    track_id: String,
    seed_track_id: Option<String>,
    signal: String,
) -> R<crate::db::taste_head::TasteHeadStatus> {
    let reward = match signal.as_str() {
        "positive_anchor" => 0.90f32,
        "negative_pole" => -0.95f32,
        other => return Err(format!("unsupported taste feedback signal: {other}")),
    };
    if let Some(st) = state.observe_taste_signal(&track_id, seed_track_id.as_deref(), reward) {
        return Ok(st);
    }
    Ok(state.current_taste_head_status())
}

fn opt_delta_camelot(a: Option<&str>, b: Option<&str>) -> Option<u8> {
    let (ka, kb) = (a?, b?);
    crate::audio::radio::try_delta_camelot(ka, kb)
}

fn build_provenance_chips(
    cand: &Track,
    delta_camelot: Option<u8>,
    taste_chips: Vec<crate::db::taste_head::ProvenanceChip>,
    source_label: &str,
) -> Vec<crate::db::taste_head::ProvenanceChip> {
    use crate::db::taste_head::ProvenanceChip;
    let mut chips: Vec<ProvenanceChip> = Vec::with_capacity(4);
    if let (Some(delta), Some(key)) = (delta_camelot, cand.musical_key.as_deref().filter(|k| !k.trim().is_empty())) {
        if delta == 0 {
            chips.push(ProvenanceChip {
                kind: "harmonic".into(),
                label: format!("{} exact", key.trim()),
                weight: 0.9,
            });
        } else if delta == 1 {
            chips.push(ProvenanceChip {
                kind: "harmonic".into(),
                label: format!("{} ±1", key.trim()),
                weight: 0.65,
            });
        }
    }
    if cand.play_count == 0 {
        chips.push(ProvenanceChip {
            kind: "sidecar".into(),
            label: "unheard gem".into(),
            weight: 0.55,
        });
    }
    for c in taste_chips {
        if chips.len() >= 3 {
            break;
        }
        chips.push(c);
    }
    if chips.is_empty() {
        chips.push(ProvenanceChip {
            kind: "sidecar".into(),
            label: source_label.into(),
            weight: 0.5,
        });
    }
    chips.truncate(3);
    chips
}

/// Pure local hybrid Smart-Crate + MDVC v1 + MDTH v1 planner used by `hybrid_search_crate` and tests.
pub(crate) fn hybrid_search_local(
    proj: &LibraryProjection,
    sidecar: Option<&MdvcIndex>,
    taste_head: Option<&MdthTasteHead>,
    ratings: &std::collections::HashMap<String, f64>,
    seed_track_id: Option<&str>,
    filter: &crate::db::smart_crate::SmartCrateFilter,
    limit: usize,
) -> Vec<HybridTrackHit> {
    use std::collections::HashSet;

    let filter_active = !filter.is_empty();
    let bm = if filter_active {
        Some(proj.evaluate_smart_crate(filter))
    } else {
        None
    };
    if bm.as_ref().is_some_and(|b| b.is_empty()) {
        return Vec::new();
    }

    let seed_track: Option<&Track> = seed_track_id
        .and_then(|id| proj.dense_id(id))
        .and_then(|d| proj.track_by_dense(d));
    let src_release = seed_track.and_then(|t| t.release_id.as_deref());
    let src_album_key = seed_track.map(|t| (t.artist.to_ascii_lowercase(), t.album.to_ascii_lowercase()));
    let src_artist_key = seed_track.and_then(|t| {
        t.creator
            .as_deref()
            .or(t.moniker.as_deref())
            .or(Some(t.artist.as_str()))
            .map(|s| s.to_ascii_lowercase())
    });
    let ref_camelot = seed_track
        .and_then(|t| t.musical_key.as_deref())
        .or(filter.camelot_key.as_deref());

    // Path A: Local MDVC v1 sidecar + seed track anchor vector.
    if let (Some(sc), Some(bridge), Some(seed_id)) = (sidecar, proj.sidecar_bridge(), seed_track_id) {
        if let Some(seed_slot) = proj
            .dense_id(seed_id)
            .and_then(|d| bridge.proj_to_slot(crate::db::smart_crate::ProjDenseId(d)))
        {
            if let Ok(Some(anchor_vec)) = sc.read_slot_anchor_vector(seed_slot.0) {
                let (mask_owned, list_owned, allowed_count) = if let Some(ref b) = bm {
                    let (mask, cnt) = bridge.bitmap_to_slot_mask(b);
                    if cnt == 0 {
                        return Vec::new();
                    }
                    let list = if cnt <= 256 {
                        Some(bridge.bitmap_to_slot_list(b, 256))
                    } else {
                        None
                    };
                    (Some(mask), list, Some(cnt))
                } else {
                    (None, None, None)
                };
                if let Ok(res) = sc.search(
                    &anchor_vec,
                    (limit * 4).max(32),
                    mask_owned.as_deref(),
                    list_owned.as_deref(),
                    allowed_count,
                ) {
                    let mut scored: Vec<(f32, &Track, Vec<crate::db::taste_head::ProvenanceChip>, Option<u8>)> =
                        Vec::new();
                    for h in res.hits {
                        if h.slot_id == seed_slot.0 {
                            continue;
                        }
                        let Some(p_id) = bridge.slot_to_proj(crate::db::smart_crate::SidecarSlotId(h.slot_id)) else {
                            continue;
                        };
                        let Some(cand) = proj.track_by_dense(p_id.0) else {
                            continue;
                        };
                        if cand.id == seed_id || ratings.get(&cand.id).copied().is_some_and(|r| r <= 1.0) {
                            continue;
                        }
                        if let (Some(sr), Some(cr)) = (src_release, cand.release_id.as_deref()) {
                            if sr == cr {
                                continue;
                            }
                        }
                        if let Some((ref sa, ref salb)) = src_album_key {
                            if !salb.is_empty()
                                && cand.artist.to_ascii_lowercase() == *sa
                                && cand.album.to_ascii_lowercase() == *salb
                            {
                                continue;
                            }
                        }
                        let mut final_score = h.score;
                        let mut taste_chips = Vec::new();
                        if let Some(th) = taste_head {
                            if th.activation_alpha() > 0.0 {
                                if let Ok(Some(cand_vec)) = sc.read_slot_anchor_vector(h.slot_id) {
                                    let bd = th.score_candidate(&cand_vec, Some(&anchor_vec));
                                    final_score += 0.15 * bd.combined_boost;
                                    taste_chips = bd.provenance;
                                }
                            }
                        }
                        let delta = opt_delta_camelot(ref_camelot, cand.musical_key.as_deref());
                        if let Some(d) = delta {
                            if d == 0 {
                                final_score += 0.04;
                            } else if d == 1 {
                                final_score += 0.02;
                            }
                        }
                        let chips = build_provenance_chips(cand, delta, taste_chips, "MDVC match");
                        scored.push((final_score, cand, chips, delta));
                    }
                    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
                    let mut seen_artists: HashSet<String> = HashSet::new();
                    if let Some(sa) = src_artist_key {
                        seen_artists.insert(sa);
                    }
                    let mut out: Vec<HybridTrackHit> = Vec::with_capacity(limit);
                    for (sc_val, cand, chips, delta) in scored {
                        if out.len() >= limit {
                            break;
                        }
                        let akey = cand
                            .creator
                            .as_deref()
                            .or(cand.moniker.as_deref())
                            .unwrap_or(cand.artist.as_str())
                            .to_ascii_lowercase();
                        if !akey.is_empty() && !seen_artists.insert(akey) {
                            continue;
                        }
                        out.push(HybridTrackHit {
                            track_id: cand.id.clone(),
                            score: sc_val as f64,
                            provenance: chips,
                            unheard: cand.play_count == 0,
                            delta_camelot: delta,
                        });
                    }
                    return out;
                }
            }
        }
    }

    // Path B: Crate-only curation (no seed track) using SmartCrateIndex + optional MDTH taste head.
    if seed_track_id.is_none() {
        let mut candidates: Vec<(f32, &Track, Vec<crate::db::taste_head::ProvenanceChip>, Option<u8>)> = Vec::new();
        let total = proj.smart_crate().total_tracks() as u32;
        let dense_ids: Vec<u32> = if let Some(ref b) = bm {
            b.iter().take(4096).collect()
        } else {
            (0..total.min(4096)).collect()
        };
        for dense in dense_ids {
            let Some(cand) = proj.track_by_dense(dense) else { continue };
            if ratings.get(&cand.id).copied().is_some_and(|r| r <= 1.0) {
                continue;
            }
            let mut score = cand.taste_prior.unwrap_or(0.0) as f32;
            if cand.play_count == 0 {
                score += 0.15;
            }
            if let Some(r) = cand.rating {
                score += ((r - 3.0) * 0.1) as f32;
            }
            let mut taste_chips = Vec::new();
            if let (Some(sc), Some(bridge), Some(th)) = (sidecar, proj.sidecar_bridge(), taste_head) {
                if th.activation_alpha() > 0.0 {
                    if let Some(slot) = bridge.proj_to_slot(crate::db::smart_crate::ProjDenseId(dense)) {
                        if let Ok(Some(v)) = sc.read_slot_anchor_vector(slot.0) {
                            let bd = th.score_candidate(&v, None);
                            score += 0.35 * bd.combined_boost;
                            taste_chips = bd.provenance;
                        }
                    }
                }
            }
            let delta = opt_delta_camelot(ref_camelot, cand.musical_key.as_deref());
            let chips = build_provenance_chips(cand, delta, taste_chips, "crate match");
            candidates.push((score, cand, chips, delta));
        }
        candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut seen_artists: HashSet<String> = HashSet::new();
        let mut out: Vec<HybridTrackHit> = Vec::with_capacity(limit);
        for (sc_val, cand, chips, delta) in candidates {
            if out.len() >= limit {
                break;
            }
            let akey = cand
                .creator
                .as_deref()
                .or(cand.moniker.as_deref())
                .unwrap_or(cand.artist.as_str())
                .to_ascii_lowercase();
            if !akey.is_empty() && !seen_artists.insert(akey) {
                continue;
            }
            out.push(HybridTrackHit {
                track_id: cand.id.clone(),
                score: sc_val as f64,
                provenance: chips,
                unheard: cand.play_count == 0,
                delta_camelot: delta,
            });
        }
        return out;
    }

    Vec::new()
}

/// Hybrid Smart-Crate + local `MDVC` v1 + `MDTH` v1 search (with offline UMAP/music-core fallback).
#[tauri::command]
pub async fn hybrid_search_crate(
    state: State<'_, AppState>,
    seed_track_id: Option<String>,
    filter: crate::db::smart_crate::SmartCrateFilter,
    limit: Option<usize>,
) -> R<Vec<HybridTrackHit>> {
    let limit = limit.unwrap_or(16).clamp(1, 200);
    state.ensure_projection_loaded()?;
    let ratings = state.with_telemetry(|t| t.ratings()).unwrap_or_default();
    let sidecar = state.get_or_load_vector_sidecar();
    let taste_head_snap = state.taste_head.lock().ok().and_then(|g| g.clone());

    let local_hits = {
        let proj = state
            .projection
            .lock()
            .map_err(|_| "projection lock poisoned".to_string())?;
        hybrid_search_local(
            &proj,
            sidecar.as_deref(),
            taste_head_snap.as_ref(),
            &ratings,
            seed_track_id.as_deref(),
            &filter,
            limit,
        )
    };
    if !local_hits.is_empty() || seed_track_id.is_none() {
        return Ok(local_hits);
    }

    // Fallback when sidecar is absent or seed track is not in sidecar: delegate to `track_neighbors`
    // and enforce `SmartCrateFilter` strictly via `RoaringBitmap`.
    let seed_id = seed_track_id.unwrap();
    let raw_hits = track_neighbors(state.clone(), seed_id.clone(), Some((limit * 2).min(30))).await?;
    let proj = state
        .projection
        .lock()
        .map_err(|_| "projection lock poisoned".to_string())?;
    let bm = if !filter.is_empty() {
        Some(proj.evaluate_smart_crate(&filter))
    } else {
        None
    };
    let ref_camelot = proj
        .dense_id(&seed_id)
        .and_then(|d| proj.track_by_dense(d))
        .and_then(|t| t.musical_key.as_deref())
        .or(filter.camelot_key.as_deref());

    let mut out = Vec::with_capacity(limit);
    for h in raw_hits {
        if out.len() >= limit {
            break;
        }
        let Some(dense) = proj.dense_id(&h.track_id) else {
            continue;
        };
        if let Some(ref b) = bm {
            if !b.contains(dense) {
                continue;
            }
        }
        let Some(cand) = proj.track_by_dense(dense) else {
            continue;
        };
        let delta = opt_delta_camelot(ref_camelot, cand.musical_key.as_deref());
        let chips = build_provenance_chips(cand, delta, Vec::new(), "Audio match");
        out.push(HybridTrackHit {
            track_id: h.track_id,
            score: h.score.unwrap_or(0.0),
            provenance: chips,
            unheard: cand.play_count == 0,
            delta_camelot: delta,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod hybrid_search_tests {
    use super::*;
    use crate::db::smart_crate::{track_id_blake3_128, SmartCrateFilter};
    use crate::db::vector_sidecar::{MdvcBuilder, MDVC_DIM};

    fn make_track(id: &str, artist: &str, bpm: f64, camelot: &str, play_count: i64) -> Track {
        Track {
            id: id.into(),
            path: format!("D:\\Music\\{id}.flac"),
            title: format!("Title {id}"),
            artist: artist.into(),
            album: format!("Album {id}"),
            album_artist: None,
            track_no: Some(1),
            year: Some(2024),
            genre: Some("Electronic".into()),
            scene: Some("Dub".into()),
            label: None,
            moniker: None,
            creator: None,
            duration_ms: Some(240_000),
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
            codec: Some("flac".into()),
            bpm: Some(bpm),
            musical_key: Some(camelot.into()),
            dr: None,
            rg_track_gain: None,
            rg_track_peak: None,
            cue_start_sample: None,
            cue_end_sample: None,
            script_variants_json: None,
            atlas_id: None,
            atlas_uv: None,
            taste_prior: Some(0.4),
            release_id: None,
            nearest_neg_pole_sim: None,
            catalog_number: None,
            discogs_release_id: None,
            play_count,
            rating: None,
        }
    }

    #[test]
    fn hybrid_search_local_enforces_smart_crate_filter_and_emits_provenance() {
        let mut tracks = Vec::new();
        let mut vecs = Vec::new();
        for i in 0..8usize {
            let id = format!("trk_{i}");
            let bpm = if i % 2 == 0 { 128.0 } else { 95.0 };
            let key = if i < 4 { "8A" } else { "3B" };
            let plays = if i == 2 { 0 } else { 5 };
            tracks.push(make_track(&id, &format!("Artist {i}"), bpm, key, plays));
            let mut v = [0.0f32; MDVC_DIM];
            v[0] = 1.0;
            v[1] = (i as f32) * 0.05;
            vecs.push((track_id_blake3_128(&id), vec![v]));
        }

        let tmp = std::env::temp_dir().join(format!("music_deck_hybrid_test_{}.bin", uuid::Uuid::new_v4()));
        let enc = [7u8; 32];
        MdvcBuilder::build_to_file(&tmp, enc, 2, &vecs).expect("build sidecar");
        let sidecar = MdvcIndex::open(&tmp).expect("open sidecar");

        let mut proj = LibraryProjection::default();
        proj.load_tracks(tracks);
        proj.bind_sidecar_ids(sidecar.slot_ids().to_vec());

        let filter = SmartCrateFilter {
            unplayed_only: true,
            min_rating: None,
            min_bpm: Some(120.0),
            max_bpm: Some(135.0),
            genre: None,
            scene: None,
            artist: None,
            album: None,
            camelot_key: Some("8A".into()),
            max_delta_camelot: Some(0),
        };
        let hits = hybrid_search_local(
            &proj,
            Some(&sidecar),
            None,
            &std::collections::HashMap::new(),
            Some("trk_0"),
            &filter,
            8,
        );
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(hits.len(), 1, "only trk_2 matches unplayed + 120..135 BPM + 8A");
        assert_eq!(hits[0].track_id, "trk_2");
        assert!(hits[0].unheard);
        assert_eq!(hits[0].delta_camelot, Some(0));
        assert!(hits[0].provenance.iter().any(|c| c.kind == "harmonic"));
        assert!(hits[0].provenance.iter().any(|c| c.label == "unheard gem"));
    }
}
