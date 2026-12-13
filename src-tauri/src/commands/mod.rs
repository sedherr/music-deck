//! Tauri IPC surface + engine event forwarding.
//!
//! `AppState` and shared helpers live here; each submodule holds one area's `#[tauri::command]`s
//! and is glob re-exported so `main.rs` keeps registering them as `commands::name`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::ipc::Response;
use tauri::{AppHandle, Manager, State};
use crate::ipc_events::EmitEvent;

use crate::audio::engine::{is_ephemeral_pack_id, EngineCmd, EngineEvent, EngineHandle, EngineStatus, PlayableTrack};
use crate::audio::radio::{
    plan_arc_sqlite, PreparedDeckTrack, RadioArcItem, RadioDeckAction, RadioParams, RadioStatePayload,
};
use crate::core_client::{CoreClient, CoreStatus, SearchHit};
use crate::db::catalog::{Catalog, Track, UmapPoint};
use crate::db::playlists::{self, PlaylistDetail, PlaylistMutationOp, PlaylistMutationResult, PlaylistSummary};
use crate::db::projection::{self, BulkSelectionSummary, LibraryProjection, ProjectionMeta, ProjectionQuery};
use crate::db::taste::{self, TasteProfile};
use crate::db::taste_head::MdthTasteHead;
use crate::db::telemetry::{OmakasePick, Telemetry, WantlistItem};
use crate::db::vector_sidecar::MdvcIndex;
use crate::file_ops::{self, MoveExecuteResult, MovePreviewResult};
use crate::paths::{catalog_db, index_root, telemetry_db};
use crate::scout::{self, PreviewResolved, RabbitHoleInput, ScoutRefreshInput, ScoutSnapshot};
use crate::shell_menu::{self, ShellIngress, ShellMenuStatus, ShellOpenPayload};

type R<T> = Result<T, String>;

