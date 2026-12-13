//! Library catalog, playlists, reveal-in-folder, track properties, covers/UMAP/waveforms, diagnostics.

use super::*;

#[tauri::command]
pub async fn list_tracks(app: AppHandle) -> R<Vec<Track>> {
    let app_bg = app.clone();
    let tracks = tauri::async_runtime::spawn_blocking(move || {
        app.state::<AppState>().load_merged_tracks()
    })
    .await
    .map_err(|e| format!("list_tracks task failed: {e}"))??;

    // Build `LibraryProjection` + `SmartCrateIndex` off the critical path so the WebView
    // receives the track list immediately instead of waiting for bitmap/index construction.
    let tracks_for_proj = tracks.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app_bg.state::<AppState>();
        if let Ok(mut proj) = state.projection.lock() {
            proj.load_tracks(tracks_for_proj);
        };
    });
    Ok(tracks)
}

#[tauri::command]
pub async fn query_library_projection(app: AppHandle, query: ProjectionQuery) -> R<ProjectionMeta> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        state.ensure_projection_loaded()?;
        let mut proj = state
            .projection
            .lock()
            .map_err(|_| "projection lock poisoned".to_string())?;
        Ok(proj.query(query))
    })
    .await
    .map_err(|e| format!("query_library_projection task failed: {e}"))?
}

#[tauri::command]
pub fn fetch_track_window_bin(state: State<'_, AppState>, offset: u32, limit: u32) -> R<Response> {
    state.ensure_projection_loaded()?;
    let proj = state
        .projection
        .lock()
        .map_err(|_| "projection lock poisoned".to_string())?;
    Ok(Response::new(proj.encode_window_bin(offset, limit)))
}

#[tauri::command]
pub fn bulk_select_dense_bin(state: State<'_, AppState>, request: tauri::ipc::Request<'_>) -> R<BulkSelectionSummary> {
    let bytes = match request.body() {
        tauri::ipc::InvokeBody::Raw(b) => b.as_slice(),
        tauri::ipc::InvokeBody::Json(_) => {
            return Err("bulk_select_dense_bin requires a raw binary u32 ArrayBuffer body".to_string());
        }
    };
    let dense_ids = projection::decode_packed_dense_ids(bytes)?;
    state.ensure_projection_loaded()?;
    let proj = state
        .projection
        .lock()
        .map_err(|_| "projection lock poisoned".to_string())?;
    Ok(proj.summarize_dense_selection(&dense_ids))
}

#[tauri::command]
pub fn list_scenes(state: State<'_, AppState>) -> R<Vec<Value>> {
    state.with_catalog(|c| c.scenes())
}

#[tauri::command]
pub async fn list_playlists(app: AppHandle) -> R<Vec<PlaylistSummary>> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let index = state.cached_path_index().unwrap_or_default();
        let sources = playlists::discover_sources()?;
        state.with_telemetry_mut(|t| playlists::list_playlists(t, &sources, &index))
    })
    .await
    .map_err(|e| format!("list_playlists task failed: {e}"))?
}

#[tauri::command]
pub fn get_playlist(state: State<'_, AppState>, id: String) -> R<PlaylistDetail> {
    let index = state.cached_path_index().unwrap_or_default();
    let sources = playlists::discover_sources()?;
    let mut resolve_ext = |loc: &str| state.resolve_external_locator(loc);
    state.with_telemetry_mut(|t| playlists::get_playlist(t, &id, &sources, &index, &mut resolve_ext))
}

#[tauri::command]
pub fn create_playlist(state: State<'_, AppState>, name: String) -> R<PlaylistSummary> {
    state.with_telemetry_mut(|t| playlists::create_playlist(t, &name))
}

