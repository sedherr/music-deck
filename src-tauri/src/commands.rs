//! Tauri IPC surface + engine event forwarding.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::ipc::Response;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::audio::engine::{is_ephemeral_pack_id, EngineCmd, EngineEvent, EngineHandle, EngineStatus, PlayableTrack};
use crate::audio::radio::{
    plan_arc_sqlite, PreparedDeckTrack, RadioArcItem, RadioDeckAction, RadioParams, RadioStatePayload,
};
use crate::core_client::{CoreClient, CoreStatus, SearchHit};
use crate::db::catalog::{Catalog, Track, UmapPoint};
use crate::db::playlists::{self, PlaylistDetail, PlaylistMutationOp, PlaylistMutationResult, PlaylistSummary};
use crate::db::taste::{self, TasteProfile};
use crate::db::telemetry::{OmakasePick, Telemetry, WantlistItem};
use crate::file_ops::{self, MoveExecuteResult, MovePreviewResult};
use crate::paths::{catalog_db, telemetry_db};
use crate::scout::{self, PreviewResolved, RabbitHoleInput, ScoutRefreshInput, ScoutSnapshot};
use crate::shell_menu::{self, ShellIngress, ShellMenuStatus, ShellOpenPayload};

type R<T> = Result<T, String>;

pub struct AppState {
    pub catalog: Mutex<Option<Catalog>>,
    pub telemetry: Mutex<Option<Telemetry>>,
    pub engine: EngineHandle,
    pub core: CoreClient,
    pub log: Mutex<Vec<Value>>,
    pub scout_busy: AtomicBool,
    pub last_scout_seeds: Mutex<std::collections::HashSet<String>>,
    pub shell_ingress: Arc<ShellIngress>,
    pub path_index: Mutex<Option<std::collections::HashMap<String, String>>>,
    pub external_tracks: Mutex<std::collections::HashMap<String, Track>>,
    pub radio_intent_gen: AtomicU64,
    pub active_move: Mutex<Option<(String, Arc<AtomicBool>)>>,
}

impl AppState {
    pub fn new(engine: EngineHandle, core: CoreClient, shell_ingress: Arc<ShellIngress>) -> Self {
        let st = Self {
            catalog: Mutex::new(None),
            telemetry: Mutex::new(None),
            engine,
            core,
            log: Mutex::new(Vec::new()),
            scout_busy: AtomicBool::new(false),
            last_scout_seeds: Mutex::new(std::collections::HashSet::new()),
            shell_ingress,
            path_index: Mutex::new(None),
            external_tracks: Mutex::new(std::collections::HashMap::new()),
            radio_intent_gen: AtomicU64::new(0),
            active_move: Mutex::new(None),
        };
        if let Err(e) = st.with_catalog(|_| Ok(())) {
            st.push_log("catalog", &e);
        }
        if let Err(e) = st.with_telemetry(|_| Ok(())) {
            st.push_log("telemetry", &e);
        }
        st
    }

    pub fn next_radio_intent(&self) -> u64 {
        self.radio_intent_gen.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }

    pub fn is_radio_intent_current(&self, gen: u64) -> bool {
        self.radio_intent_gen.load(Ordering::SeqCst) == gen
    }

    pub fn invalidate_path_index(&self) {
        if let Ok(mut idx) = self.path_index.lock() {
            *idx = None;
        }
    }

    /// Runs `f` against the read-only catalog, (re)opening it lazily.
    pub fn with_catalog<T>(&self, f: impl FnOnce(&Catalog) -> R<T>) -> R<T> {
        let mut g = self.catalog.lock().map_err(|_| "catalog lock poisoned".to_string())?;
        if g.is_none() {
            *g = Some(Catalog::open()?);
        }
        f(g.as_ref().expect("catalog"))
    }

    /// Runs `f` against the single telemetry writer connection.
    pub fn with_telemetry<T>(&self, f: impl FnOnce(&Telemetry) -> R<T>) -> R<T> {
        let mut g = self.telemetry.lock().map_err(|_| "telemetry lock poisoned".to_string())?;
        if g.is_none() {
            *g = Some(Telemetry::open()?);
        }
        f(g.as_ref().expect("telemetry"))
    }

    /// Runs `f` with mutable access to the single telemetry writer connection (for `BEGIN IMMEDIATE` transactions).
    pub fn with_telemetry_mut<T>(&self, f: impl FnOnce(&mut Telemetry) -> R<T>) -> R<T> {
        let mut g = self.telemetry.lock().map_err(|_| "telemetry lock poisoned".to_string())?;
        if g.is_none() {
            *g = Some(Telemetry::open()?);
        }
        f(g.as_mut().expect("telemetry"))
    }

    /// Returns a cloned snapshot of the cached normalized-path -> track_id catalog index.
    pub fn cached_path_index(&self) -> R<std::collections::HashMap<String, String>> {
        if let Ok(g) = self.path_index.lock() {
            if let Some(ref map) = *g {
                return Ok(map.clone());
            }
        }
        let map = self.with_catalog(|c| c.path_index())?;
        if let Ok(mut g) = self.path_index.lock() {
            *g = Some(map.clone());
        }
        Ok(map)
    }

    /// Resolves a non-catalog file locator into the live `external_tracks` registry if the file exists.
    pub fn resolve_external_locator(&self, locator: &str) -> Option<Track> {
        let stripped = locator.trim().strip_prefix("file://").unwrap_or(locator.trim());
        if stripped.is_empty() {
            return None;
        }
        let display = crate::paths::display_path(stripped);
        let ext_id = format!("ext:{}", blake3::hash(norm_match_path(&display).as_bytes()).to_hex());
        if let Ok(map) = self.external_tracks.lock() {
            if let Some(existing) = map.get(&ext_id) {
                return Some(existing.clone());
            }
        }
        let unc = crate::paths::to_unc_path(&display);
        if !unc.is_file() {
            return None;
        }
        let ext = build_external_track(&display);
        if let Ok(mut map) = self.external_tracks.lock() {
            map.insert(ext.id.clone(), ext.clone());
        }
        Some(ext)
    }

    /// Drops cached SQLite handles and path index so the next command reopens updated data.
    pub fn reload_databases(&self) {
        if let Ok(mut g) = self.catalog.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.telemetry.lock() {
            *g = None;
        }
        self.invalidate_path_index();
    }

