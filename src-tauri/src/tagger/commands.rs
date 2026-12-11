//! Tauri commands for the auto-tagger (search → release → preview → apply → undo) and the
//! Discogs token in the OS credential store.

use std::collections::HashMap;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use super::matcher::{self, ReleaseCandidate, ReleaseDetail};
use super::{secret, sources, CatalogHit, TagApplyFile, TagApplyResult, TagPreview};
use crate::commands::AppState;
use crate::paths;

type R<T> = Result<T, String>;

fn path_key(p: &str) -> String {
    paths::display_path(p).replace('/', "\\").to_lowercase()
}

/// Builds the per-path gate from a catalog snapshot + configured roots.
fn make_gate(state: &AppState) -> impl Fn(&str) -> Result<(), String> {
    let mut hits: HashMap<String, Vec<CatalogHit>> = HashMap::new();
    if let Ok(tracks) = state.with_catalog(|cat| cat.tracks()) {
        for t in tracks {
            hits.entry(path_key(&t.path)).or_default().push(CatalogHit {
                track_id: t.id,
                is_cue_slice: t.cue_start_sample.is_some(),
            });
        }
    }
    let incoming = crate::config::get().incoming_folders;
    move |path: &str| {
        let h = hits.get(&path_key(path)).map(Vec::as_slice).unwrap_or(&[]);
        let in_incoming = incoming.iter().any(|r| paths::is_inside_root(path, r));
        let in_library = paths::is_read_only_root(path);
        super::gate(h, in_incoming, in_library)
    }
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

#[derive(Debug, Clone, Serialize)]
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
    let token = secret::discogs_token();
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
            let tok = secret::discogs_token().ok_or("Add a Discogs token in Settings first")?;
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
    let gate = make_gate(&state);
    tokio::task::spawn_blocking(move || super::build_preview(&paths_in, release, gate))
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
        let app_clone = app.clone();
        std::thread::spawn(move || {
            let _ = crate::db::indexer::run_standalone_scan(|prog| {
                let _ = app_clone.emit("library://scan-progress", prog);
            });
        });
    }
}

#[tauri::command]
pub async fn tagger_apply(
    app: AppHandle,
    state: State<'_, AppState>,
    files: Vec<TagApplyFile>,
    source: Option<String>,
    release_id: Option<String>,
) -> R<TagApplyResult> {
    let gate = make_gate(&state);
    let op = uuid::Uuid::new_v4().to_string();
    let dir = paths::tag_journals_dir();
    let res = tokio::task::spawn_blocking(move || super::apply_tags(&files, &dir, op, source, release_id, gate))
        .await
        .map_err(|e| e.to_string())??;
    if res.applied > 0 {
        trigger_resync(&app, &state);
    }
    Ok(res)
}

#[tauri::command]
pub async fn tagger_undo(app: AppHandle, state: State<'_, AppState>, operation_id: String) -> R<TagApplyResult> {
    let dir = paths::tag_journals_dir();
    let res = tokio::task::spawn_blocking(move || super::undo_tags(&operation_id, &dir))
        .await
        .map_err(|e| e.to_string())??;
    if res.applied > 0 {
        trigger_resync(&app, &state);
    }
    Ok(res)
}

#[tauri::command]
pub fn discogs_token_status() -> bool {
    secret::discogs_token().is_some()
}

#[tauri::command]
pub fn discogs_token_set(token: String) -> R<bool> {
    secret::set_discogs_token(&token)?;
    Ok(secret::discogs_token().is_some())
}

#[tauri::command]
pub fn discogs_token_clear() -> R<()> {
    secret::clear_discogs_token()
}

/// Calls `GET /oauth/identity`; returns the Discogs username.
#[tauri::command]
pub async fn discogs_token_test() -> R<String> {
    let tok = secret::discogs_token().ok_or("No Discogs token saved")?;
    sources::discogs_identity(&tok).await.map_err(|e| sources::redact(&e, Some(&tok)))
}
