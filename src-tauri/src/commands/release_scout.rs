//! Taste profile and External Release Scout.

use super::*;

#[tauri::command]
pub fn get_taste_profile(state: State<AppState>) -> R<TasteProfile> {
    let tracks = state.with_catalog(|c| c.tracks()).unwrap_or_default();
    state.with_telemetry(|t| taste::compute_taste_profile(&tracks, t))
}

#[tauri::command]
pub fn scout_snapshot(state: State<AppState>) -> R<ScoutSnapshot> {
    let tracks = state.with_catalog(|c| c.tracks()).unwrap_or_default();
    let refreshing = state.scout_busy.load(Ordering::Relaxed);
    state.with_telemetry(|t| {
        let _ = scout::reconcile_wantlist(t, &tracks);
        Ok(ScoutSnapshot {
            items: t.list_scout_items()?,
            wantlist: t.list_wantlist()?,
            mutes: t.list_scout_mutes()?,
            last_fetched_at: t.last_scout_fetch_at()?,
            refreshing,
        })
    })
}

#[tauri::command]
pub async fn scout_refresh(
    app: AppHandle,
    state: State<'_, AppState>,
    chaos: Option<f64>,
    reroll: Option<bool>,
) -> R<ScoutSnapshot> {
    if state
        .scout_busy
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return scout_snapshot(state);
    }

    struct BusyGuard<'a>(&'a AtomicBool);
    impl Drop for BusyGuard<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    let _guard = BusyGuard(&state.scout_busy);

    // 1. Snapshot taste, owned catalog, mutes, previous items, and previous seeds synchronously.
    let tracks = state.with_catalog(|c| c.tracks()).unwrap_or_default();
    let prev_seeds = state
        .last_scout_seeds
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default();
    let (profile, muted_artists, muted_labels, prev_item_ids) = state.with_telemetry(|t| {
        let _ = scout::reconcile_wantlist(t, &tracks);
        let prof = taste::compute_taste_profile(&tracks, t)?;
        let mutes = t.list_scout_mutes()?;
        let prev: std::collections::HashSet<String> = t
            .list_scout_items()?
            .into_iter()
            .map(|i| i.item_id)
            .collect();
        let mut ma = std::collections::HashSet::new();
        let mut ml = std::collections::HashSet::new();
        for m in mutes {
            if m.kind == "label" {
                ml.insert(m.name_norm);
            } else {
                ma.insert(m.name_norm);
            }
        }
        for a in &prof.avoided_artists {
            ma.insert(scout::norm_entity(a));
        }
        Ok((prof, ma, ml, prev))
    })?;

    let owned_releases = scout::owned_release_map(&tracks).into_keys().collect();
    let owned_artists = scout::owned_artist_set(&tracks);

    // 2. Run external discovery lock-free.
    let res = scout::run_scout_refresh(
        Some(&app),
        ScoutRefreshInput {
            profile,
            owned_releases,
            owned_artists,
            muted_artists,
            muted_labels,
            prev_item_ids,
            prev_seeds,
            chaos: chaos.unwrap_or(0.5),
            reroll: reroll.unwrap_or(false),
        },
    )
    .await?;

    if let Ok(mut g) = state.last_scout_seeds.lock() {
        *g = res.used_seeds.into_iter().collect();
    }

    // 3. Replace active view in one brief transaction (preserves dismissed_at rows & wantlist).
    state.with_telemetry(|t| {
        if !res.items.is_empty() {
            t.replace_scout_items(&res.items)?;
        }
        let _ = scout::reconcile_wantlist(t, &tracks);
        Ok(ScoutSnapshot {
            items: t.list_scout_items()?,
            wantlist: t.list_wantlist()?,
            mutes: t.list_scout_mutes()?,
            last_fetched_at: t.last_scout_fetch_at()?,
            refreshing: false,
        })
    })
}

#[tauri::command]
pub async fn scout_rabbit_hole(
    app: AppHandle,
    state: State<'_, AppState>,
    artist: String,
    title: String,
    label: Option<String>,
    seed_reason: Option<String>,
    chaos: Option<f64>,
) -> R<ScoutSnapshot> {
    if state
        .scout_busy
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return scout_snapshot(state);
    }

    struct BusyGuard<'a>(&'a AtomicBool);
    impl Drop for BusyGuard<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    let _guard = BusyGuard(&state.scout_busy);

    let tracks = state.with_catalog(|c| c.tracks()).unwrap_or_default();
    let (muted_artists, muted_labels, prev_item_ids) = state.with_telemetry(|t| {
        let mutes = t.list_scout_mutes()?;
        let prev: std::collections::HashSet<String> = t
            .list_scout_items()?
            .into_iter()
            .map(|i| i.item_id)
            .collect();
        let mut ma = std::collections::HashSet::new();
        let mut ml = std::collections::HashSet::new();
        for m in mutes {
            if m.kind == "label" {
                ml.insert(m.name_norm);
            } else {
                ma.insert(m.name_norm);
            }
        }
        Ok((ma, ml, prev))
    })?;

    let owned_releases = scout::owned_release_map(&tracks).into_keys().collect();
    let owned_artists = scout::owned_artist_set(&tracks);

    let items = scout::run_rabbit_hole(
        Some(&app),
        RabbitHoleInput {
            artist,
            _title: title,
            label,
            seed_reason,
            owned_releases,
            owned_artists,
            muted_artists,
            muted_labels,
            prev_item_ids,
            chaos: chaos.unwrap_or(0.5),
        },
    )
    .await?;

    state.with_telemetry(|t| {
        if !items.is_empty() {
            t.replace_scout_items(&items)?;
        }
        let _ = scout::reconcile_wantlist(t, &tracks);
        Ok(ScoutSnapshot {
            items: t.list_scout_items()?,
            wantlist: t.list_wantlist()?,
            mutes: t.list_scout_mutes()?,
            last_fetched_at: t.last_scout_fetch_at()?,
            refreshing: false,
        })
    })
}