#[tauri::command]
pub fn mutate_playlist(
    state: State<'_, AppState>,
    id: String,
    expected_revision: i64,
    request_id: String,
    op: PlaylistMutationOp,
) -> R<PlaylistMutationResult> {
    let index = state.cached_path_index().unwrap_or_default();
    let sources = playlists::discover_sources()?;
    let mut resolve_ext = |loc: &str| state.resolve_external_locator(loc);
    state.with_telemetry_mut(|t| {
        playlists::mutate_playlist(
            t,
            &id,
            expected_revision,
            &request_id,
            op,
            &sources,
            &index,
            &mut resolve_ext,
        )
    })
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct RevealResult {
    pub revealed: usize,
    pub errors: Vec<String>,
}

#[tauri::command]
pub fn reveal_in_file_manager(paths: Vec<String>) -> R<RevealResult> {
    let mut seen = std::collections::HashSet::new();
    let mut revealed = 0usize;
    let mut errors = Vec::new();
    for raw in paths {
        let stripped = raw.trim().strip_prefix("file://").unwrap_or(raw.trim());
        if stripped.is_empty() {
            continue;
        }
        let display = crate::paths::display_path(stripped);
        let key = crate::paths::compare_key(&display);
        if !seen.insert(key) {
            continue;
        }
        let unc = crate::paths::to_unc_path(&display);
        match crate::os_shell::reveal_in_file_manager(&unc) {
            Ok(()) => revealed += 1,
            Err(e) => errors.push(format!("{display}: {e}")),
        }
    }
    Ok(RevealResult { revealed, errors })
}

#[derive(Debug, Clone, serde::Deserialize, ts_rs::TS)]
pub struct InspectTrackInput {
    #[ts(optional = nullable)]
    pub track_id: Option<String>,
    #[ts(optional = nullable)]
    pub locator: Option<String>,
    #[ts(optional = nullable)]
    pub cue_locator: Option<String>,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct InspectedTrackProperties {
    pub track_id: Option<String>,
    pub display_path: String,
    pub exists: bool,
    pub resolution: String,
    pub file_size_bytes: Option<u64>,
    pub modified_at: Option<String>,
    pub codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u8>,
    pub channels: Option<u8>,
    pub bitrate_kbps: Option<u32>,
    pub duration_ms: Option<u64>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub comment: Option<String>,
    pub cue_locator: Option<String>,
    pub cue_start_sample: Option<i64>,
    pub cue_end_sample: Option<i64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct TrackPropertiesSummary {
    pub total_entries: usize,
    pub unique_files: usize,
    pub existing_files: usize,
    pub missing_files: usize,
    pub total_size_bytes: u64,
    pub total_duration_ms: u64,
    pub unique_folders: usize,
    pub codecs: std::collections::HashMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct TrackPropertiesReport {
    pub items: Vec<InspectedTrackProperties>,
    pub summary: TrackPropertiesSummary,
}

#[tauri::command]
pub async fn inspect_track_properties(
    state: State<'_, AppState>,
    items: Vec<InspectTrackInput>,
) -> R<TrackPropertiesReport> {
    // Snapshot catalog/external metadata before spawning blocking filesystem/tag probe.
    let mut resolved_inputs: Vec<(InspectTrackInput, Option<Track>, String)> = Vec::with_capacity(items.len());
    for input in items {
        let track = input.track_id.as_deref().and_then(|id| lookup(&state, id).ok());
        let resolution = match (&input.track_id, &track) {
            (Some(id), Some(_)) if id.starts_with("ext:") => "external".to_string(),
            (Some(_), Some(_)) => "catalog".to_string(),
            _ => "missing".to_string(),
        };
        resolved_inputs.push((input, track, resolution));
    }

    tokio::task::spawn_blocking(move || {
        use lofty::file::{AudioFile, TaggedFileExt};
        use lofty::probe::Probe;
        use lofty::tag::{Accessor, ItemKey};

        let mut out = Vec::with_capacity(resolved_inputs.len());
        let mut unique_files: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut unique_folders: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut codecs: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut existing_files = 0usize;
        let mut missing_files = 0usize;
        let mut total_size_bytes = 0u64;
        let mut total_duration_ms = 0u64;

        // Cache per-file filesystem/lofty probe results so multiple CUE splits don't re-probe the same file.
        struct FileProbe {
            exists: bool,
            size: Option<u64>,
            modified_at: Option<String>,
            codec: Option<String>,
            sample_rate: Option<u32>,
            bit_depth: Option<u8>,
            channels: Option<u8>,
            bitrate_kbps: Option<u32>,
            duration_ms: Option<u64>,
            title: Option<String>,
            artist: Option<String>,
            album: Option<String>,
            album_artist: Option<String>,
            track_no: Option<u32>,
            disc_no: Option<u32>,
            year: Option<u32>,
            genre: Option<String>,
            comment: Option<String>,
            error: Option<String>,
        }
        let mut probe_cache: std::collections::HashMap<String, FileProbe> = std::collections::HashMap::new();

        for (input, cat_track, resolution) in resolved_inputs {
            let raw_path = cat_track
                .as_ref()
                .map(|t| t.path.clone())
                .or(input.locator.clone())
                .unwrap_or_default();
            let stripped = raw_path.trim().strip_prefix("file://").unwrap_or(raw_path.trim());
            let display_path = crate::paths::display_path(stripped);
            let norm = crate::paths::compare_key(&display_path);
            let is_new_file = !norm.is_empty() && unique_files.insert(norm.clone());

            let probe = probe_cache.entry(norm.clone()).or_insert_with(|| {
                if display_path.is_empty() {
                    return FileProbe {
                        exists: false,
                        size: None,
                        modified_at: None,
                        codec: None,
                        sample_rate: None,
                        bit_depth: None,
                        channels: None,
                        bitrate_kbps: None,
                        duration_ms: None,
                        title: None,
                        artist: None,
                        album: None,
                        album_artist: None,
                        track_no: None,
                        disc_no: None,
                        year: None,
                        genre: None,
                        comment: None,
                        error: Some("No file path".to_string()),
                    };
                }
                let unc = crate::paths::to_unc_path(&display_path);
                let meta = match std::fs::metadata(&unc) {
                    Ok(m) => m,
                    Err(e) => {
                        return FileProbe {
                            exists: false,
                            size: None,
                            modified_at: None,
                            codec: None,
                            sample_rate: None,
                            bit_depth: None,
                            channels: None,
                            bitrate_kbps: None,
                            duration_ms: None,
                            title: None,
                            artist: None,
                            album: None,
                            album_artist: None,
                            track_no: None,
                            disc_no: None,
                            year: None,
                            genre: None,
                            comment: None,
                            error: Some(e.to_string()),
                        };
                    }
                };
                let size = Some(meta.len());
                let modified_at = meta
                    .modified()
                    .ok()
                    .map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339());
                let ext_codec = unc
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_uppercase());

                match Probe::open(&unc).and_then(|p| p.read()) {
                    Ok(tagged) => {
                        let props = tagged.properties();
                        let dur = props.duration().as_millis() as u64;
                        let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
                        FileProbe {
                            exists: true,
                            size,
                            modified_at,
                            codec: ext_codec,
                            sample_rate: props.sample_rate(),
                            bit_depth: props.bit_depth(),
                            channels: props.channels(),
                            bitrate_kbps: props.audio_bitrate(),
                            duration_ms: if dur > 0 { Some(dur) } else { None },
                            title: tag.and_then(|t| t.title().map(|s| s.into_owned())).filter(|s| !s.is_empty()),
                            artist: tag.and_then(|t| t.artist().map(|s| s.into_owned())).filter(|s| !s.is_empty()),
                            album: tag.and_then(|t| t.album().map(|s| s.into_owned())).filter(|s| !s.is_empty()),
                            album_artist: tag
                                .and_then(|t| t.get_string(&ItemKey::AlbumArtist).map(|s| s.to_string()))
                                .filter(|s| !s.is_empty()),
                            track_no: tag.and_then(|t| t.track()),
                            disc_no: tag.and_then(|t| t.disk()),
                            year: tag.and_then(|t| t.year()),
                            genre: tag.and_then(|t| t.genre().map(|s| s.into_owned())).filter(|s| !s.is_empty()),
                            comment: tag.and_then(|t| t.comment().map(|s| s.into_owned())).filter(|s| !s.is_empty()),
                            error: None,
                        }
                    }
                    Err(e) => FileProbe {
                        exists: true,
                        size,
                        modified_at,
                        codec: ext_codec,
                        sample_rate: None,
                        bit_depth: None,
                        channels: None,
                        bitrate_kbps: None,
                        duration_ms: None,
                        title: None,
                        artist: None,
                        album: None,
                        album_artist: None,
                        track_no: None,
                        disc_no: None,
                        year: None,
                        genre: None,
                        comment: None,
                        error: Some(format!("Tag probe unavailable: {e}")),
                    },
                }
            });

            if is_new_file {
                if probe.exists {
                    existing_files += 1;
                    total_size_bytes = total_size_bytes.saturating_add(probe.size.unwrap_or(0));
                } else {
                    missing_files += 1;
                }
                if let Some(parent) = std::path::Path::new(&display_path).parent() {
                    let pstr = crate::paths::compare_key(&parent.to_string_lossy());
                    if !pstr.is_empty() {
                        unique_folders.insert(pstr);
                    }
                }
            }

            let codec = cat_track
                .as_ref()
                .and_then(|t| t.codec.clone())
                .or_else(|| probe.codec.clone());
            if let Some(ref c) = codec {
                *codecs.entry(c.to_ascii_uppercase()).or_insert(0) += 1;
            }
            let duration_ms = cat_track
                .as_ref()
                .and_then(|t| t.duration_ms.filter(|&d| d > 0).map(|d| d as u64))
                .or(probe.duration_ms);
            total_duration_ms = total_duration_ms.saturating_add(duration_ms.unwrap_or(0));

            out.push(InspectedTrackProperties {
                track_id: input.track_id.or_else(|| cat_track.as_ref().map(|t| t.id.clone())),
                display_path,
                exists: probe.exists,
                resolution,
                file_size_bytes: probe.size,
                modified_at: probe.modified_at.clone(),
                codec,
                sample_rate: cat_track
                    .as_ref()
                    .and_then(|t| t.sample_rate.map(|v| v as u32))
                    .or(probe.sample_rate),
                bit_depth: cat_track
                    .as_ref()
                    .and_then(|t| t.bit_depth.map(|v| v as u8))
                    .or(probe.bit_depth),
                channels: cat_track
                    .as_ref()
                    .and_then(|t| t.channels.map(|v| v as u8))
                    .or(probe.channels),
                bitrate_kbps: probe.bitrate_kbps,
                duration_ms,
                title: cat_track
                    .as_ref()
                    .map(|t| t.title.clone())
                    .filter(|s| !s.is_empty())
                    .or_else(|| probe.title.clone()),
                artist: cat_track
                    .as_ref()
                    .map(|t| t.artist.clone())
                    .filter(|s| !s.is_empty())
                    .or_else(|| probe.artist.clone()),
                album: cat_track
                    .as_ref()
                    .map(|t| t.album.clone())
                    .filter(|s| !s.is_empty())
                    .or_else(|| probe.album.clone()),
                album_artist: cat_track
                    .as_ref()
                    .and_then(|t| t.album_artist.clone())
                    .or_else(|| probe.album_artist.clone()),
                track_no: cat_track
                    .as_ref()
                    .and_then(|t| t.track_no.filter(|&n| n > 0).map(|n| n as u32))
                    .or(probe.track_no),
                disc_no: probe.disc_no,
                year: cat_track
                    .as_ref()
                    .and_then(|t| t.year.filter(|&y| y > 0).map(|y| y as u32))
                    .or(probe.year),
                genre: cat_track
                    .as_ref()
                    .and_then(|t| t.genre.clone())
                    .or_else(|| probe.genre.clone()),
                comment: probe.comment.clone(),
                cue_locator: input.cue_locator,
                cue_start_sample: cat_track.as_ref().and_then(|t| t.cue_start_sample),
                cue_end_sample: cat_track.as_ref().and_then(|t| t.cue_end_sample),
                error: probe.error.clone(),
            });
        }

        let summary = TrackPropertiesSummary {
            total_entries: out.len(),
            unique_files: unique_files.len(),
            existing_files,
            missing_files,
            total_size_bytes,
            total_duration_ms,
            unique_folders: unique_folders.len(),
            codecs,
        };
        TrackPropertiesReport { items: out, summary }
    })
    .await
    .map_err(|e| format!("inspect task failed: {e}"))
}

#[tauri::command]
pub fn list_recently_played(state: State<'_, AppState>, limit: Option<usize>) -> R<Vec<crate::db::telemetry::RecentPlayItem>> {
    state.with_telemetry(|t| t.recently_played(limit.unwrap_or(250)))
}

#[tauri::command]
pub fn load_cover_atlas(state: State<'_, AppState>, atlas_id: i64, mip: Option<u8>) -> R<Response> {
    Ok(Response::new(state.with_catalog(|c| c.load_cover_atlas(atlas_id, mip))?))
}

#[tauri::command]
pub fn load_umap_points(state: State<'_, AppState>) -> R<Vec<UmapPoint>> {
    state.with_catalog(|c| c.load_umap_points())
}

#[tauri::command]
pub fn load_waveform_peaks(state: State<'_, AppState>, track_id: String) -> R<Response> {
    let existing = state.with_catalog(|c| c.load_waveform_peaks(&track_id))?;
    if !existing.is_empty() {
        return Ok(Response::new(existing));
    }
    // Lazy Tier-1 fallback: compute and cache peaks on first play in Standalone mode.
    if crate::config::get().mode == crate::config::CatalogMode::Standalone {
        if let Ok(t) = lookup(&state, &track_id) {
            let cs = t.cue_start_sample.filter(|v| *v >= 0).map(|v| v as u64);
            let ce = t.cue_end_sample.filter(|v| *v > 0).map(|v| v as u64);
            if let Ok(peaks) = crate::db::indexer::compute_and_cache_waveform(&track_id, &t.path, cs, ce) {
                return Ok(Response::new(peaks));
            }
        }
    }
    Ok(Response::new(existing))
}

#[derive(Serialize, ts_rs::TS)]
pub struct Diagnostics {
    pub anomalies: Vec<Value>,
    pub taste_gaps: Vec<Value>,
    pub engine: EngineStatus,
    pub core: CoreStatus,
    pub catalog: Value,
    pub telemetry: Value,
    pub log: Vec<super::LogEntry>,
}

/// `Diagnostics.catalog`: one shape when the catalog opens, another when it doesn't.
pub(crate) fn catalog_diag<P: Serialize, N: Serialize, T: Serialize>(cat_path: &P, r: R<(N, T)>) -> Value {
    match r {
        Ok((n, tables)) => json!({ "path": cat_path, "mode": "read-only", "tracks": n, "tables": tables }),
        Err(e) => json!({ "path": cat_path, "error": e }),
    }
}

/// `Diagnostics.telemetry`, likewise for the telemetry database.
pub(crate) fn telemetry_diag<P: Serialize, M: Serialize>(tel_path: &P, r: R<M>) -> Value {
    match r {
        Ok(m) => json!({ "path": tel_path, "journal_mode": m, "writer": "music-deck (single writer)" }),
        Err(e) => json!({ "path": tel_path, "error": e }),
    }
}

#[tauri::command]
pub async fn get_diagnostics(app: AppHandle) -> R<Diagnostics> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let cat_path = catalog_db();
        let tel_path = telemetry_db();
        let catalog = catalog_diag(&cat_path, state.with_catalog(|c| Ok((c.track_count()?, c.schema.table_names()))));
        let telemetry = telemetry_diag(&tel_path, state.with_telemetry(|t| Ok(t.journal_mode.clone())));
        Ok(Diagnostics {
            anomalies: state.with_catalog(|c| c.quarantine_anomalies()).unwrap_or_default(),
            taste_gaps: state.with_catalog(|c| c.taste_gaps()).unwrap_or_default(),
            engine: state.engine.status(),
            core: state.core.snapshot(),
            catalog,
            telemetry,
            log: state.log.lock().map(|l| l.clone()).unwrap_or_default(),
        })
    })
    .await
    .map_err(|e| format!("get_diagnostics task failed: {e}"))?
}
