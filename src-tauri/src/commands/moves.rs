//! Move Files to Library: pick/preview/execute/cancel/undo, Incoming folders, recycle bin.

use super::*;

#[tauri::command]
pub async fn pick_move_sources(app: AppHandle, pick_files: Option<bool>) -> R<Vec<String>> {
    use tauri_plugin_dialog::DialogExt;
    let files_mode = pick_files.unwrap_or(false);
    let picked = tokio::task::spawn_blocking(move || {
        if files_mode {
            app.dialog()
                .file()
                .add_filter(
                    "Audio files",
                    &["flac", "fla", "mp3", "m4a", "aac", "ogg", "opus", "wav", "aiff", "wv", "ape"],
                )
                .blocking_pick_files()
                .unwrap_or_default()
        } else {
            app.dialog()
                .file()
                .blocking_pick_folders()
                .unwrap_or_default()
        }
    })
    .await
    .map_err(|e| format!("source dialog failed: {e}"))?;
    Ok(picked
        .into_iter()
        .filter_map(|fp| fp.into_path().ok())
        .map(|p| crate::paths::display_path(&p.to_string_lossy()))
        .collect())
}

fn resolve_approved_ingest_root(requested: &str) -> R<String> {
    let cfg = crate::config::get();
    if !cfg.move_to_library_enabled {
        return Err("Move Files is disabled in Settings".into());
    }
    let configured = cfg
        .ingest_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "Configure a dedicated writable Ingestion Folder in Settings (separate from read-only archives) before moving files".to_string()
        })?;
    crate::paths::validate_ingest_root(configured)?;
    let req_trimmed = requested.trim();
    if !req_trimmed.is_empty() && !crate::paths::is_inside_root(req_trimmed, configured) {
        return Err(format!(
            "Destination ({req_trimmed}) must stay inside configured ingestion folder ({configured})"
        ));
    }
    Ok(if req_trimmed.is_empty() {
        configured.to_string()
    } else {
        crate::paths::validate_ingest_root(req_trimmed)?;
        req_trimmed.to_string()
    })
}

#[tauri::command]
pub async fn preview_move_to_library(
    state: State<'_, AppState>,
    sources: Vec<String>,
    destination_root: String,
    template: String,
) -> R<MovePreviewResult> {
    let approved_root = resolve_approved_ingest_root(&destination_root)?;
    let catalog_entries: Option<Vec<file_ops::CatalogTrackEntry>> = state
        .with_catalog(|cat| {
            let tracks = cat.tracks()?;
            Ok(tracks
                .into_iter()
                .map(|t| file_ops::CatalogTrackEntry {
                    path: t.path,
                    artist: t.artist,
                    album_artist: t.album_artist,
                    album: t.album,
                    title: t.title,
                    codec: t.codec,
                    duration_ms: t.duration_ms,
                })
                .collect())
        })
        .ok();
    let incoming_roots = crate::config::get().incoming_folders;
    tokio::task::spawn_blocking(move || {
        let index = catalog_entries.map(file_ops::CatalogDuplicateIndex::from_entries);
        file_ops::preview_move_with_catalog(
            &sources,
            &approved_root,
            &template,
            index.as_ref(),
            &incoming_roots,
        )
    })
    .await
    .map_err(|e| format!("preview join failed: {e}"))?
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct MoveExecuteResponse {
    #[serde(flatten)]
    pub result: MoveExecuteResult,
    pub moved_tracks: Vec<Track>,
    pub relinked_playlist_entries: usize,
}

struct ActiveMoveGuard<'a> {
    slot: &'a Mutex<Option<(String, Arc<AtomicBool>)>>,
    op_id: String,
}

impl Drop for ActiveMoveGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.slot.lock() {
            if guard.as_ref().is_some_and(|(id, _)| id == &self.op_id) {
                *guard = None;
            }
        }
    }
}

#[tauri::command]
pub fn cancel_move_to_library(
    state: State<'_, AppState>,
    operation_id: Option<String>,
) -> R<bool> {
    let guard = state
        .active_move
        .lock()
        .map_err(|_| "active move lock poisoned".to_string())?;
    let Some((active_id, flag)) = guard.as_ref() else {
        return Ok(false);
    };
    if let Some(req_id) = operation_id.as_deref() {
        if !req_id.is_empty() && req_id != active_id {
            return Ok(false);
        }
    }
    flag.store(true, Ordering::SeqCst);
    Ok(true)
}

