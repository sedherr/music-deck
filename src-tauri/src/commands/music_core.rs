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