    pub fn push_log(&self, source: &str, message: &str) {
        if let Ok(mut l) = self.log.lock() {
            l.push(json!({ "at": chrono::Utc::now().to_rfc3339(), "source": source, "message": message }));
            let excess = l.len().saturating_sub(200);
            l.drain(..excess);
        }
    }
}

fn playable(t: &Track, omakase_session: Option<String>) -> PlayableTrack {
    PlayableTrack {
        id: t.id.clone(),
        path: t.path.clone(),
        title: t.title.clone(),
        artist: t.artist.clone(),
        album: t.album.clone(),
        cue_start: t.cue_start_sample.filter(|v| *v >= 0).map(|v| v as u64),
        cue_end: t.cue_end_sample.filter(|v| *v > 0).map(|v| v as u64),
        rg_gain_db: t.rg_track_gain,
        rg_peak: t.rg_track_peak,
        catalog_bit_depth: t.bit_depth.map(|b| b as u32),
        omakase_session,
    }
}

fn lookup(state: &AppState, id: &str) -> R<Track> {
    if id.starts_with("ext:") {
        if let Ok(map) = state.external_tracks.lock() {
            if let Some(t) = map.get(id) {
                return Ok(t.clone());
            }
        }
    }
    state.with_catalog(|c| c.track(id))?.ok_or_else(|| format!("track {id} not in catalog"))
}

// ------------------------------------------------------------------ library

#[tauri::command]
pub fn list_tracks(state: State<'_, AppState>) -> R<Vec<Track>> {
    let (mut tracks, seeds) = state.with_catalog(|c| Ok((c.tracks()?, c.preference_seeds().unwrap_or_default())))?;
    let (counts, ratings) = state
        .with_telemetry(|t| Ok((t.play_counts()?, t.ratings()?)))
        .unwrap_or_default();
    for t in tracks.iter_mut() {
        t.play_count = counts.get(&t.id).copied().unwrap_or(0);
        t.rating = ratings.get(&t.id).copied();
        if t.taste_prior.is_none() {
            // Map RYM seed stars (0.5★..5.0★) into the [-1.0, +1.0] taste_prior_score range.
            t.taste_prior = seeds.get(&t.id).map(|&s| ((s - 2.75) / 2.25).clamp(-1.0, 1.0));
        }
    }
    Ok(tracks)
}

#[tauri::command]
pub fn list_scenes(state: State<'_, AppState>) -> R<Vec<Value>> {
    state.with_catalog(|c| c.scenes())
}

#[tauri::command]
pub fn list_playlists(state: State<'_, AppState>) -> R<Vec<PlaylistSummary>> {
    let index = state.cached_path_index().unwrap_or_default();
    let sources = playlists::discover_sources()?;
    state.with_telemetry_mut(|t| playlists::list_playlists(t, &sources, &index))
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

#[derive(Debug, Clone, Serialize)]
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
        let key = norm_match_path(&display);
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

#[derive(Debug, Clone, serde::Deserialize)]
pub struct InspectTrackInput {
    pub track_id: Option<String>,
    pub locator: Option<String>,
    pub cue_locator: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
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

#[derive(Debug, Clone, Serialize)]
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

#[derive(Debug, Clone, Serialize)]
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
            let norm = norm_match_path(&display_path);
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
                    let pstr = norm_match_path(&parent.to_string_lossy());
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

#[derive(Serialize)]
pub struct Diagnostics {
    anomalies: Vec<Value>,
    taste_gaps: Vec<Value>,
    engine: EngineStatus,
    core: CoreStatus,
    catalog: Value,
    telemetry: Value,
    log: Vec<Value>,
}

#[tauri::command]
pub fn get_diagnostics(state: State<'_, AppState>) -> R<Diagnostics> {
    let cat_path = catalog_db();
    let tel_path = telemetry_db();
    let catalog = match state.with_catalog(|c| Ok((c.track_count()?, c.schema.table_names()))) {
        Ok((n, tables)) => json!({ "path": cat_path, "mode": "read-only", "tracks": n, "tables": tables }),
        Err(e) => json!({ "path": cat_path, "error": e }),
    };
    let telemetry = match state.with_telemetry(|t| Ok(t.journal_mode.clone())) {
        Ok(m) => json!({ "path": tel_path, "journal_mode": m, "writer": "music-deck (single writer)" }),
        Err(e) => json!({ "path": tel_path, "error": e }),
    };
    Ok(Diagnostics {
        anomalies: state.with_catalog(|c| c.quarantine_anomalies()).unwrap_or_default(),
        taste_gaps: state.with_catalog(|c| c.taste_gaps()).unwrap_or_default(),
        engine: state.engine.status(),
        core: state.core.snapshot(),
        catalog,
        telemetry,
        log: state.log.lock().map(|l| l.clone()).unwrap_or_default(),
    })
}

// ------------------------------------------------------------------ transport

#[tauri::command]
pub fn play_track(
    state: State<'_, AppState>,
    track_id: String,
    autoplay: Option<bool>,
    omakase_session: Option<String>,
) -> R<()> {
    state.next_radio_intent();
    let t = lookup(&state, &track_id)?;
    state.engine.send(EngineCmd::Load { track: playable(&t, omakase_session), autoplay: autoplay.unwrap_or(true) })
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

#[derive(Serialize)]
pub struct StemCacheStats {
    pub path: String,
    pub bytes: u64,
    pub cap_bytes: u64,
    pub file_count: usize,
}

#[tauri::command]
pub fn get_stem_cache_stats() -> R<StemCacheStats> {
    const CAP_BYTES: u64 = 40 * 1024 * 1024 * 1024;
    let root = crate::paths::stems_root();
    let unc = crate::paths::to_unc_path(&root);
    let mut bytes = 0u64;
    let mut file_count = 0usize;
    if unc.is_dir() {
        let mut stack = vec![unc];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if let Ok(md) = ent.metadata() {
                        if md.is_dir() {
                            stack.push(p);
                        } else if md.is_file() {
                            bytes = bytes.saturating_add(md.len());
                            file_count += 1;
                        }
                    }
                }
            }
        }
    }
    Ok(StemCacheStats { path: root, bytes, cap_bytes: CAP_BYTES, file_count })
}

// ------------------------------------------------------------------ taste