#[tauri::command]
pub async fn scout_play_preview(
    state: State<'_, AppState>,
    item_id: String,
    artist: String,
    title: String,
    existing_preview_url: Option<String>,
) -> R<PreviewResolved> {
    let (mut preview_url, mut resolved_cover) =
        scout::resolve_preview_url(&artist, &title, existing_preview_url.as_deref()).await?;

    let (local_path, track_id) = match scout::download_preview_to_cache(&preview_url).await {
        Ok(v) => v,
        Err(_) if existing_preview_url.is_some() => {
            // Cached signed streamUrl (e.g. Bandcamp) expired — fall back to fresh Deezer/iTunes lookup.
            let fresh = scout::resolve_preview_url(&artist, &title, None).await?;
            preview_url = fresh.0;
            resolved_cover = fresh.1;
            scout::download_preview_to_cache(&preview_url).await?
        }
        Err(e) => return Err(e),
    };

    let _ = state.with_telemetry(|t| {
        t.update_scout_preview_url(&item_id, &preview_url, resolved_cover.as_deref())
    });
    let path_str = local_path.to_string_lossy().to_string();
    let playable = PlayableTrack {
        id: track_id.clone(),
        path: path_str.clone(),
        title: title.clone(),
        artist: artist.clone(),
        album: "Release Scout Preview".into(),
        cue_start: None,
        cue_end: None,
        rg_gain_db: None,
        rg_peak: None,
        catalog_bit_depth: None,
        omakase_session: None,
        listen_mode: Some("scout_preview".into()),
    };
    state.engine.send(EngineCmd::Load {
        track: playable,
        autoplay: true,
    })?;
    Ok(PreviewResolved {
        local_path: path_str,
        track_id,
        preview_url,
        cover_url: resolved_cover,
    })
}

#[tauri::command]
pub fn scout_dismiss_item(state: State<AppState>, item_id: String) -> R<()> {
    state.with_telemetry(|t| t.dismiss_scout_item(&item_id))
}

#[tauri::command]
pub fn scout_mute_entity(state: State<AppState>, kind: String, name: String) -> R<ScoutSnapshot> {
    let norm = scout::norm_entity(&name);
    if norm.is_empty() {
        return Err("empty name".into());
    }
    state.with_telemetry(|t| {
        t.mute_scout_entity(&kind, &norm, name.trim())?;
        // Also hide existing cached scout_items matching the muted entity.
        for it in t.list_scout_items()? {
            let hit = if kind == "label" {
                it.label.as_deref().is_some_and(|l| scout::norm_entity(l) == norm)
            } else {
                scout::norm_entity(&it.artist) == norm
            };
            if hit {
                let _ = t.dismiss_scout_item(&it.item_id);
            }
        }
        Ok(ScoutSnapshot {
            items: t.list_scout_items()?,
            wantlist: t.list_wantlist()?,
            mutes: t.list_scout_mutes()?,
            last_fetched_at: t.last_scout_fetch_at()?,
            refreshing: state.scout_busy.load(Ordering::Relaxed),
        })
    })
}

#[tauri::command]
pub fn scout_unmute_entity(state: State<AppState>, kind: String, name_norm: String) -> R<Vec<crate::db::telemetry::ScoutMute>> {
    state.with_telemetry(|t| {
        t.unmute_scout_entity(&kind, &name_norm)?;
        t.list_scout_mutes()
    })
}

#[tauri::command]
pub fn scout_wantlist_add(
    state: State<AppState>,
    artist: String,
    title: String,
    label: Option<String>,
    release_date: Option<String>,
    cover_url: Option<String>,
    external_url: Option<String>,
    source: Option<String>,
) -> R<Vec<WantlistItem>> {
    let a = artist.trim().to_string();
    let ti = title.trim().to_string();
    if a.is_empty() || ti.is_empty() {
        return Err("artist and title required".into());
    }
    let want = WantlistItem {
        want_id: scout::make_want_id(&a, &ti),
        artist: a,
        title: ti,
        label,
        release_date,
        cover_url: cover_url.as_deref().and_then(scout::validate_external_url),
        external_url: external_url.as_deref().and_then(scout::validate_external_url),
        source: source.unwrap_or_else(|| "scout".into()),
        status: "wanted".into(),
        matched_release_id: None,
        added_at: chrono::Utc::now().to_rfc3339(),
        acquired_at: None,
    };
    let tracks = state.with_catalog(|c| c.tracks()).unwrap_or_default();
    state.with_telemetry(|t| {
        t.add_to_wantlist(&want)?;
        let _ = scout::reconcile_wantlist(t, &tracks);
        t.list_wantlist()
    })
}

#[tauri::command]
pub fn scout_wantlist_remove(state: State<AppState>, want_id: String) -> R<Vec<WantlistItem>> {
    state.with_telemetry(|t| {
        t.remove_from_wantlist(&want_id)?;
        t.list_wantlist()
    })
}

#[tauri::command]
pub fn open_external_url(url: String) -> R<()> {
    crate::os_shell::open_https_url(&url)
}
