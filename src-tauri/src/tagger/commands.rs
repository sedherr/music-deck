//! Tauri commands for the auto-tagger (search → release → preview → apply → undo) and the
//! Discogs token in the OS credential store.

use std::collections::HashMap;

use serde::Serialize;
use tauri::{AppHandle, State};

use super::matcher::{self, ReleaseCandidate, ReleaseDetail};
use super::targets::TagTargets;
use super::{secret, sources, JournalMeta, TagApplyFile, TagApplyResult, TagPreview, TagUndoCandidate};
use crate::commands::AppState;
use crate::paths;

type R<T> = Result<T, String>;

/// Snapshot of where tag edits may land: catalog originals (raw ↔ canonical), Incoming roots,
/// library roots, canonical roots, and the file the audio engine has open right now.
fn make_targets(state: &AppState) -> R<impl Fn(&str) -> Result<String, String>> {
    let rows = state
        .with_catalog(|cat| cat.tagger_index())
        .map_err(|e| format!("catalog unavailable, tagging is disabled: {e}"))?;
    let cfg = crate::config::get();
    let targets = TagTargets::new(rows, cfg.incoming_folders, paths::library_roots(), paths::canonical_roots());
    let mut busy = Vec::new();
    if let Some(id) = state.engine.status().track_id {
        busy.extend(targets.paths_for_track_id(&id));
        if let Ok(ext) = state.external_tracks.lock() {
            if let Some(t) = ext.get(&id) {
                busy.push(t.path.clone());
            }
        }
    }
    let targets = targets.with_busy(busy);
    Ok(move |path: &str| targets.resolve(path))
}

fn most_common(values: impl Iterator<Item = Option<String>>) -> String {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for v in values.flatten() {
        let t = v.trim().to_string();
        if !t.is_empty() {
            *counts.entry(t).or_default() += 1;
        }
    }
    counts.into_iter().max_by_key(|(k, n)| (*n, std::cmp::Reverse(k.clone()))).map(|(k, _)| k).unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct TagSearchResponse {
    pub artist: String,
    pub album: String,
    pub file_count: usize,
    pub candidates: Vec<ReleaseCandidate>,
    pub discogs_enabled: bool,
    pub errors: Vec<String>,
}

#[tauri::command]
pub async fn tagger_search(
    paths_in: Vec<String>,
    artist: Option<String>,
    album: Option<String>,
) -> R<TagSearchResponse> {
    if paths_in.is_empty() {
        return Err("Select some tracks first".into());
    }
    let for_info = paths_in.clone();
    let locals = tokio::task::spawn_blocking(move || {
        for_info.iter().map(|p| super::read_local_info(p)).collect::<Vec<_>>()
    })
    .await
    .map_err(|e| e.to_string())?;
    let artist = artist
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| most_common(locals.iter().map(|l| l.artist.clone())));
    let album = album
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| most_common(locals.iter().map(|l| l.album.clone())));
    if album.is_empty() {
        return Err("These files have no album tag: type an album name to search".into());
    }
    let token = blocking(secret::discogs_token).await?;
    let mut errors = Vec::new();
    let mut cands = Vec::new();
    match sources::mb_search(&artist, &album).await {
        Ok(c) => cands.extend(c),
        Err(e) => errors.push(e),
    }
    if let Some(tok) = token.as_deref() {
        match sources::discogs_search(&artist, &album, tok).await {
            Ok(c) => cands.extend(c),
            Err(e) => errors.push(sources::redact(&e, Some(tok))),
        }
    }
    let ranked = matcher::rank_candidates(cands, &artist, &album, paths_in.len());
    Ok(TagSearchResponse {
        artist,
        album,
        file_count: paths_in.len(),
        candidates: ranked,
        discogs_enabled: token.is_some(),
        errors,
    })
}

#[tauri::command]
pub async fn tagger_release(source: String, id: String) -> R<ReleaseDetail> {
    match source.as_str() {
        "musicbrainz" => sources::mb_release(&id).await,
        "discogs" => {
            let tok = blocking(secret::discogs_token).await?.ok_or("Add a Discogs token in Settings first")?;
            sources::discogs_release(&id, &tok).await.map_err(|e| sources::redact(&e, Some(&tok)))
        }
        _ => Err("unknown release source".into()),
    }
}