#[tauri::command]
pub fn rate_track(state: State<'_, AppState>, track_id: String, stars: Option<f64>) -> R<()> {
    state.with_telemetry(|t| t.rate_track(&track_id, stars, "manual"))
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
    state.with_telemetry(|t| t.rate_omakase(&session_id, stars).map(|_| ()))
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

#[derive(Serialize)]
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

// ------------------------------------------------------------------ music-core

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

// ------------------------------------------------------------------ pirate radio

async fn plan_arc_with_fallback(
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
        if let Some(arr) = v.get("arc").and_then(|x| serde_json::from_value::<Vec<RadioArcItem>>(x.clone()).ok()) {
            if !arr.is_empty() {
                let planner = v.get("planner").and_then(|x| x.as_str()).unwrap_or("clap_beam").to_string();
                return Ok((planner, arr));
            }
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
    let p = params.unwrap_or_default();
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
    state.engine.send(EngineCmd::RadioStart { params: p, planner, arc, deck_a, deck_b })
}

#[tauri::command]
pub fn radio_stop(state: State<'_, AppState>) -> R<()> {
    state.next_radio_intent();
    state.engine.send(EngineCmd::RadioStop)
}

#[tauri::command]
pub async fn radio_update_params(state: State<'_, AppState>, params: RadioParams) -> R<()> {
    let rs = state.engine.radio_status();
    let active_deck = if rs.active_deck == "B" { &rs.deck_b } else { &rs.deck_a };
    let cued_deck = if rs.active_deck == "B" { &rs.deck_a } else { &rs.deck_b };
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
pub async fn list_radio_crates(state: State<'_, AppState>) -> R<Value> {
    if let Ok(v) = state.core.radio_crates().await {
        return Ok(v);
    }
    let counts = state.with_telemetry(|t| t.play_counts()).unwrap_or_default();
    state.with_catalog(|c| c.list_radio_crates(&counts))
}

// ------------------------------------------------------------------ events

enum TelemetryJob {
    Begin {
        playback_seq: u64,
        track_id: String,
        mode: String,
        varispeed_ratio: f64,
        omakase_session: Option<String>,
    },
    Finish {
        playback_seq: u64,
        track_id: String,
        listened_ms: u64,
        duration_ms: u64,
        completed: bool,
    },
}

/// Forwards engine events to the WebView and records play/skip/retention telemetry on a
/// dedicated background worker so SQLite WAL writes never stall `audio://position` or `audio://status`.
pub fn forward_engine_events(app: AppHandle, rx: Receiver<EngineEvent>) {
    let (tel_tx, tel_rx) = mpsc::channel::<TelemetryJob>();
    {
        let app_tel = app.clone();
        let _ = std::thread::Builder::new()
            .name("telemetry-writer".into())
            .spawn(move || {
                let mut open_events: std::collections::HashMap<u64, (String, String)> =
                    std::collections::HashMap::new();
                for job in tel_rx {
                    match job {
                        TelemetryJob::Begin {
                            playback_seq,
                            track_id,
                            mode,
                            varispeed_ratio,
                            omakase_session,
                        } => {
                            let state = app_tel.state::<AppState>();
                            match state.with_telemetry(|t| {
                                t.begin_play_with_ratio(
                                    &track_id,
                                    &mode,
                                    varispeed_ratio,
                                    omakase_session.as_deref(),
                                )
                            }) {
                                Ok(id) => {
                                    open_events.insert(playback_seq, (track_id, id));
                                    if open_events.len() > 64 {
                                        if let Some(&oldest) = open_events.keys().min() {
                                            open_events.remove(&oldest);
                                        }
                                    }
                                }
                                Err(e) => state.push_log("telemetry", &e),
                            }
                        }
                        TelemetryJob::Finish {
                            playback_seq,
                            track_id,
                            listened_ms,
                            duration_ms,
                            completed,
                        } => {
                            if let Some((tid, eid)) = open_events.remove(&playback_seq) {
                                if tid == track_id {
                                    let state = app_tel.state::<AppState>();
                                    if let Err(e) = state.with_telemetry(|t| {
                                        t.finish_play(&eid, listened_ms, duration_ms, completed)
                                    }) {
                                        state.push_log("telemetry", &e);
                                    }
                                }
                            }
                        }
                    }
                }
            });
    }

    for ev in rx {
        match ev {
            EngineEvent::Status(s) => {
                let _ = app.emit("audio://status", s);
            }
            EngineEvent::Position { track_id, position_ms, duration_ms } => {
                let _ = app.emit(
                    "audio://position",
                    json!({ "trackId": track_id, "positionMs": position_ms, "durationMs": duration_ms }),
                );
            }
            EngineEvent::TrackStarted {
                playback_seq,
                track_id,
                title,
                artist,
                output_mode,
                omakase_session,
                varispeed_ratio,
            } => {
                if !is_ephemeral_pack_id(&track_id) {
                    let mode = if output_mode == "32f DJ" || output_mode == "32f Radio" {
                        "pirate_radio".to_string()
                    } else {
                        output_mode.clone()
                    };
                    let _ = tel_tx.send(TelemetryJob::Begin {
                        playback_seq,
                        track_id: track_id.clone(),
                        mode,
                        varispeed_ratio,
                        omakase_session: omakase_session.clone(),
                    });
                }
                let _ = app.emit(
                    "audio://track-started",
                    json!({
                        "playbackSeq": playback_seq,
                        "trackId": track_id,
                        "title": title,
                        "artist": artist,
                        "outputMode": output_mode,
                        "omakaseSession": omakase_session
                    }),
                );
            }
            EngineEvent::TrackEnded { playback_seq, track_id, listened_ms, duration_ms, completed } => {
                if !is_ephemeral_pack_id(&track_id) {
                    let _ = tel_tx.send(TelemetryJob::Finish {
                        playback_seq,
                        track_id: track_id.clone(),
                        listened_ms,
                        duration_ms,
                        completed,
                    });
                }
                let _ = app.emit(
                    "audio://track-ended",
                    json!({
                        "playbackSeq": playback_seq,
                        "trackId": track_id,
                        "listenedMs": listened_ms,
                        "durationMs": duration_ms,
                        "completed": completed
                    }),
                );
            }
            EngineEvent::Spectrum(bands) => {
                let _ = app.emit("audio://spectrum", bands);
            }
            EngineEvent::RadioState(rs) => {
                let _ = app.emit("radio://state", rs);
            }
            EngineEvent::RadioNeedReplenish {
                gen,
                params,
                tail_track_id,
                tail_pitch_pct,
                tail_half_time,
                exclude_ids,
                disliked_track_id,
            } => {
                let app2 = app.clone();
                tauri::async_runtime::spawn(async move {
                    let st = app2.state::<AppState>();
                    let replace = disliked_track_id.is_some();
                    match plan_arc_with_fallback(
                        &st,
                        &params,
                        8,
                        tail_track_id.as_deref(),
                        Some(tail_pitch_pct),
                        tail_half_time,
                        &exclude_ids,
                        disliked_track_id.as_deref(),
                    )
                    .await
                    {
                        Ok((planner, arc)) => {
                            let _ = st.engine.send(EngineCmd::RadioAppendArc {
                                gen,
                                replace,
                                planner,
                                arc,
                            });
                        }
                        Err(e) => {
                            st.push_log("radio", &format!("arc replenish failed: {e}"));
                            let _ = st.engine.send(EngineCmd::RadioReplenishFailed { gen });
                        }
                    }
                });
            }
            EngineEvent::MediaKey(k) => {
                let _ = app.emit("audio://media-key", k);
            }
            EngineEvent::Error(e) => {
                app.state::<AppState>().push_log("audio", &e);
                let _ = app.emit("audio://error", e);
            }
        }
    }
}

// ------------------------------------------------------------------ Track B: config, standalone indexer, AI readiness & updates

#[derive(Serialize)]
pub struct AppConfigPayload {
    pub config: crate::config::AppConfig,
    pub platform: String,
    pub app_version: String,
    pub index_root: String,
    pub catalog_exists: bool,
    pub scan_running: bool,
    pub supports_wasapi_exclusive: bool,
}

#[tauri::command]
pub fn get_app_config() -> R<AppConfigPayload> {
    let cfg = crate::config::get();
    let cat_path = crate::paths::to_unc_path(&catalog_db());
    Ok(AppConfigPayload {
        config: cfg,
        platform: std::env::consts::OS.to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        index_root: crate::paths::index_root(),
        catalog_exists: cat_path.is_file(),
        scan_running: crate::db::indexer::is_running(),
        supports_wasapi_exclusive: cfg!(windows),
    })
}

#[tauri::command]
pub fn save_app_config(
    app: AppHandle,
    state: State<'_, AppState>,
    config: crate::config::AppConfig,
) -> R<AppConfigPayload> {
    let prev = crate::config::get();
    let saved = crate::config::save(config)?;
    state.reload_databases();
    let warnings = crate::hotkeys::apply_bindings(&app, &saved.global_hotkeys);
    for w in warnings {
        state.push_log("hotkeys", &format!("shortcut warning: {w}"));
    }
    let core_changed = prev.core_bearer_token != saved.core_bearer_token
        || prev.core_tailscale_enabled != saved.core_tailscale_enabled
        || prev.core_tailscale_ip != saved.core_tailscale_ip
        || prev.core_url != saved.core_url
        || prev.core_dir != saved.core_dir
        || prev.mode != saved.mode;
    if core_changed && crate::core_client::CoreClient::is_core_enabled() {
        let core = state.core.clone();
        tauri::async_runtime::spawn(async move {
            core.restart_daemon().await;
        });
    }
    let cat_path = crate::paths::to_unc_path(&catalog_db());
    Ok(AppConfigPayload {
        config: saved,
        platform: std::env::consts::OS.to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        index_root: crate::paths::index_root(),
        catalog_exists: cat_path.is_file(),
        scan_running: crate::db::indexer::is_running(),
        supports_wasapi_exclusive: cfg!(windows),
    })
}

#[tauri::command]
pub async fn pick_music_folder(app: AppHandle) -> R<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    let picked = tokio::task::spawn_blocking(move || app.dialog().file().blocking_pick_folder())
        .await
        .map_err(|e| format!("folder dialog failed: {e}"))?;
    Ok(picked.and_then(|fp| fp.into_path().ok()).map(|p| crate::paths::display_path(&p.to_string_lossy())))
}

/// Background Standalone rescan after a move or tag edit, reporting like a user-started scan
/// (`indexer://progress`; databases reloaded and `library://updated` on batches and at the end)
/// so the Library actually refreshes. No-op while a scan is already running.
/// Set when a rescan is asked for while one runs: the running worker does one more pass, so a
/// change made mid-scan (a tag Undo, a second move) is never left out of the catalog.
static RESCAN_AGAIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RESCAN_WORKER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn spawn_standalone_rescan(app: AppHandle) {
    use std::sync::atomic::Ordering;
    RESCAN_AGAIN.store(true, Ordering::SeqCst);
    // One worker at a time; a scan started elsewhere (Settings) is waited out by the loop below.
    if RESCAN_WORKER.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        loop {
            while crate::db::indexer::is_running() {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            if !RESCAN_AGAIN.swap(false, Ordering::SeqCst) {
                break;
            }
            let app_cb = app.clone();
            let res = crate::db::indexer::run_standalone_scan(|prog| {
                if (prog.phase == "scanning" && prog.scanned > 0) || prog.phase == "done" {
                    app_cb.state::<AppState>().reload_databases();
                    let _ = app_cb.emit("library://updated", &prog);
                }
                let _ = app_cb.emit("indexer://progress", &prog);
            });
            match res {
                // Another scan (e.g. Settings → Rescan) won the race: wait it out, then run ours.
                Err(e) if e.contains("already running") => RESCAN_AGAIN.store(true, Ordering::SeqCst),
                Err(e) => app.state::<AppState>().push_log("indexer", &e),
                Ok(_) => {}
            }
        }
        RESCAN_WORKER.store(false, Ordering::SeqCst);
        // A request that raced the exit: pick it up.
        if RESCAN_AGAIN.load(Ordering::SeqCst) {
            spawn_standalone_rescan(app);
        }
    });
}

#[tauri::command]
pub fn start_library_scan(app: AppHandle) -> R<()> {
    if crate::config::get().mode == crate::config::CatalogMode::ExternalCore {
        return Err("Library is managed by music-core in External Engine mode. Use Sync Library instead.".into());
    }
    if crate::config::get().library_folders.is_empty() {
        return Err("Add at least one music folder before scanning.".into());
    }
    if crate::db::indexer::is_running() {
        return Ok(());
    }
    std::thread::Builder::new()
        .name("standalone-indexer".into())
        .spawn(move || {
            let app_cb = app.clone();
            let res = crate::db::indexer::run_standalone_scan(|prog| {
                let is_batch_ready = prog.phase == "scanning" && prog.scanned > 0;
                if is_batch_ready || prog.phase == "done" {
                    app_cb.state::<AppState>().reload_databases();
                    let _ = app_cb.emit("library://updated", &prog);
                }
                let _ = app_cb.emit("indexer://progress", &prog);
            });
            if let Err(e) = res {
                app.state::<AppState>().push_log("indexer", &e);
                let _ = app.emit(
                    "indexer://progress",
                    crate::db::indexer::ScanProgress {
                        phase: "error".into(),
                        scanned: 0,
                        total: 0,
                        added: 0,
                        updated: 0,
                        message: e,
                    },
                );
            }
        })
        .map_err(|e| format!("spawn indexer: {e}"))?;
    Ok(())
}

#[tauri::command]
pub fn get_scan_status() -> bool {
    crate::db::indexer::is_running()
}

#[derive(Serialize)]
pub struct AiReadiness {
    pub platform: String,
    pub accelerator: String, // "cuda" | "mps" | "cpu"
    pub gpu_name: Option<String>,
    pub uv_available: bool,
    pub core_detected: bool,
    pub core_reachable: bool,
    pub ableton_detected: bool,
    pub ableton_path: Option<String>,
    pub m4l_bridge_installed: bool,
}

#[derive(Serialize)]
pub struct TailscaleStatus {
    pub installed: bool,
    pub ipv4: Option<String>,
    pub mobile_url: Option<String>,
}

fn detect_m4l_bridge_installed() -> bool {
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    let rel = ["Ableton", "User Library", "Presets", "Audio Effects", "Max Audio Effect", "Music Core Bridge", "Music Core Bridge.amxd"];
    let mut win_cand = home.join("Documents");
    for seg in rel {
        win_cand.push(seg);
    }
    if win_cand.is_file() {
        return true;
    }
    let mut mac_cand = home.join("Music");
    for seg in rel {
        mac_cand.push(seg);
    }
    mac_cand.is_file()
}

fn core_port_from_base() -> u16 {
    let base = crate::core_client::core_base();
    if let Ok(u) = reqwest::Url::parse(&base) {
        if let Some(p) = u.port() {
            return p;
        }
    }
    7700
}

#[tauri::command]
pub async fn detect_tailscale_status() -> R<TailscaleStatus> {
    let info = tokio::task::spawn_blocking(|| {
        let mut bins: Vec<&str> = vec!["tailscale"];
        #[cfg(windows)]
        {
            bins.push(r"C:\Program Files\Tailscale\tailscale.exe");
        }
        let mut installed = false;
        let mut ipv4: Option<String> = None;
        for bin in bins {
            if let Some(out) = command_stdout(bin, &["ip", "-4"]) {
                installed = true;
                if let Some(line) = out.lines().map(str::trim).find(|l| !l.is_empty()) {
                    ipv4 = Some(line.to_string());
                    break;
                }
            } else if command_stdout(bin, &["version"]).is_some() {
                installed = true;
            }
        }
        let port = core_port_from_base();
        let mobile_url = ipv4.as_ref().map(|ip| format!("http://{ip}:{port}/mobile"));
        TailscaleStatus { installed, ipv4, mobile_url }
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(info)
}

#[tauri::command]
pub fn generate_core_token() -> String {
    format!("{:x}{:x}", uuid::Uuid::new_v4().as_simple(), uuid::Uuid::new_v4().as_simple())
}

fn command_stdout(bin: &str, args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn detect_ableton_path() -> Option<String> {
    if let Some(p) = crate::config::get().ableton_path.filter(|s| !s.trim().is_empty()) {
        if crate::paths::to_unc_path(&p).exists() {
            return Some(p);
        }
    }
    let candidates: &[&str] = if cfg!(windows) {
        &[
            r"C:\ProgramData\Ableton\Live 12 Suite",
            r"C:\ProgramData\Ableton\Live 12 Standard",
            r"C:\ProgramData\Ableton\Live 11 Suite",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/Applications/Ableton Live 12 Suite.app",
            "/Applications/Ableton Live 12 Standard.app",
            "/Applications/Ableton Live 11 Suite.app",
        ]
    } else {
        &[]
    };
    candidates
        .iter()
        .find(|p| std::path::Path::new(p).exists())
        .map(|s| s.to_string())
}

#[tauri::command]
pub async fn detect_ai_readiness(state: State<'_, AppState>) -> R<AiReadiness> {
    let core_reachable = state.core.snapshot().reachable;
    let info = tokio::task::spawn_blocking(move || {
        let gpu_name = command_stdout("nvidia-smi", &["--query-gpu=name", "--format=csv,noheader"])
            .and_then(|s| s.lines().next().map(|l| l.trim().to_string()));
        let accelerator = if gpu_name.is_some() {
            "cuda".to_string()
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            "mps".to_string()
        } else {
            "cpu".to_string()
        };
        let uv_available = command_stdout("uv", &["--version"]).is_some();
        let ableton_path = detect_ableton_path();
        let managed_core = crate::config::local_data_dir().join("sidecar").join("music-core");
        let core_detected = core_reachable
            || managed_core.is_dir()
            || crate::config::get().core_dir.as_deref().is_some_and(|p| std::path::Path::new(p).is_dir())
            || std::env::var("MUSIC_CORE_DIR").ok().is_some_and(|p| std::path::Path::new(&p).is_dir());

        AiReadiness {
            platform: std::env::consts::OS.to_string(),
            accelerator,
            gpu_name,
            uv_available,
            core_detected,
            core_reachable,
            ableton_detected: ableton_path.is_some(),
            ableton_path,
            m4l_bridge_installed: detect_m4l_bridge_installed(),
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(info)
}

#[derive(Serialize)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub can_auto_install: bool,
    pub release_url: Option<String>,
    pub release_notes: Option<String>,
    pub note: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct UpdateProgressEvent {
    pub stage: String,
    pub downloaded: u64,
    pub total: Option<u64>,
}

#[tauri::command]
pub async fn check_for_updates(app: AppHandle) -> R<UpdateInfo> {
    use tauri_plugin_updater::UpdaterExt;

    let current = env!("CARGO_PKG_VERSION").to_string();
    let repo = std::env::var("MUSIC_DECK_RELEASE_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "sedherr/music-deck".into());
    let releases_url = format!("https://github.com/{repo}/releases");

    // 1. Prefer signed Tauri updater manifest (latest.json) for 1-click in-app installs.
    if let Ok(updater) = app.updater() {
        match updater.check().await {
            Ok(Some(update)) => {
                let ver = update.version.clone();
                return Ok(UpdateInfo {
                    current_version: current,
                    latest_version: Some(ver.clone()),
                    update_available: true,
                    can_auto_install: true,
                    release_url: Some(format!("https://github.com/{repo}/releases/tag/v{ver}")),
                    release_notes: update.body.clone(),
                    note: None,
                });
            }
            Ok(None) => {
                return Ok(UpdateInfo {
                    current_version: current.clone(),
                    latest_version: Some(current),
                    update_available: false,
                    can_auto_install: false,
                    release_url: Some(releases_url),
                    release_notes: None,
                    note: None,
                });
            }
            Err(_) => {
                // Fall back to GitHub Releases API when latest.json isn't published yet.
            }
        }
    }

    // 2. Fallback: GitHub Releases API (read-only version check).
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .user_agent(format!("music-deck/{current}"))
        .build()
        .map_err(|e| e.to_string())?;
    match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => {
            let v: Value = resp.json().await.unwrap_or_default();
            let tag = v
                .get("tag_name")
                .and_then(|s| s.as_str())
                .map(|s| s.trim_start_matches('v').to_string());
            let html_url = v.get("html_url").and_then(|s| s.as_str()).map(|s| s.to_string());
            let body = v.get("body").and_then(|s| s.as_str()).map(|s| s.to_string());
            let update_available = tag.as_deref().is_some_and(|lat| lat != current.as_str());
            Ok(UpdateInfo {
                current_version: current,
                latest_version: tag,
                update_available,
                can_auto_install: false,
                release_url: html_url,
                release_notes: body,
                note: if update_available {
                    Some("Manual download required (unsigned release)".into())
                } else {
                    None
                },
            })
        }
        Ok(resp) => Ok(UpdateInfo {
            current_version: current,
            latest_version: None,
            update_available: false,
            can_auto_install: false,
            release_url: Some(releases_url),
            release_notes: None,
            note: Some(format!("No public release feed yet (HTTP {})", resp.status().as_u16())),
        }),
        Err(e) => Ok(UpdateInfo {
            current_version: current,
            latest_version: None,
            update_available: false,
            can_auto_install: false,
            release_url: Some(releases_url),
            release_notes: None,
            note: Some(format!("Update check offline: {e}")),
        }),
    }
}

#[tauri::command]
pub async fn install_update(app: AppHandle) -> R<()> {
    use tauri_plugin_updater::UpdaterExt;

    let updater = app.updater().map_err(|e| format!("Updater unavailable: {e}"))?;
    let update = updater
        .check()
        .await
        .map_err(|e| format!("Update check failed: {e}"))?
        .ok_or_else(|| "No signed update package available to install".to_string())?;

    let app_for_progress = app.clone();
    let app_for_finish = app.clone();
    let mut downloaded: u64 = 0;

    update
        .download_and_install(
            move |chunk_len, content_len| {
                downloaded += chunk_len as u64;
                let _ = app_for_progress.emit(
                    "update-progress",
                    UpdateProgressEvent {
                        stage: "downloading".into(),
                        downloaded,
                        total: content_len,
                    },
                );
            },
            move || {
                let _ = app_for_finish.emit(
                    "update-progress",
                    UpdateProgressEvent {
                        stage: "installing".into(),
                        downloaded: 0,
                        total: None,
                    },
                );
            },
        )
        .await
        .map_err(|e| format!("Update install failed: {e}"))?;

    app.restart();
}

// =============================================================================
// Track C1 & C2: Behavioral Taste Profile + External Release Scout
// =============================================================================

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

// ------------------------------------------------------------------ move files to library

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

#[derive(Debug, Clone, Serialize)]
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
                let _ = app_emit.emit("file-ops://move-progress", prog);
            },
        )
    })
    .await
    .map_err(|e| format!("move join failed: {e}"))?;
    let res = match move_res {
        Ok(r) => r,
        Err(e) => {
            let _ = app.emit(
                "file-ops://move-progress",
                file_ops::MoveProgress {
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
        let _ = app.emit("playlists://updated", relinked_playlist_entries);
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

#[derive(Debug, Clone, Serialize)]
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
                let key = crate::db::catalog::normalize_key(&disp);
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
                album_dirs.insert(crate::db::catalog::normalize_key(&parent.to_string_lossy()));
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
        let key = crate::db::catalog::normalize_key(&disp);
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
        .map(|p| crate::db::catalog::normalize_key(p))
        .collect();
    if let Some(cur_id) = state.engine.status().track_id {
        let cur_path = state
            .external_tracks
            .lock()
            .ok()
            .and_then(|m| m.get(&cur_id).map(|t| t.path.clone()))
            .or_else(|| state.with_catalog(|c| c.track(&cur_id)).ok().flatten().map(|t| t.path));
        if let Some(p) = cur_path {
            if target_keys.contains(&crate::db::catalog::normalize_key(&p)) {
                let _ = state.engine.send(EngineCmd::Stop);
            }
        }
    }

    // Only an exact standalone catalog file may bypass the normal archive write guard.
    let mut catalog_paths = std::collections::HashSet::new();
    for path in &paths_to_trash {
        if let Some(id) = lookup_catalog_id_by_path(&state, path) {
            if let Some(track) = state.with_catalog(|c| c.track(&id))? {
                if track.cue_start_sample.is_none() && track.path == *path {
                    catalog_paths.insert(track.path);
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
            .map(|p| crate::db::catalog::normalize_key(p))
            .collect();
        if let Ok(mut map) = state.external_tracks.lock() {
            map.retain(|_, t| !trashed_keys.contains(&crate::db::catalog::normalize_key(&t.path)));
        }
    }

    Ok(res)
}

fn relink_restored_playlists(tel: &mut Telemetry, undo: &MoveExecuteResult) -> R<usize> {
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
            let _ = app_emit.emit("file-ops://move-progress", prog);
        })
    })
    .await
    .map_err(|e| format!("undo join failed: {e}"))?;
    if let Err(ref e) = undo_res {
        let _ = app.emit(
            "file-ops://move-progress",
            file_ops::MoveProgress {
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
                let _ = app.emit("playlists://updated", count);
            }
            Ok(_) => {}
            Err(e) => result.errors.push(format!("Files restored, but playlist links could not be updated: {e}")),
        }
    }
    Ok(result)
}

// ------------------------------------------------------------------ cross-OS shell context menu

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedShellOpen {
    pub action: String,
    pub track_ids: Vec<String>,
    pub external_tracks: Vec<Track>,
    pub unmatched_paths: Vec<String>,
}

fn norm_match_path(raw: &str) -> String {
    let d = crate::paths::display_path(raw);
    if cfg!(windows) {
        d.replace('/', "\\").to_lowercase()
    } else {
        d
    }
}

fn build_external_track(raw_path: &str) -> Track {
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::probe::Probe;
    use lofty::tag::Accessor;

    let display = crate::paths::display_path(raw_path);
    let unc = crate::paths::to_unc_path(&display);
    let id = format!("ext:{}", blake3::hash(norm_match_path(&display).as_bytes()).to_hex());

    let stem = unc
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown Track")
        .to_string();
    let parent_name = unc
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("External Files")
        .to_string();
    let ext = unc
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_uppercase());

    let mut title = stem;
    let mut artist = "External File".to_string();
    let mut album = parent_name;
    let mut album_artist = None;
    let mut track_no: Option<i64> = None;
    let mut year: Option<i64> = None;
    let mut genre: Option<String> = None;
    let mut duration_ms: Option<i64> = None;
    let mut sample_rate: Option<i64> = None;
    let mut bit_depth: Option<i64> = None;
    let mut channels: Option<i64> = None;

    if let Ok(tagged) = Probe::open(&unc).and_then(|p| p.read()) {
        let props = tagged.properties();
        let dur = props.duration().as_millis() as i64;
        if dur > 0 {
            duration_ms = Some(dur);
        }
        sample_rate = props.sample_rate().map(|v| v as i64);
        bit_depth = props.bit_depth().map(|v| v as i64);
        channels = props.channels().map(|v| v as i64);
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(v) = tag.title().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                title = v;
            }
            if let Some(v) = tag.artist().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                artist = v;
            }
            if let Some(v) = tag.album().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                album = v;
            }
            album_artist = tag.get_string(&lofty::tag::ItemKey::AlbumArtist)
                .map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            track_no = tag.track().map(|v| v as i64);
            year = tag.year().map(|v| v as i64);
            genre = tag.genre().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        }
    }

    Track {
        id,
        path: display,
        title,
        artist,
        album,
        album_artist,
        track_no,
        year,
        genre,
        scene: None,
        label: None,
        moniker: None,
        creator: None,
        duration_ms,
        sample_rate,
        bit_depth,
        channels,
        codec: ext,
        bpm: None,
        musical_key: None,
        dr: None,
        rg_track_gain: None,
        rg_track_peak: None,
        cue_start_sample: None,
        cue_end_sample: None,
        script_variants_json: None,
        atlas_id: None,
        atlas_uv: None,
        taste_prior: None,
        release_id: None,
        nearest_neg_pole_sim: None,
        catalog_number: None,
        discogs_release_id: None,
        play_count: 0,
        rating: None,
    }
}