#[tauri::command]
pub async fn execute_move_to_library(
    app: AppHandle,
    state: State<'_, AppState>,
    sources: Vec<String>,
    destination_root: String,
    template: String,
    approved_pairs: Option<Vec<file_ops::ApprovedMovePair>>,
) -> R<MoveExecuteResponse> {
    let approved_root = resolve_approved_ingest_root(&destination_root)?;
    let op_id = uuid::Uuid::new_v4().to_string();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .active_move
            .lock()
            .map_err(|_| "active move lock poisoned".to_string())?;
        if active.is_some() {
            return Err("A move operation is already in progress".into());
        }
        *active = Some((op_id.clone(), cancel_flag.clone()));
    }
    let _active_guard = ActiveMoveGuard {
        slot: &state.active_move,
        op_id: op_id.clone(),
    };

    let tpl_save = template.clone();
    let app_emit = app.clone();
    let op_id_for_worker = op_id.clone();
    let cancel_for_worker = cancel_flag.clone();
    let incoming_roots = crate::config::get().incoming_folders;
    let move_res = tokio::task::spawn_blocking(move || {
        let pairs = match approved_pairs {
            Some(p) => p,
            None => {
                let preview = file_ops::preview_move_with_catalog(
                    &sources,
                    &approved_root,
                    &template,
                    None,
                    &incoming_roots,
                )?;
                preview
                    .items
                    .into_iter()
                    .filter(|it| it.status == "ready")
                    .map(|it| file_ops::ApprovedMovePair {
                        source: it.source,
                        destination: it.destination,
                        is_companion: it.is_companion,
                        expected_size_bytes: Some(it.size_bytes),
                    })
                    .collect()
            }
        };
        file_ops::execute_approved_move_with_progress(
            &pairs,
            &approved_root,
            op_id_for_worker,
            Some(cancel_for_worker.as_ref()),
            |prog| {
                app_emit.emit_event(crate::ipc_events::MOVE_PROGRESS, &prog);
            },
        )
    })
    .await
    .map_err(|e| format!("move join failed: {e}"))?;
    let res = match move_res {
        Ok(r) => r,
        Err(e) => {
            app.emit_event(
                crate::ipc_events::MOVE_PROGRESS,
                &file_ops::MoveProgress {
                    phase: "error".into(),
                    operation_id: Some(op_id),
                    current: 0,
                    total: 0,
                    moved: 0,
                    skipped: 0,
                    failed: 0,
                    bytes_done: 0,
                    bytes_total: 0,
                    current_file: None,
                    message: e.clone(),
                },
            );
            return Err(e);
        }
    };

    // Persist the user's preferred move template.
    let mut cfg = crate::config::get();
    if !tpl_save.trim().is_empty() && cfg.move_template != tpl_save.trim() {
        cfg.move_template = tpl_save.trim().to_string();
        let _ = crate::config::save(cfg.clone());
    }

    // Build instant playable Track entries for ALL published audio files (both fully
    // moved pairs and SourceLocked pairs whose verified destination copy was published).
    let mut moved_tracks = Vec::new();
    let mut relink_pairs: Vec<(String, String)> = Vec::new();
    for pair in res.moved_pairs.iter().chain(res.locked_sources.iter()) {
        relink_pairs.push((pair.from.clone(), pair.to.clone()));
        let p = std::path::Path::new(&pair.to);
        let is_audio = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                let low = e.to_ascii_lowercase();
                shell_menu::CONTEXT_AUDIO_EXTS.iter().any(|x| *x == low)
            })
            .unwrap_or(false);
        if is_audio {
            let t = build_external_track(&pair.to);
            if let Ok(mut map) = state.external_tracks.lock() {
                map.insert(t.id.clone(), t.clone());
            }
            moved_tracks.push(t);
        }
    }

    // Safely relink any stored playlist locators pointing at moved source files so
    // playlists stay alive and auto-promote once music-core finishes incremental sync.
    let relinked_playlist_entries = if !relink_pairs.is_empty() {
        state
            .with_telemetry_mut(|tel| playlists::relink_moved_locators(tel, &relink_pairs))
            .unwrap_or(0)
    } else {
        0
    };
    if relinked_playlist_entries > 0 {
        app.emit_event(crate::ipc_events::PLAYLISTS_UPDATED, &relinked_playlist_entries);
    }

    // Trigger incremental sync / library rescan whenever ANY file was published to the
    // destination (including SourceLocked entries whose copy was published safely).
    let any_published = res.moved > 0 || !res.locked_sources.is_empty();
    if any_published {
        if cfg.mode == crate::config::CatalogMode::ExternalCore {
            let core = state.core.clone();
            tauri::async_runtime::spawn(async move {
                let _ = core.sync_incremental().await;
            });
        } else {
            spawn_standalone_rescan(app.clone());
        }
    }
    Ok(MoveExecuteResponse {
        result: res,
        moved_tracks,
        relinked_playlist_entries,
    })
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct IncomingScanResult {
    pub folders: Vec<String>,
    pub tracks: Vec<Track>,
    pub album_count: usize,
}