#[tauri::command]
pub async fn tagger_preview(
    state: State<'_, AppState>,
    paths_in: Vec<String>,
    release: ReleaseDetail,
) -> R<TagPreview> {
    let resolve = make_targets(&state)?;
    tokio::task::spawn_blocking(move || super::build_preview(&paths_in, release, resolve))
        .await
        .map_err(|e| e.to_string())
}

fn trigger_resync(app: &AppHandle, state: &AppState) {
    if crate::config::get().mode == crate::config::CatalogMode::ExternalCore {
        let core = state.core.clone();
        tauri::async_runtime::spawn(async move {
            let _ = core.sync_incremental().await;
        });
    } else {
        crate::commands::spawn_standalone_rescan(app.clone());
    }
}

#[tauri::command]
pub async fn tagger_apply(
    app: AppHandle,
    state: State<'_, AppState>,
    files: Vec<TagApplyFile>,
    source: Option<String>,
    release_id: Option<String>,
    release_label: Option<String>,
) -> R<TagApplyResult> {
    let resolve = make_targets(&state)?;
    let op = uuid::Uuid::new_v4().to_string();
    let dir = paths::tag_journals_dir();
    let meta = JournalMeta { source, release_id, release_label };
    let res = tokio::task::spawn_blocking(move || super::apply_tags_with(&files, &dir, op, meta, resolve))
        .await
        .map_err(|e| e.to_string())??;
    if res.applied > 0 {
        state.reprobe_external_tracks(&res.changed_paths);
        trigger_resync(&app, &state);
    }
    Ok(res)
}

/// Earlier tag operations that can still be undone on the selected files (Find Tags banner).
#[tauri::command]
pub async fn tagger_undo_candidates(state: State<'_, AppState>, paths_in: Vec<String>) -> R<Vec<TagUndoCandidate>> {
    let resolve = make_targets(&state)?;
    let dir = paths::tag_journals_dir();
    tokio::task::spawn_blocking(move || super::undo_candidates(&paths_in, &dir, resolve))
        .await
        .map_err(|e| e.to_string())
}

/// Undoes a tag operation; with `paths_in`, only on those files (the rest stay undoable).
#[tauri::command]
pub async fn tagger_undo(
    app: AppHandle,
    state: State<'_, AppState>,
    operation_id: String,
    paths_in: Option<Vec<String>>,
) -> R<TagApplyResult> {
    let resolve = make_targets(&state)?;
    let dir = paths::tag_journals_dir();
    let res = tokio::task::spawn_blocking(move || {
        super::undo_tags_scoped(&operation_id, &dir, paths_in.as_deref(), resolve)
    })
    .await
    .map_err(|e| e.to_string())??;
    if res.applied > 0 {
        state.reprobe_external_tracks(&res.changed_paths);
        trigger_resync(&app, &state);
    }
    Ok(res)
}

/// Credential-store calls can block (Secret Service over D-Bus on Linux): keep them off the
/// main thread.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> R<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn discogs_token_status() -> R<bool> {
    blocking(|| secret::discogs_token().is_some()).await
}

#[tauri::command]
pub async fn discogs_token_set(token: String) -> R<bool> {
    let token = secret::validate_token(&token)?;
    blocking(move || {
        secret::set_discogs_token(&token)?;
        Ok(secret::discogs_token().is_some())
    })
    .await?
}

#[tauri::command]
pub async fn discogs_token_clear() -> R<()> {
    blocking(secret::clear_discogs_token).await?
}

/// Calls `GET /oauth/identity`; returns the Discogs username.
#[tauri::command]
pub async fn discogs_token_test() -> R<String> {
    let tok = blocking(secret::discogs_token).await?.ok_or("No Discogs token saved")?;
    sources::discogs_identity(&tok).await.map_err(|e| sources::redact(&e, Some(&tok)))
}