#[cfg(test)]
mod external_metadata_tests {
    #[test]
    fn undo_relinks_playlists_only_for_restored_files() {
        use crate::db::playlists::{self, PlaylistItemInput, PlaylistMutationOp};
        use crate::db::telemetry::Telemetry;
        use crate::{file_ops, paths};
        use std::{collections::HashMap, fs};

        let root = std::env::temp_dir().join(format!("deck-undo-{}", uuid::Uuid::new_v4()));
        let incoming = root.join("Incoming");
        let library = root.join("Library");
        let journals = root.join("Journals");
        fs::create_dir_all(&incoming).unwrap();
        fs::create_dir_all(&library).unwrap();
        let source = incoming.join("01 Source.flac");
        let blocked = incoming.join("02 Blocked.flac");
        for path in [&source, &blocked] {
            fs::write(path, b"test audio bytes").unwrap();
        }

        let moved = file_ops::execute_move_with_journal_dir(
            &[incoming.to_string_lossy().into_owned()],
            &library.to_string_lossy(),
            file_ops::DEFAULT_MOVE_TEMPLATE,
            &journals,
        ).unwrap();
        assert_eq!(moved.moved, 2);
        let source_path = paths::display_path(&source.to_string_lossy());
        let blocked_path = paths::display_path(&blocked.to_string_lossy());
        let destination_for = |original: &str| {
            moved.moved_pairs.iter().find(|pair| pair.from == original).unwrap().to.clone()
        };
        let destination = destination_for(&source_path);
        let blocked_destination = destination_for(&blocked_path);

        let mut tel = Telemetry::open_at(&root.join("telemetry.sqlite").to_string_lossy()).unwrap();
        let playlist = playlists::create_playlist(&mut tel, "Undo fixture").unwrap();
        let index = HashMap::new();
        let mut resolve = |locator: &str| {
            paths::to_unc_path(locator).is_file().then(|| super::build_external_track(locator))
        };
        let appended = playlists::mutate_playlist(
            &mut tel,
            &playlist.id,
            playlist.revision,
            "append-incoming",
            PlaylistMutationOp::Append {
                items: [&source_path, &blocked_path].into_iter().map(|locator| PlaylistItemInput {
                    locator: locator.clone(),
                    cue_locator: None,
                    track_id_hint: None,
                }).collect(),
                skip_existing: None,
                before_entry_id: None,
            },
            &[],
            &index,
            &mut resolve,
        ).unwrap();
        assert_eq!(playlists::relink_moved_locators(&mut tel, &[
            (source_path.clone(), destination.clone()),
            (blocked_path.clone(), blocked_destination.clone()),
        ]).unwrap(), 2);
        let detail = playlists::get_playlist(&mut tel, &playlist.id, &[], &index, &mut resolve).unwrap();
        assert_eq!(detail.entries[0].locator, destination);
        assert_eq!(detail.entries[0].resolution, "external");

        // An occupied original path makes Undo skip the second file.
        fs::create_dir_all(&incoming).unwrap();
        fs::write(&blocked, b"a different file").unwrap();
        let undone = file_ops::undo_move_by_id_with_journal_dir(&moved.operation_id, &journals).unwrap();
        assert_eq!((undone.moved, undone.skipped), (1, 1));
        assert_eq!(super::relink_restored_playlists(&mut tel, &undone).unwrap(), 1);
        let detail = playlists::get_playlist(&mut tel, &playlist.id, &[], &index, &mut resolve).unwrap();
        assert_eq!(detail.summary.revision, appended.revision + 2);
        assert_eq!(detail.entries[0].locator, source_path);
        assert_eq!(detail.entries[1].locator, blocked_destination);
        assert!(detail.entries.iter().all(|entry| entry.resolution == "external"));
        assert_eq!(fs::read(&blocked).unwrap(), b"a different file");
        drop(tel);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn explorer_reads_compilation_album_artist_and_track_number() {
        let path = std::env::temp_dir().join(format!("{}.flac", uuid::Uuid::new_v4()));
        let mut bytes = b"fLaC\x00\x00\x00\x22".to_vec();
        let mut info = [0; 34];
        info[10..18].copy_from_slice(&((44100u64 << 44) | (15 << 36) | 44100).to_be_bytes());
        bytes.extend_from_slice(&info);
        let mut tags = vec![0, 0, 0, 0, 2, 0, 0, 0];
        for field in ["ALBUMARTIST=Various", "TRACKNUMBER=3"] {
            tags.extend_from_slice(&(field.len() as u32).to_le_bytes());
            tags.extend_from_slice(field.as_bytes());
        }
        bytes.extend([0x84, 0, 0, tags.len() as u8]);
        bytes.extend(tags);
        std::fs::write(&path, bytes).unwrap();
        let t = super::build_external_track(&path.to_string_lossy());
        std::fs::remove_file(path).unwrap();
        assert_eq!(t.track_no, Some(3));
        assert_eq!(t.album_artist.as_deref(), Some("Various"));
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedShellBatch {
    pub seq: u64,
    #[serde(flatten)]
    pub resolved: ResolvedShellOpen,
}

const MAX_SHELL_DIR_WALK_FILES: usize = 5000;

fn lookup_catalog_id_by_path(state: &AppState, raw_path: &str) -> Option<String> {
    let key = crate::db::catalog::normalize_key(raw_path);
    let mut guard = state.path_index.lock().ok()?;
    if guard.is_none() {
        let map = state.with_catalog(|c| c.path_index()).unwrap_or_default();
        *guard = Some(map);
    }
    guard.as_ref().and_then(|m| m.get(&key).cloned())
}

pub fn resolve_shell_open_inner(state: &AppState, payload: &ShellOpenPayload) -> ResolvedShellOpen {
    use walkdir::WalkDir;

    let mut raw_audio_paths: Vec<String> = Vec::new();
    let mut unmatched_paths: Vec<String> = Vec::new();

    // P1-2: Preserve explicit multi-path order; sort directory walks deterministically
    // with natural numeric ordering (`2.flac` before `10.flac`) and a bounded file cap.
    for raw in &payload.paths {
        let unc = crate::paths::to_unc_path(raw);
        let disp = crate::paths::display_path(&unc.to_string_lossy());
        if unc.is_file() {
            let is_audio = unc
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| {
                    let low = e.to_ascii_lowercase();
                    shell_menu::CONTEXT_AUDIO_EXTS.iter().any(|x| *x == low)
                })
                .unwrap_or(false);
            if is_audio {
                raw_audio_paths.push(disp);
            } else {
                unmatched_paths.push(disp);
            }
        } else if unc.is_dir() {
            let mut dir_paths: Vec<String> = Vec::new();
            for entry in WalkDir::new(&unc).follow_links(false).into_iter().filter_map(|e| e.ok()) {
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
                if is_audio {
                    dir_paths.push(crate::paths::display_path(&p.to_string_lossy()));
                    if dir_paths.len() >= MAX_SHELL_DIR_WALK_FILES {
                        break;
                    }
                }
            }
            dir_paths.sort_by(|a, b| shell_menu::natural_cmp(a, b));
            if dir_paths.is_empty() {
                unmatched_paths.push(disp);
            } else {
                raw_audio_paths.extend(dir_paths);
            }
        } else {
            unmatched_paths.push(disp);
        }
    }

    let mut track_ids = Vec::new();
    let mut external_tracks = Vec::new();
    for p in raw_audio_paths {
        if let Some(id) = lookup_catalog_id_by_path(state, &p) {
            track_ids.push(id);
        } else if let Some(ext) = state.resolve_external_locator(&p) {
            track_ids.push(ext.id.clone());
            external_tracks.push(ext);
        } else {
            let ext = build_external_track(&p);
            track_ids.push(ext.id.clone());
            if let Ok(mut map) = state.external_tracks.lock() {
                map.insert(ext.id.clone(), ext.clone());
            }
            external_tracks.push(ext);
        }
    }

    ResolvedShellOpen {
        action: payload.action.clone(),
        track_ids,
        external_tracks,
        unmatched_paths,
    }
}

#[tauri::command]
pub fn get_shell_menu_status() -> ShellMenuStatus {
    let cfg = crate::config::get();
    shell_menu::get_status(cfg.context_menu_enabled)
}

#[tauri::command]
pub fn set_shell_menu_enabled(enabled: bool) -> R<ShellMenuStatus> {
    let st = shell_menu::set_enabled(enabled)?;
    let mut cfg = crate::config::get();
    cfg.context_menu_enabled = st.enabled;
    let _ = crate::config::save(cfg);
    Ok(st)
}

#[tauri::command]
pub fn drain_shell_ingress(state: State<'_, AppState>) -> Vec<ResolvedShellBatch> {
    let entries = state.shell_ingress.take_all();
    entries
        .into_iter()
        .map(|entry| ResolvedShellBatch {
            seq: entry.seq,
            resolved: resolve_shell_open_inner(&state, &entry.payload),
        })
        .collect()
}
