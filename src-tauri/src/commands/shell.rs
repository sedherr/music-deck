//! Cross-OS shell context menu: resolve Explorer/Finder opens to catalog or external tracks.

use super::*;

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct ResolvedShellOpen {
    pub action: String,
    pub track_ids: Vec<String>,
    pub external_tracks: Vec<Track>,
    pub unmatched_paths: Vec<String>,
}

/// FROZEN: hashed into persisted `ext:<blake3>` track ids (saved sessions reference them), so its
/// output must never change. For comparing paths use `paths::compare_key`.
pub(super) fn norm_match_path(raw: &str) -> String {
    let d = crate::paths::display_path(raw);
    if cfg!(windows) {
        d.replace('/', "\\").to_lowercase()
    } else {
        d
    }
}

pub(super) fn build_external_track(raw_path: &str) -> Track {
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
    /// Golden values: `ext:` ids saved in sessions hash this exact material. If this fails, the
    /// change orphans every saved `ext:` reference; revert it rather than updating the test.
    #[test]
    fn norm_match_path_material_is_frozen() {
        use super::norm_match_path;
        if cfg!(windows) {
            assert_eq!(norm_match_path(r"\\?\D:\Music\Étoile\A.flac"), r"d:\music\étoile\a.flac");
            assert_eq!(norm_match_path("D:/In/B.FLAC"), r"d:\in\b.flac");
            assert_eq!(norm_match_path(r"\\?\UNC\NAS\S\c.flac"), r"\\nas\s\c.flac");
        } else {
            assert_eq!(norm_match_path("/home/u/A.flac"), "/home/u/A.flac");
        }
    }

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
        assert_eq!(crate::commands::moves::relink_restored_playlists(&mut tel, &undone).unwrap(), 1);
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

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct ResolvedShellBatch {
    pub seq: u64,
    #[serde(flatten)]
    pub resolved: ResolvedShellOpen,
}

const MAX_SHELL_DIR_WALK_FILES: usize = 5000;

pub(super) fn lookup_catalog_id_by_path(state: &AppState, raw_path: &str) -> Option<String> {
    let key = crate::paths::compare_key(raw_path);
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