pub struct AppState {
    pub catalog: Mutex<Option<Catalog>>,
    pub telemetry: Mutex<Option<Telemetry>>,
    pub engine: EngineHandle,
    pub core: CoreClient,
    pub log: Mutex<Vec<LogEntry>>,
    pub scout_busy: AtomicBool,
    pub last_scout_seeds: Mutex<std::collections::HashSet<String>>,
    pub shell_ingress: Arc<ShellIngress>,
    pub path_index: Mutex<Option<std::collections::HashMap<String, String>>>,
    pub external_tracks: Mutex<std::collections::HashMap<String, Track>>,
    pub radio_intent_gen: AtomicU64,
    pub active_move: Mutex<Option<(String, Arc<AtomicBool>)>>,
    pub projection: Mutex<LibraryProjection>,
    pub vector_sidecar: Mutex<Option<Arc<MdvcIndex>>>,
    pub taste_head: Mutex<Option<MdthTasteHead>>,
    pub last_observed_track_id: Mutex<Option<String>>,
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
            projection: Mutex::new(LibraryProjection::default()),
            vector_sidecar: Mutex::new(None),
            taste_head: Mutex::new(None),
            last_observed_track_id: Mutex::new(None),
        };
        if let Err(e) = st.with_catalog(|_| Ok(())) {
            st.push_log("catalog", &e);
        }
        if let Err(e) = st.with_telemetry(|_| Ok(())) {
            st.push_log("telemetry", &e);
        }
        st
    }

    /// Lazily loads `vectors_v1.bin` (read-only in `index_root`) and `taste_head_v1.bin`
    /// (writable app data dir next to `telemetry.sqlite`) when present on disk.
    pub fn get_or_load_vector_sidecar(&self) -> Option<Arc<MdvcIndex>> {
        if let Ok(guard) = self.vector_sidecar.lock() {
            if let Some(ref idx) = *guard {
                return Some(idx.clone());
            }
        }
        let sidecar_path = std::path::PathBuf::from(index_root()).join("vectors_v1.bin");
        if !sidecar_path.is_file() {
            return None;
        }
        match MdvcIndex::open(&sidecar_path) {
            Ok(idx) => {
                let arc = Arc::new(idx);
                if let Ok(mut proj) = self.projection.lock() {
                    proj.bind_sidecar_ids(arc.slot_ids().to_vec());
                }
                if let Ok(mut guard) = self.vector_sidecar.lock() {
                    *guard = Some(arc.clone());
                }
                // Load optional taste head bound to the same encoder.
                let th_path = Self::taste_head_path();
                if let Some(p) = th_path.filter(|p| p.is_file()) {
                    if let Ok(head) = MdthTasteHead::load(&p) {
                        if head.encoder_id_blake3 == arc.encoder_id_blake3() {
                            if let Ok(mut th_guard) = self.taste_head.lock() {
                                *th_guard = Some(head);
                            }
                        }
                    }
                }
                Some(arc)
            }
            Err(e) => {
                self.push_log("sidecar", &e);
                None
            }
        }
    }

    pub fn taste_head_path() -> Option<std::path::PathBuf> {
        std::path::PathBuf::from(telemetry_db())
            .parent()
            .map(|p| p.join("taste_head_v1.bin"))
    }

    pub fn taste_head_file_bytes() -> u64 {
        Self::taste_head_path()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    /// Ensures `self.taste_head` is initialized (loading `taste_head_v1.bin` when present and
    /// encoder-matched, or creating a fresh head bound to the active sidecar encoder).
    pub fn ensure_taste_head_loaded(&self) {
        let sidecar = self.get_or_load_vector_sidecar();
        let sidecar_enc = sidecar.as_ref().map(|s| s.encoder_id_blake3());
        if let Ok(mut guard) = self.taste_head.lock() {
            if let Some(ref existing) = *guard {
                if sidecar_enc.map_or(true, |e| existing.encoder_id_blake3 == e) {
                    return;
                }
            }
            if let Some(p) = Self::taste_head_path().filter(|p| p.is_file()) {
                if let Ok(loaded) = MdthTasteHead::load(&p) {
                    if sidecar_enc.map_or(true, |e| loaded.encoder_id_blake3 == e) {
                        *guard = Some(loaded);
                        return;
                    }
                }
            }
            *guard = Some(MdthTasteHead::new(sidecar_enc.unwrap_or([0u8; 32])));
        }
    }

    pub fn persist_taste_head(&self, head: &MdthTasteHead) -> R<usize> {
        let Some(path) = Self::taste_head_path() else {
            return Err("taste head path unavailable".into());
        };
        head.save(&path)
    }

    pub fn resolve_track_anchor_vec(&self, track_id: &str) -> Option<[f32; crate::db::vector_sidecar::MDVC_DIM]> {
        let sidecar = self.get_or_load_vector_sidecar()?;
        let _ = self.ensure_projection_loaded();
        let slot = self.projection.lock().ok().and_then(|proj| {
            let bridge = proj.sidecar_bridge()?;
            let dense = proj.dense_id(track_id)?;
            bridge.proj_to_slot(crate::db::smart_crate::ProjDenseId(dense))
        })?;
        sidecar.read_slot_anchor_vector(slot.0).ok().flatten()
    }

    /// Applies an online preference/transition signal to `MDTH` v1 when the local vector sidecar
    /// has an anchor embedding for `track_id`, and persists `taste_head_v1.bin`.
    pub fn observe_taste_signal(
        &self,
        track_id: &str,
        prev_track_id: Option<&str>,
        reward: f32,
    ) -> Option<crate::db::taste_head::TasteHeadStatus> {
        if !reward.is_finite() {
            return None;
        }
        let emb = self.resolve_track_anchor_vec(track_id)?;
        let prev_emb = prev_track_id
            .filter(|id| *id != track_id)
            .and_then(|id| self.resolve_track_anchor_vec(id));
        self.ensure_taste_head_loaded();
        let sidecar_enc = self.get_or_load_vector_sidecar().map(|s| s.encoder_id_blake3());
        let tid_hash = crate::db::smart_crate::track_id_blake3_128(track_id);
        let mut guard = self.taste_head.lock().ok()?;
        let head = guard.as_mut()?;
        let prev_events = head.event_count;
        head.observe_event(tid_hash, &emb, prev_emb.as_ref(), reward);
        if head.event_count != prev_events {
            if let Err(e) = self.persist_taste_head(head) {
                self.push_log("taste_head", &e);
            }
        }
        Some(head.status(sidecar_enc, Self::taste_head_file_bytes()))
    }

    pub fn current_taste_head_status(&self) -> crate::db::taste_head::TasteHeadStatus {
        self.ensure_taste_head_loaded();
        let sidecar_enc = self.get_or_load_vector_sidecar().map(|s| s.encoder_id_blake3());
        let bytes = Self::taste_head_file_bytes();
        if let Ok(guard) = self.taste_head.lock() {
            if let Some(ref head) = *guard {
                return head.status(sidecar_enc, bytes);
            }
        }
        MdthTasteHead::new(sidecar_enc.unwrap_or([0u8; 32])).status(sidecar_enc, bytes)
    }

    pub fn current_local_sidecar_status(&self) -> crate::db::taste_head::LocalSidecarStatus {
        let Some(sidecar) = self.get_or_load_vector_sidecar() else {
            return crate::db::taste_head::LocalSidecarStatus {
                loaded: false,
                num_slots: 0,
                num_vecs: 0,
                hot_ram_bytes: 0,
                mapped_tracks: 0,
            };
        };
        let _ = self.ensure_projection_loaded();
        let mapped_tracks = self
            .projection
            .lock()
            .ok()
            .and_then(|p| p.sidecar_bridge().map(|b| b.mapped_count() as u32))
            .unwrap_or(0);
        let hdr = sidecar.header();
        crate::db::taste_head::LocalSidecarStatus {
            loaded: true,
            num_slots: hdr.num_slots,
            num_vecs: hdr.num_vecs,
            hot_ram_bytes: sidecar.hot_ram_bytes() as u64,
            mapped_tracks,
        }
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
        if let Ok(mut proj) = self.projection.lock() {
            proj.invalidate();
        }
    }

    pub fn load_merged_tracks(&self) -> R<Vec<Track>> {
        let (mut tracks, seeds) = self.with_catalog(|c| Ok((c.tracks()?, c.preference_seeds().unwrap_or_default())))?;
        let (counts, ratings) = self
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

    pub fn ensure_projection_loaded(&self) -> R<()> {
        let loaded = self
            .projection
            .lock()
            .map_err(|_| "projection lock poisoned".to_string())?
            .is_loaded();
        if loaded {
            return Ok(());
        }
        let tracks = self.load_merged_tracks()?;
        let mut proj = self
            .projection
            .lock()
            .map_err(|_| "projection lock poisoned".to_string())?;
        if !proj.is_loaded() {
            proj.load_tracks(tracks);
        }
        Ok(())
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

    /// Re-reads cached non-catalog tracks (`ext:` ids) for files whose tags were just written, so
    /// playlist reloads and Properties show the new tags. Entries are replaced in place (the id
    /// comes from the path), so queued `ext:` ids keep resolving.
    pub fn reprobe_external_tracks(&self, written: &[String]) {
        let keys: std::collections::HashSet<String> = written.iter().map(|p| crate::paths::compare_key(p)).collect();
        if keys.is_empty() {
            return;
        }
        if let Ok(mut map) = self.external_tracks.lock() {
            for t in map.values_mut() {
                if keys.contains(&crate::paths::compare_key(&t.path)) {
                    let fresh = build_external_track(&t.path);
                    if fresh.id == t.id {
                        *t = fresh;
                    }
                }
            }
        }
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
            l.push(LogEntry::now(source, message));
            let excess = l.len().saturating_sub(200);
            l.drain(..excess);
        }
    }
}

/// One in-memory diagnostics log line (`get_diagnostics().log`, newest last, capped at 200).
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct LogEntry {
    /// RFC 3339 UTC timestamp.
    pub at: String,
    pub source: String,
    pub message: String,
}

impl LogEntry {
    pub fn now(source: &str, message: &str) -> Self {
        Self { at: chrono::Utc::now().to_rfc3339(), source: source.to_string(), message: message.to_string() }
    }
}

fn playable(t: &Track, omakase_session: Option<String>) -> PlayableTrack {
    playable_with_mode(t, omakase_session, None)
}

fn playable_with_mode(t: &Track, omakase_session: Option<String>, listen_mode: Option<String>) -> PlayableTrack {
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
        listen_mode,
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

mod library;
mod transport;
mod discovery;
mod music_core;
mod radio;
mod events;
mod settings;
mod release_scout;
mod moves;
mod shell;

pub use library::*;
pub use transport::*;
pub use discovery::*;
pub use music_core::*;
pub use radio::*;
pub use events::*;
pub use settings::*;
pub use release_scout::*;
pub use moves::*;
pub use shell::*;

#[cfg(test)]
mod log_entry_tests {
    use super::LogEntry;
    use serde_json::json;

    /// Wire golden: `LogEntry` serialises exactly like the `json!` object it replaced (compared as
    /// JSON trees, so key order is irrelevant).
    #[test]
    fn log_entry_wire_shape_matches_previous_json() {
        let e = LogEntry { at: "2026-12-11T10:00:00+00:00".into(), source: "core".into(), message: "Ünïcode ✓".into() };
        let old = json!({ "at": "2026-12-11T10:00:00+00:00", "source": "core", "message": "Ünïcode ✓" });
        assert_eq!(serde_json::to_value(&e).unwrap(), old);
        let fresh = serde_json::to_value(LogEntry::now("s", "m")).unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(fresh["at"].as_str().unwrap()).is_ok(), "at stays RFC 3339");
    }
}