#[tauri::command]
pub async fn scan_incoming_folders(state: State<'_, AppState>) -> R<IncomingScanResult> {
    let folders = crate::config::get().incoming_folders;
    if folders.is_empty() {
        return Ok(IncomingScanResult {
            folders,
            tracks: Vec::new(),
            album_count: 0,
        });
    }

    let folders_clone = folders.clone();
    let scanned = tokio::task::spawn_blocking(move || {
        let mut found_paths: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for root_raw in &folders_clone {
            let trimmed = root_raw.trim();
            if trimmed.is_empty() || crate::paths::is_read_only_root(trimmed) {
                continue;
            }
            let root_unc = crate::paths::to_unc_path(trimmed);
            if !root_unc.is_dir() {
                continue;
            }
            for entry in walkdir::WalkDir::new(&root_unc)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    let name = e.file_name().to_string_lossy();
                    !(e.depth() > 0 && name.starts_with('.'))
                })
                .filter_map(|e| e.ok())
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                let p = entry.path();
                let is_audio = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| {
                        let low = e.to_ascii_lowercase();
                        shell_menu::CONTEXT_AUDIO_EXTS.iter().any(|x| *x == low)
                    })
                    .unwrap_or(false);
                if !is_audio {
                    continue;
                }
                let disp = crate::paths::display_path(&p.to_string_lossy());
                if crate::paths::is_read_only_root(&disp) {
                    continue;
                }
                let key = crate::paths::compare_key(&disp);
                if seen.insert(key) {
                    found_paths.push(disp);
                }
            }
        }
        found_paths.sort_by(|a, b| shell_menu::natural_cmp(a, b));

        let mut tracks: Vec<Track> = Vec::with_capacity(found_paths.len());
        let mut album_dirs: std::collections::HashSet<String> = std::collections::HashSet::new();
        for p in found_paths {
            if let Some(parent) = std::path::Path::new(&p).parent() {
                album_dirs.insert(crate::paths::compare_key(&parent.to_string_lossy()));
            }
            tracks.push(build_external_track(&p));
        }
        (tracks, album_dirs.len())
    })
    .await
    .map_err(|e| format!("incoming scan join failed: {e}"))?;

    let (tracks, album_count) = scanned;
    if let Ok(mut map) = state.external_tracks.lock() {
        for t in &tracks {
            map.insert(t.id.clone(), t.clone());
        }
    }

    Ok(IncomingScanResult {
        folders,
        tracks,
        album_count,
    })
}

#[tauri::command]
pub fn set_incoming_folders(folders: Vec<String>) -> R<Vec<String>> {
    let mut cleaned: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in folders {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let disp = crate::paths::display_path(trimmed);
        if crate::paths::is_read_only_root(&disp) {
            return Err(format!(
                "Incoming folder cannot be inside your read-only music archive ({disp})"
            ));
        }
        crate::paths::validate_incoming_folder(&disp, &crate::config::get().library_folders)?;
        let key = crate::paths::compare_key(&disp);
        if seen.insert(key) {
            cleaned.push(disp);
        }
    }
    let mut cfg = crate::config::get();
    cfg.incoming_folders = cleaned.clone();
    crate::config::save(cfg)?;
    Ok(cleaned)
}

#[tauri::command]
pub async fn move_to_recycle_bin(
    state: State<'_, AppState>,
    paths_to_trash: Vec<String>,
) -> R<crate::os_shell::RecycleBinResult> {
    if paths_to_trash.is_empty() {
        return Ok(crate::os_shell::RecycleBinResult {
            trashed: Vec::new(),
            skipped: Vec::new(),
            errors: Vec::new(),
        });
    }

    // Release active playback file handle if the currently playing track is being recycled
    // so Windows does not fail with SHARING_VIOLATION.
    let target_keys: std::collections::HashSet<String> = paths_to_trash
        .iter()
        .map(|p| crate::paths::compare_key(p))
        .collect();
    if let Some(cur_id) = state.engine.status().track_id {
        let cur_path = state
            .external_tracks
            .lock()
            .ok()
            .and_then(|m| m.get(&cur_id).map(|t| t.path.clone()))
            .or_else(|| state.with_catalog(|c| c.track(&cur_id)).ok().flatten().map(|t| t.path));
        if let Some(p) = cur_path {
            if target_keys.contains(&crate::paths::compare_key(&p)) {
                let _ = state.engine.send(EngineCmd::Stop);
            }
        }
    }

    // Only a standalone catalog file (same compare_key as its catalog path) may bypass the
    // normal archive write guard. Keys, not raw strings, so `D:/…` or `\\?\D:\…` spellings match.
    let mut catalog_paths = std::collections::HashSet::new();
    for path in &paths_to_trash {
        if let Some(id) = lookup_catalog_id_by_path(&state, path) {
            if let Some(track) = state.with_catalog(|c| c.track(&id))? {
                if track.cue_start_sample.is_none() && crate::paths::compare_key(&track.path) == crate::paths::compare_key(path) {
                    catalog_paths.insert(crate::paths::compare_key(&track.path));
                }
            }
        }
    }
    let res = tokio::task::spawn_blocking(move || crate::os_shell::move_to_recycle_bin(&paths_to_trash, &catalog_paths))
        .await
        .map_err(|e| format!("recycle join failed: {e}"))??;

    if !res.trashed.is_empty() {
        let trashed_keys: std::collections::HashSet<String> = res
            .trashed
            .iter()
            .map(|p| crate::paths::compare_key(p))
            .collect();
        if let Ok(mut map) = state.external_tracks.lock() {
            map.retain(|_, t| !trashed_keys.contains(&crate::paths::compare_key(&t.path)));
        }
    }

    Ok(res)
}

pub(super) fn relink_restored_playlists(tel: &mut Telemetry, undo: &MoveExecuteResult) -> R<usize> {
    // Undo reports pairs in restore direction and excludes files it did not fully restore.
    let pairs = undo.moved_pairs.iter()
        .map(|pair| (pair.from.clone(), pair.to.clone()))
        .collect::<Vec<_>>();
    playlists::relink_moved_locators(tel, &pairs)
}

#[tauri::command]
pub async fn undo_move_to_library(
    app: AppHandle,
    state: State<'_, AppState>,
    operation_id: String,
) -> R<MoveExecuteResult> {
    let cfg = crate::config::get();
    if !cfg.move_to_library_enabled {
        return Err("Move Files is disabled in Settings".into());
    }
    let app_emit = app.clone();
    let op_for_worker = operation_id.clone();
    let undo_res = tokio::task::spawn_blocking(move || {
        file_ops::undo_move_by_id_with_progress(&op_for_worker, |prog| {
            app_emit.emit_event(crate::ipc_events::MOVE_PROGRESS, &prog);
        })
    })
    .await
    .map_err(|e| format!("undo join failed: {e}"))?;
    if let Err(ref e) = undo_res {
        app.emit_event(
            crate::ipc_events::MOVE_PROGRESS,
            &file_ops::MoveProgress {
                phase: "error".into(),
                operation_id: Some(operation_id),
                current: 0,
                total: 0,
                moved: 0,
                skipped: 0,
                failed: 0,
                bytes_done: 0,
                bytes_total: 0,
                current_file: None,
                message: e.clone(),
            },
        );
    }
    let mut result = undo_res?;
    if !result.moved_pairs.is_empty() {
        // Files left the library again: refresh the catalog (Standalone) or ask music-core to.
        if cfg.mode == crate::config::CatalogMode::ExternalCore {
            let core = state.core.clone();
            tauri::async_runtime::spawn(async move {
                let _ = core.sync_incremental().await;
            });
        } else {
            spawn_standalone_rescan(app.clone());
        }
        match state.with_telemetry_mut(|tel| relink_restored_playlists(tel, &result)) {
            Ok(count) if count > 0 => {
                app.emit_event(crate::ipc_events::PLAYLISTS_UPDATED, &count);
            }
            Ok(_) => {}
            Err(e) => result.errors.push(format!("Files restored, but playlist links could not be updated: {e}")),
        }
    }
    Ok(result)
}
