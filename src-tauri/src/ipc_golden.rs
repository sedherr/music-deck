//! Wire goldens for the IPC surface (docs/ipc-types-plan.md §6).
//!
//! Every type the UI receives (output) or sends (input) is pinned against a committed JSON file
//! in `src-tauri/fixtures/ipc-golden/`. The IPC-types migration must leave these unchanged; a
//! deliberate wire change updates the golden in the same commit and says why.
//!
//! * Compared as JSON **trees** (`serde_json::Value`), so `HashMap` iteration order can't flake.
//! * Output types: at least a `min` (every `Option` `None`, empty vecs) and a `full` (every
//!   `Option` `Some`, unicode, max-realistic numbers) case, plus one per enum variant.
//! * Input types: the JSON the UI sends (`send`) and how Rust reads it (`parsed`).
//! * Regenerate after an intended change: `UPDATE_IPC_GOLDEN=1 cargo test ipc_golden`, then
//!   review the diff of `fixtures/ipc-golden/`.

use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

fn golden_path(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures").join("ipc-golden").join(format!("{file}.json"))
}

fn updating() -> bool {
    std::env::var_os("UPDATE_IPC_GOLDEN").is_some()
}

fn check(file: &str, actual: Value) {
    let path = golden_path(file);
    if updating() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{}\n", serde_json::to_string_pretty(&actual).unwrap())).unwrap();
        return;
    }
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("missing golden {}; run UPDATE_IPC_GOLDEN=1 cargo test ipc_golden", path.display()));
    let expected: Value = serde_json::from_str(&text).expect("golden parses");
    if expected != actual {
        panic!(
            "IPC wire change in `{file}`.\n--- golden\n{}\n--- now\n{}\nIf intended: UPDATE_IPC_GOLDEN=1 cargo test ipc_golden, and explain the change in the commit.",
            serde_json::to_string_pretty(&expected).unwrap(),
            serde_json::to_string_pretty(&actual).unwrap()
        );
    }
}

/// Pins how each named case serialises.
pub fn assert_output<T: Serialize>(file: &str, cases: Vec<(&str, T)>) {
    let mut m = Map::new();
    for (name, v) in cases {
        assert!(m.insert(name.to_string(), serde_json::to_value(&v).unwrap()).is_none(), "duplicate case {name}");
    }
    check(file, Value::Object(m));
}

/// Pins how each UI-shaped JSON input is read by Rust. `parse` returns a JSON view of the result
/// (re-serialised for `Serialize` types, `{:?}` otherwise), or `{"rejected": true}`.
pub fn assert_input(file: &str, parse: impl Fn(Value) -> Value, cases: Vec<(&str, Value)>) {
    let mut m = Map::new();
    for (name, send) in cases {
        let parsed = parse(send.clone());
        assert!(m.insert(name.to_string(), json!({ "send": send, "parsed": parsed })).is_none(), "duplicate case {name}");
    }
    check(&format!("{file}.input"), Value::Object(m));
}

/// `parse` for types that are both `Deserialize` and `Serialize`.
pub fn via_serde<T: DeserializeOwned + Serialize>(v: Value) -> Value {
    match serde_json::from_value::<T>(v) {
        Ok(t) => serde_json::to_value(t).unwrap(),
        // Only *that* it is rejected is pinned; serde's wording may change between versions.
        Err(_) => json!({ "rejected": true }),
    }
}

/// Types serialised only inside another type: covered by the named parent golden. Checked by
/// `ipc_bindings::every_binding_has_a_golden`; keep it to real nesting, not to skip a golden.
#[allow(dead_code)]
const NESTED_COVERAGE: &[(&str, &str)] = &[
    ("MovedPair", "move_execute_result"),
    ("RadioArcItem", "radio_state"),
    ("RadioPlayedItem", "radio_state"),
    ("AudioPositionEvent", "audio_position_event"),
    ("TrackStartedEvent", "audio_track_started_event"),
    ("TrackEndedEvent", "audio_track_ended_event"),
    ("ReleaseCandidate", "tag_search_response"),
    ("ReleaseTrack", "release_detail"),
    ("MatchedTrack", "tag_preview"),
    ("FieldChange", "tag_preview"),
    ("TagPreviewFile", "tag_preview"),
    ("TasteSeed", "taste_profile"),
    ("InspectedTrackProperties", "track_properties_report"),
    ("RadioCrate", "radio_crates"),
    ("ResolvedShellOpen", "resolved_shell_batch"),
    ("RadioCohortCrate", "radio_crates"),
];

// ----------------------------------------------------------------------------- shared fixtures

pub fn track_min() -> crate::db::catalog::Track {
    crate::db::catalog::Track {
        id: "t1".into(),
        path: r"D:\Music\a.flac".into(),
        title: String::new(),
        artist: String::new(),
        album: String::new(),
        album_artist: None,
        track_no: None,
        year: None,
        genre: None,
        scene: None,
        label: None,
        moniker: None,
        creator: None,
        duration_ms: None,
        sample_rate: None,
        bit_depth: None,
        channels: None,
        codec: None,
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

pub fn track_full() -> crate::db::catalog::Track {
    crate::db::catalog::Track {
        id: "sha256:ab12".into(),
        path: r"\\?\UNC\nas\share\Étoile\Ça 漢字 🎧.flac".into(),
        title: "Ça 漢字 🎧".into(),
        artist: "Björk".into(),
        album: "Début".into(),
        album_artist: Some("Various".into()),
        track_no: Some(12),
        year: Some(1993),
        genre: Some("Electronic".into()),
        scene: Some("Bristol".into()),
        label: Some("One Little Indian".into()),
        moniker: Some("m".into()),
        creator: Some("c".into()),
        // 10 h; cue samples at 384 kHz over 10 h, the largest realistic integers on the wire.
        duration_ms: Some(36_000_000),
        sample_rate: Some(384_000),
        bit_depth: Some(32),
        channels: Some(8),
        codec: Some("flac".into()),
        bpm: Some(174.5),
        musical_key: Some("8A".into()),
        dr: Some(11.0),
        rg_track_gain: Some(-7.25),
        rg_track_peak: Some(0.988),
        cue_start_sample: Some(0),
        cue_end_sample: Some(13_824_000_000),
        script_variants_json: Some(r#"{"latn":"Ca"}"#.into()),
        atlas_id: Some(3),
        atlas_uv: Some([0.0, 0.25, 0.125, 0.125]),
        taste_prior: Some(0.75),
        release_id: Some("mbid-1".into()),
        nearest_neg_pole_sim: Some(-0.5),
        catalog_number: Some("TPLP 31".into()),
        discogs_release_id: Some(30_000_000),
        play_count: 42,
        rating: Some(4.5),
    }
}

/// Today non-finite floats serialise as `null` (plan §4.7). Step 4 fixes the sources; this case
/// documents the current wire until then.
pub fn track_nonfinite() -> crate::db::catalog::Track {
    let mut t = track_min();
    t.bpm = Some(f64::NAN);
    t.rg_track_peak = Some(f64::INFINITY);
    t.atlas_uv = Some([f64::NAN, 0.0, 1.0, 1.0]);
    t
}

/// Every fixture file must be referenced from this module, so stale goldens can't linger.
#[test]
fn every_golden_file_is_referenced() {
    let src = include_str!("ipc_golden.rs");
    let dir = golden_path("x").parent().unwrap().to_path_buf();
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().trim_end_matches(".json").trim_end_matches(".input").to_string();
        assert!(src.contains(&format!("\"{name}\"")), "unreferenced golden {name}.json");
    }
}

// ============================================================================ slice 1: library,
// playlists, config

mod library_playlists_config {
    use super::*;
    use crate::config::{AppConfig, CatalogMode};
    use crate::db::catalog::UmapPoint;
    use crate::db::playlists::*;
    use crate::db::telemetry::RecentPlayItem;

    #[test]
    fn track() {
        assert_output("track", vec![("min", track_min()), ("full", track_full()), ("nonfinite", track_nonfinite())]);
    }

    #[test]
    fn umap_point() {
        assert_output(
            "umap_point",
            vec![
                ("min", UmapPoint { id: "t1".into(), x: 0.0, y: 0.0, z: 0.0 }),
                // f32 values that are exact in binary, so the f32->f64 widening is stable.
                ("full", UmapPoint { id: "sha256:ab12".into(), x: -1.5, y: 0.25, z: 1024.0 }),
            ],
        );
    }

    #[test]
    fn recent_play_item() {
        assert_output(
            "recent_play_item",
            vec![
                (
                    "min",
                    RecentPlayItem {
                        track_id: "t1".into(),
                        started_at: "2026-12-11T10:00:00Z".into(),
                        listen_mode: String::new(),
                        listened_ms: 0,
                        completion_ratio: 0.0,
                    },
                ),
                (
                    "full",
                    RecentPlayItem {
                        track_id: "ext:9f86d081".into(),
                        started_at: "2026-12-11T10:00:00.123+01:00".into(),
                        listen_mode: "radio".into(),
                        listened_ms: 36_000_000,
                        completion_ratio: 0.875,
                    },
                ),
            ],
        );
    }

    fn caps(all: bool) -> PlaylistCapabilities {
        PlaylistCapabilities {
            can_reorder: all,
            can_append: all,
            can_remove: all,
            can_rename: all,
            can_delete: all,
            can_hide: all,
            can_reset: all,
        }
    }

    fn summary_min() -> PlaylistSummary {
        PlaylistSummary {
            id: "p1".into(),
            name: String::new(),
            source_kind: "native".into(),
            mode: "native".into(),
            source_status: "native".into(),
            hidden: false,
            revision: 0,
            item_count: 0,
            unresolved_count: 0,
            capabilities: caps(false),
        }
    }

    fn summary_full() -> PlaylistSummary {
        PlaylistSummary {
            id: "fb2k:Late Night Screw".into(),
            name: "Late Night Screw ✓".into(),
            source_kind: "fb2k".into(),
            mode: "live_import".into(),
            source_status: "source_changed".into(),
            hidden: true,
            revision: 9_007,
            item_count: 18_087,
            unresolved_count: 3,
            capabilities: caps(true),
        }
    }

    fn entry_min() -> PlaylistEntry {
        PlaylistEntry {
            entry_id: "e1".into(),
            ordinal: 0,
            locator: r"D:\Music\a.flac".into(),
            cue_locator: None,
            track_id: None,
            resolution: "missing".into(),
            display_name: String::new(),
            added_at: "2026-12-11T10:00:00Z".into(),
        }
    }

    fn entry_full() -> PlaylistEntry {
        PlaylistEntry {
            entry_id: "e2".into(),
            ordinal: 17,
            locator: r"\\?\D:\Music\Étoile\album.cue".into(),
            cue_locator: Some("cue://album.cue#3".into()),
            track_id: Some("sha256:ab12".into()),
            resolution: "catalog".into(),
            display_name: "Ça 漢字 🎧".into(),
            added_at: "2026-12-11T10:00:00.5+01:00".into(),
        }
    }

    #[test]
    fn playlist_summary() {
        assert_output("playlist_summary", vec![("min", summary_min()), ("full", summary_full())]);
    }

    #[test]
    fn playlist_entry() {
        assert_output("playlist_entry", vec![("min", entry_min()), ("full", entry_full())]);
    }

    #[test]
    fn playlist_detail() {
        assert_output(
            "playlist_detail",
            vec![
                ("min", PlaylistDetail { summary: summary_min(), entries: vec![], extra_tracks: vec![] }),
                (
                    "full",
                    PlaylistDetail {
                        summary: summary_full(),
                        entries: vec![entry_min(), entry_full()],
                        extra_tracks: vec![track_full()],
                    },
                ),
            ],
        );
    }

    #[test]
    fn playlist_mutation_result() {
        assert_output(
            "playlist_mutation_result",
            vec![
                (
                    "min",
                    PlaylistMutationResult {
                        playlist_id: "p1".into(),
                        revision: 0,
                        operation_id: None,
                        inserted_count: 0,
                        skipped_count: 0,
                        removed_count: 0,
                        moved_count: 0,
                        inserted_entry_ids: vec![],
                        summary: None,
                        entries: vec![],
                        extra_tracks: vec![],
                    },
                ),
                (
                    "full",
                    PlaylistMutationResult {
                        playlist_id: "p1".into(),
                        revision: 12,
                        operation_id: Some("op-1".into()),
                        inserted_count: 3,
                        skipped_count: 1,
                        removed_count: 2,
                        moved_count: 4,
                        inserted_entry_ids: vec!["e-7".into(), "e-8".into(), "e-9".into()],
                        summary: Some(summary_full()),
                        entries: vec![entry_full()],
                        extra_tracks: vec![track_min()],
                    },
                ),
            ],
        );
    }

    fn config_full() -> AppConfig {
        let mut c = AppConfig::default();
        c.mode = CatalogMode::ExternalCore;
        c.library_folders = vec![r"D:\Music".into(), r"\\nas\share\Música".into()];
        c.external_index_root = Some(r"D:\Music_Index".into());
        c.core_url = Some("http://127.0.0.1:8765".into());
        c.core_dir = Some(r"C:\core".into());
        c.core_bearer_token = Some("tok".into());
        c.core_tailscale_enabled = true;
        c.core_tailscale_ip = Some("100.64.0.1".into());
        c.stems_root = Some(r"D:\Stems".into());
        c.stem_cache_cap_gb = 20;
        c.stem_gpu_cuda_enabled = true;
        c.packs_root = Some(r"D:\Packs".into());
        c.ableton_path = Some(r"C:\Ableton\Live.exe".into());
        c.global_hotkeys.insert("radio".into(), "Ctrl+Alt+R".into());
        c.check_updates = false;
        c.onboarding_completed = true;
        c.move_template = "{artist}/{year} - {album}/{track_num} {title}".into();
        c.move_to_library_enabled = true;
        c.ingest_root = Some(r"D:\Ingest".into());
        c.incoming_folders = vec![r"D:\Incoming".into()];
        c.context_menu_enabled = true;
        c
    }

    #[test]
    fn app_config() {
        assert_output("app_config", vec![("default", AppConfig::default()), ("full", config_full())]);
        assert_output("catalog_mode", vec![("standalone", CatalogMode::Standalone), ("external_core", CatalogMode::ExternalCore)]);
    }

    #[test]
    fn app_config_payload() {
        use crate::commands::AppConfigPayload;
        let payload = |config: AppConfig, b: bool| AppConfigPayload {
            config,
            platform: "windows".into(),
            app_version: "0.0.0-golden".into(),
            index_root: r"D:\Music_Index".into(),
            catalog_exists: b,
            scan_running: b,
            supports_wasapi_exclusive: b,
        };
        assert_output(
            "app_config_payload",
            vec![("min", payload(AppConfig::default(), false)), ("full", payload(config_full(), true))],
        );
    }

    // ------------------------------------------------------------------------- inputs

    #[test]
    fn playlist_item_input() {
        assert_input(
            "playlist_item_input",
            via_serde::<PlaylistItemInput>,
            vec![
                ("locator_only", json!({ "locator": r"D:\Music\a.flac" })),
                ("nulls", json!({ "locator": "a", "cue_locator": null, "track_id_hint": null })),
                ("full", json!({ "locator": "a.cue", "cue_locator": "cue://a.cue#2", "track_id_hint": "ext:9f86" })),
                ("missing_locator", json!({ "cue_locator": "x" })),
            ],
        );
    }

    #[test]
    fn playlist_mutation_op() {
        let item = json!({ "locator": "a.flac" });
        assert_input(
            "playlist_mutation_op",
            via_serde::<PlaylistMutationOp>,
            vec![
                ("append", json!({ "op": "append", "items": [item] })),
                ("append_skip", json!({ "op": "append", "items": [item], "skip_existing": true })),
                ("append_before", json!({ "op": "append", "items": [item], "before_entry_id": "e-2" })),
                ("remove", json!({ "op": "remove", "entry_ids": ["e1", "e2"] })),
                ("move_to_end", json!({ "op": "move", "entry_ids": ["e1"], "before_entry_id": null })),
                ("move_before_omitted", json!({ "op": "move", "entry_ids": ["e1"] })),
                ("move_before", json!({ "op": "move", "entry_ids": ["e1"], "before_entry_id": "e3" })),
                ("permanent_sort", json!({ "op": "permanent_sort", "ordered_entry_ids": ["e2", "e1"] })),
                ("rename", json!({ "op": "rename", "name": "Ça ✓" })),
                ("set_hidden", json!({ "op": "set_hidden", "hidden": true })),
                ("delete", json!({ "op": "delete" })),
                ("reset", json!({ "op": "reset" })),
                ("undo", json!({ "op": "undo", "operation_id": "op-1" })),
                ("unknown_op", json!({ "op": "explode" })),
                ("camel_case_rejected", json!({ "op": "permanentSort", "orderedEntryIds": [] })),
            ],
        );
    }

    #[test]
    fn app_config_input() {
        let full = serde_json::to_value(config_full()).unwrap();
        assert_input(
            "app_config",
            via_serde::<AppConfig>,
            vec![
                // An old or hand-edited config.json, and partial saves, fill from defaults.
                ("empty", json!({})),
                ("partial", json!({ "library_folders": [r"D:\Music"], "onboarding_completed": true })),
                ("full_roundtrip", full),
                ("unknown_field_ignored", json!({ "check_updates": false, "future_field": 1 })),
            ],
        );
    }
}

// ============================================================================ slice 2: audio,
// radio, events

mod audio_radio_events {
    use super::*;
    use crate::audio::engine::EngineStatus;
    use crate::audio::radio::{
        RadioArcItem, RadioDeckAction, RadioDeckSnapshot, RadioParams, RadioPlayedItem, RadioStatePayload,
    };

    /// One arc item as `music_core/server/radio.py::_make_item` emits it (incl. the extra
    /// `cosine_sim` / `beat_regularity` keys Rust ignores).
    pub(super) fn core_arc_item() -> Value {
        json!({
            "track_id": "sha256:ab12", "title": "Ça 🎧", "artist": "Björk", "album": "Début",
            "bpm": 140.0, "pitch_pct": -12.5, "half_time": false, "effective_bpm": 122.5,
            "base_key": "8A", "shifted_key": "6A", "delta_camelot": 2, "fold_mode": "start",
            "cue_in_ms": 500, "cue_out_ms": 300_000, "lufs_integrated": -9.5,
            "is_5star": true, "is_unheard": false, "needs_bumper": true,
            "cosine_sim": 0.87654, "beat_regularity": null, "transition_style": "cut"
        })
    }
    use crate::commands::{position_payload, track_ended_payload, track_started_payload, StemCacheStats};

    fn engine_full() -> EngineStatus {
        EngineStatus {
            playing: true,
            track_id: Some("sha256:ab12".into()),
            mode: "Bit-Perfect".into(),
            codec: Some("flac".into()),
            lossless: true,
            sample_rate: Some(384_000),
            bit_depth: Some(32),
            channels: Some(8),
            container: Some("32/24".into()),
            device: Some("Speakers (Realtek®)".into()),
            preferred_device: Some("DAC ✓".into()),
            dac_locked: true,
            volume: 0.75,
            pitch: -8.5,
            position_ms: 35_999_999,
            duration_ms: Some(36_000_000),
            note: Some("Ça".into()),
            omakase_session: Some("om-1".into()),
            stem_status: Some("ready".into()),
        }
    }

    #[test]
    fn engine_status() {
        let mut nonfinite = EngineStatus::default();
        nonfinite.pitch = f32::NAN; // plan §4.7: `SetPitch` can store NaN today; it reaches the UI as null.
        assert_output("engine_status", vec![("min", EngineStatus::default()), ("full", engine_full()), ("nonfinite", nonfinite)]);
    }

    #[test]
    fn stem_cache_stats() {
        assert_output(
            "stem_cache_stats",
            vec![
                ("min", StemCacheStats { path: String::new(), bytes: 0, cap_bytes: 0, file_count: 0 }),
                (
                    "full",
                    StemCacheStats {
                        path: r"\\?\D:\Stems\Ça".into(),
                        bytes: 4_000_000_000_000,
                        cap_bytes: 8_000_000_000_000,
                        file_count: 120_000,
                    },
                ),
            ],
        );
    }

    #[test]
    fn spectrum_media_key_error_events() {
        // `audio://spectrum` (Vec<f32>), `audio://media-key` and `audio://error` (String) payloads.
        assert_output("spectrum_event", vec![("empty", vec![]), ("bands", vec![0.0f32, 0.5, 1.0, 0.25])]);
        assert_output(
            "media_key_event",
            vec![("next", "next".to_string()), ("previous", "previous".to_string()), ("toggle", "toggle".to_string())],
        );
    }

    #[test]
    fn playback_events() {
        assert_output(
            "audio_position_event",
            vec![
                ("min", position_payload("t1", 0, None)),
                ("full", position_payload("ext:9f86", 35_999_999, Some(36_000_000))),
            ],
        );
        assert_output(
            "audio_track_started_event",
            vec![
                ("min", track_started_payload(0, "t1", &None, &None, "Shared", &None)),
                (
                    "full",
                    track_started_payload(9_007, "sha256:ab12", &Some("Ça 🎧".into()), &Some("Björk".into()), "32f DJ", &Some("om-1".into())),
                ),
            ],
        );
        assert_output(
            "audio_track_ended_event",
            vec![
                ("min", track_ended_payload(0, "t1", 0, 0, false)),
                ("full", track_ended_payload(9_007, "sha256:ab12", 35_999_999, 36_000_000, true)),
            ],
        );
    }

    fn params_full() -> RadioParams {
        RadioParams {
            station: "screw".into(),
            crate_type: "scene".into(),
            crate_value: Some("Houston".into()),
            seed_track_id: Some("sha256:ab12".into()),
            seed_query: Some("slow ✓".into()),
            screw_bias_pct: -25.0,
            arc_drift: 0.5,
            anchor_gravity: 0.25,
            unheard_ratio: 0.125,
            bumper_mode: "occasional".into(),
            auto_chop: true,
        }
    }

    fn deck_full() -> RadioDeckSnapshot {
        RadioDeckSnapshot {
            track_id: Some("sha256:ab12".into()),
            title: "Ça 🎧".into(),
            artist: "Björk".into(),
            album: "Début".into(),
            base_bpm: 140.0,
            effective_bpm: 70.5,
            pitch_pct: -33.0,
            half_time: true,
            base_key: "8A".into(),
            shifted_key: "3A".into(),
            semitones: -7,
            position_ms: 1_000,
            duration_ms: 36_000_000,
            cue_in_ms: 500,
            cue_out_ms: 35_000_000,
            hold: true,
            is_5star: true,
            is_unheard: true,
            next_chop_ms: Some(2_000),
        }
    }

    #[test]
    fn radio_params_and_state() {
        assert_output("radio_params", vec![("default", RadioParams::default()), ("full", params_full())]);
        assert_output("radio_deck_snapshot", vec![("min", RadioDeckSnapshot::default()), ("full", deck_full())]);
        let full = RadioStatePayload {
            active: true,
            playing: true,
            planner: "clap_beam".into(),
            params: params_full(),
            deck_a: deck_full(),
            deck_b: RadioDeckSnapshot::default(),
            active_deck: crate::audio::radio::DeckId::B,
            auto_mix: true,
            chop_active: true,
            chop_pattern: Some("stutter".into()),
            chop_delay_ms: 250,
            chop_seq: 7,
            peaks_seq: 9,
            crossfader: 0.5,
            bass_owner: "A".into(),
            lufs_out: -14.0,
            limiter_gr_db: -1.25,
            vocal_clash: 0.125,
            queue: vec![serde_json::from_value(core_arc_item()).unwrap()],
            played: vec![RadioPlayedItem {
                track_id: "t0".into(),
                title: "Prev".into(),
                artist: "A".into(),
                album: "B".into(),
                effective_bpm: 70.5,
                pitch_pct: -33.0,
                shifted_key: "3A".into(),
                is_5star: false,
            }],
        };
        let mut nonfinite = RadioStatePayload::default();
        nonfinite.crossfader = f32::NAN; // plan §4.7 (SetCrossfader clamps without is_finite)
        assert_output("radio_state", vec![("min", RadioStatePayload::default()), ("full", full), ("nonfinite", nonfinite)]);
    }

    // ------------------------------------------------------------------------- inputs

    #[test]
    fn radio_params_input() {
        let full = serde_json::to_value(params_full()).unwrap();
        assert_input(
            "radio_params",
            via_serde::<RadioParams>,
            vec![
                // `radio_start(params?: Partial<RadioParams>)`: partial objects fill from defaults.
                ("empty", json!({})),
                ("partial", json!({ "station": "screw", "auto_chop": true })),
                ("full_roundtrip", full),
                ("wrong_type_rejected", json!({ "arc_drift": "high" })),
            ],
        );
    }

    #[test]
    fn radio_deck_action_input() {
        // Deserialize-only, so the parsed form is pinned through `Debug`.
        let debug = |v: Value| match serde_json::from_value::<RadioDeckAction>(v) {
            Ok(a) => json!(format!("{a:?}")),
            Err(_) => json!({ "rejected": true }),
        };
        assert_input(
            "radio_deck_action",
            debug,
            vec![
                ("set_pitch", json!({ "action": "set_pitch", "deck": "A", "pitch_pct": -8.5 })),
                ("toggle_half_time", json!({ "action": "toggle_half_time", "deck": "B" })),
                ("toggle_hold_a", json!({ "action": "toggle_hold_a" })),
                ("toggle_hold", json!({ "action": "toggle_hold", "deck": "A" })),
                ("set_crossfader", json!({ "action": "set_crossfader", "value": 0.5 })),
                ("set_crossfader_overflow", json!({ "action": "set_crossfader", "value": 1e40 })),
                ("set_auto_mix", json!({ "action": "set_auto_mix", "enabled": true })),
                ("set_auto_chop", json!({ "action": "set_auto_chop", "enabled": false })),
                ("seek_deck", json!({ "action": "seek_deck", "deck": "B", "position_ms": 36_000_000 })),
                ("set_bass_owner", json!({ "action": "set_bass_owner", "deck": "B" })),
                ("trigger_chop_no_beats", json!({ "action": "trigger_chop" })),
                ("trigger_chop", json!({ "action": "trigger_chop", "beats": 2.0 })),
                ("drop_next", json!({ "action": "drop_next" })),
                ("reroll_b", json!({ "action": "reroll_b" })),
                ("reroll_cued", json!({ "action": "reroll_cued" })),
                ("dislike_cut_no_track", json!({ "action": "dislike_cut" })),
                ("dislike_cut", json!({ "action": "dislike_cut", "track_id": "sha256:ab12" })),
                ("eject_queue", json!({ "action": "eject_queue", "index": 3 })),
                ("unknown_deck_accepted", json!({ "action": "toggle_hold", "deck": "C" })),
                ("negative_index_rejected", json!({ "action": "eject_queue", "index": -1 })),
                ("unknown_action_rejected", json!({ "action": "self_destruct" })),
            ],
        );
    }

    /// Dual producer (plan §6): `music-core` `POST /v1/radio/plan-arc` items, shaped like
    /// `music_core/server/radio.py::_make_item`, must deserialize into `RadioArcItem`; one bad item
    /// makes `plan_arc_with_fallback` use the Rust planner for the whole arc (now logged). Core
    /// sends `artist`, `album` and `lufs_integrated` via `row.get(...)`, so they can be `null`: the
    /// `nullable_*` cases pin that they read as `""` / `-14.0` (plan §14.4 W1, was drift D1).
    #[test]
    fn music_core_radio_arc_item_input() {
        let item = core_arc_item;
        let with = |k: &str, v: Value| {
            let mut i = item();
            i[k] = v;
            i
        };
        let mut no_style = item();
        no_style.as_object_mut().unwrap().remove("transition_style");
        assert_input(
            "music_core_radio_arc_item",
            via_serde::<RadioArcItem>,
            vec![
                ("core_item", item()),
                ("no_transition_style_defaults_blend", no_style),
                ("nullable_artist", with("artist", Value::Null)),
                ("nullable_album", with("album", Value::Null)),
                ("nullable_lufs", with("lufs_integrated", Value::Null)),
            ],
        );
    }

    /// `list_radio_crates`, offline fallback shape (built from the catalog): scenes and labels have
    /// no `unheard_count`, cohorts always do.
    #[test]
    fn radio_crates() {
        use crate::db::catalog::{RadioCohortCrate, RadioCrate, RadioCrates};
        let c = |id: &str, n: i64| RadioCrate { id: id.into(), label: format!("{id} ✦"), count: n, unheard_count: None, extra: Default::default() };
        check(
            "radio_crates",
            json!({
                "empty": RadioCrates { scenes: vec![], labels: vec![], cohorts: vec![] },
                "fallback": RadioCrates {
                    scenes: vec![c("uk-bass", 412)],
                    labels: vec![c("Hyperdub", 88)],
                    cohorts: vec![RadioCohortCrate { id: "2026-11-30".into(), label: "2026-11-30".into(), count: 40, unheard_count: 12, extra: Default::default() }],
                },
            }),
        );
    }

    /// Dual producer: `music-core` `GET /v1/radio/crates`, shaped exactly like
    /// `music_core/server/radio.py::list_radio_crates`. It must parse into `RadioCrates` and come
    /// back out unchanged (its extra fields pass through), so typing the command changed nothing
    /// for the online path. A response that doesn't parse now falls back to the catalog (logged).
    #[test]
    fn music_core_radio_crates_input() {
        let core = || {
            json!({
                "scenes": [{ "id": "uk-bass", "label": "UK Bass", "count": 412, "unheard_count": 97,
                              "scene_id": "uk-bass", "display_name": "UK Bass", "total": 412, "unheard": 97 }],
                "labels": [{ "id": "Hyperdub", "label": "Hyperdub", "count": 88, "unheard_count": 3,
                              "label_id": 17, "name": "Hyperdub", "total": 88, "unheard": 3 }],
                "cohorts": [{ "id": "2026-11-30", "label": "2026-11-30", "count": 40, "unheard_count": 12,
                               "cohort": "2026-11-30", "total": 40, "unheard": 12 }],
            })
        };
        let parsed = via_serde::<crate::db::catalog::RadioCrates>(core());
        assert_eq!(parsed, core(), "the online path must reach the UI unchanged");
        let mut no_cohort_unheard = core();
        no_cohort_unheard["cohorts"][0].as_object_mut().unwrap().remove("unheard_count");
        let mut numeric_id = core();
        numeric_id["scenes"][0]["id"] = json!(7);
        assert_input(
            "music_core_radio_crates",
            via_serde::<crate::db::catalog::RadioCrates>,
            vec![
                ("core_response", core()),
                ("empty", json!({ "scenes": [], "labels": [], "cohorts": [] })),
                ("cohort_without_unheard_count_rejected", no_cohort_unheard),
                ("numeric_id_rejected", numeric_id),
            ],
        );
    }

    /// W1: a whole plan-arc response. A bad item is now an error the fallback logs, not a silent drop.
    #[test]
    fn music_core_plan_arc_response() {
        use crate::audio::radio::parse_core_arc;
        let mut nulls = core_arc_item();
        nulls["artist"] = Value::Null;
        nulls["lufs_integrated"] = Value::Null;
        let (planner, arc) = parse_core_arc(&json!({ "planner": "clap_beam_v2", "arc": [core_arc_item(), nulls] }))
            .unwrap()
            .unwrap();
        assert_eq!((planner.as_str(), arc.len()), ("clap_beam_v2", 2));
        assert_eq!((arc[1].artist.as_str(), arc[1].lufs_integrated), ("", -14.0));
        assert_eq!(parse_core_arc(&json!({ "arc": [core_arc_item()] })).unwrap().unwrap().0, "clap_beam");
        assert!(parse_core_arc(&json!({ "arc": [] })).unwrap().is_none());
        assert!(parse_core_arc(&json!({ "error": "no seed" })).unwrap().is_none());
        let mut broken = core_arc_item();
        broken.as_object_mut().unwrap().remove("track_id");
        let err = parse_core_arc(&json!({ "arc": [core_arc_item(), broken] })).unwrap_err();
        assert!(err.starts_with("music-core arc rejected:") && err.contains("track_id"), "{err}");
    }
}

// ============================================================================ slice 3: moves,
// tagger, scout, sample jar / discovery

mod moves_tagger_scout_jar {
    use super::*;

    /// Builds a `Deserialize + Serialize` fixture from UI-shaped JSON.
    fn from<T: DeserializeOwned>(v: Value) -> T {
        serde_json::from_value(v).expect("fixture parses")
    }

    // ------------------------------------------------------------------------- moves

    fn preview_item_min() -> Value {
        json!({ "source": r"D:\Incoming\a.flac", "destination": r"D:\Music\A\a.flac", "is_companion": false,
                "size_bytes": 0, "status": "ready", "reason": null })
    }

    fn preview_item_full() -> Value {
        json!({ "source": r"\\?\D:\Incoming\Étoile\cover.jpg", "destination": r"D:\Music\Björk\Début\cover.jpg",
                "is_companion": true, "size_bytes": 4_000_000_000u64, "status": "duplicate", "reason": "Ça ✓",
                "catalog_match": "sha256:ab12", "catalog_match_detail": "same audio",
                "existing_path": r"D:\Music\Björk\Début\cover.jpg", "existing_codec": "flac", "same_volume": true })
    }

    #[test]
    fn move_preview() {
        use crate::file_ops::{MovePreviewItem, MovePreviewResult};
        // `skip_serializing_if`: the `min` case must *omit* the four optional keys (not send null).
        assert_output(
            "move_preview_item",
            vec![("min", from::<MovePreviewItem>(preview_item_min())), ("full", from::<MovePreviewItem>(preview_item_full()))],
        );
        let result = |items: Vec<Value>, extra: Value| {
            let mut v = json!({ "destination_root": r"D:\Music", "template": "{artist}/{album}/{track_num} - {title}",
                                "items": items, "ready_count": 1, "conflict_count": 0, "blocked_count": 0, "total_bytes": 0 });
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            from::<MovePreviewResult>(v)
        };
        assert_output(
            "move_preview_result",
            vec![
                ("min", result(vec![], json!({}))),
                (
                    "full",
                    result(
                        vec![preview_item_min(), preview_item_full()],
                        json!({ "duplicate_count": 1, "upgrade_count": 2, "total_bytes": 8_000_000_000u64,
                                "free_bytes": 500_000_000_000u64, "same_volume": true, "required_bytes": 8_000_000_000u64,
                                "space_warning": "Only 500 GB free" }),
                    ),
                ),
                // Quota-less network/FUSE mounts can report u64::MAX: above 2^53, which JS would
                // round. Clamped to Number.MAX_SAFE_INTEGER on the wire (ipc-types-plan W3).
                ("free_bytes_u64_max", result(vec![], json!({ "free_bytes": u64::MAX }))),
            ],
        );
    }

    fn execute_full() -> Value {
        json!({ "undo_available": true, "operation_id": "op-1", "moved": 2, "skipped": 1, "failed": 1, "pruned_dirs": 3,
                "moved_pairs": [{ "from": r"D:\Incoming\a.flac", "to": r"D:\Music\Ça\a.flac" }],
                "locked_sources": [{ "from": r"D:\Incoming\b.flac", "to": r"D:\Music\b.flac" }],
                "errors": ["Access denied ✗"], "cancelled": true, "recovery_needed": true })
    }

    fn execute_min() -> Value {
        json!({ "undo_available": false, "operation_id": "", "moved": 0, "skipped": 0, "failed": 0, "pruned_dirs": 0,
                "moved_pairs": [], "locked_sources": [], "errors": [], "cancelled": false, "recovery_needed": false })
    }

    #[test]
    fn move_execute() {
        use crate::commands::MoveExecuteResponse;
        use crate::file_ops::MoveExecuteResult;
        // `undo_move_to_library` returns the bare result.
        assert_output(
            "move_execute_result",
            vec![("min", from::<MoveExecuteResult>(execute_min())), ("full", from::<MoveExecuteResult>(execute_full()))],
        );
        // `execute_move_to_library` flattens it and adds two fields.
        assert_output(
            "move_execute_response",
            vec![
                (
                    "min",
                    MoveExecuteResponse { result: from(execute_min()), moved_tracks: vec![], relinked_playlist_entries: 0 },
                ),
                (
                    "full",
                    MoveExecuteResponse {
                        result: from(execute_full()),
                        moved_tracks: vec![track_full()],
                        relinked_playlist_entries: 4,
                    },
                ),
            ],
        );
    }

    #[test]
    fn move_progress_event() {
        use crate::file_ops::MoveProgress;
        assert_output(
            "move_progress_event",
            vec![
                (
                    "min",
                    from::<MoveProgress>(json!({ "phase": "scanning", "operation_id": null, "current": 0, "total": 0, "moved": 0,
                        "skipped": 0, "failed": 0, "bytes_done": 0, "bytes_total": 0, "current_file": null, "message": "" })),
                ),
                (
                    "full",
                    from::<MoveProgress>(json!({ "phase": "copying", "operation_id": "op-1", "current": 3, "total": 10, "moved": 2,
                        "skipped": 1, "failed": 0, "bytes_done": 4_000_000_000u64, "bytes_total": 8_000_000_000u64,
                        "current_file": r"D:\Incoming\Ça.flac", "message": "Copying ✓" })),
                ),
            ],
        );
    }

    #[test]
    fn incoming_and_recycle_bin() {
        use crate::commands::IncomingScanResult;
        use crate::os_shell::RecycleBinResult;
        assert_output(
            "incoming_scan_result",
            vec![
                ("min", IncomingScanResult { folders: vec![], tracks: vec![], album_count: 0 }),
                (
                    "full",
                    IncomingScanResult { folders: vec![r"D:\Incoming".into()], tracks: vec![track_min(), track_full()], album_count: 2 },
                ),
            ],
        );
        assert_output(
            "recycle_bin_result",
            vec![
                ("min", RecycleBinResult { trashed: vec![], skipped: vec![], errors: vec![] }),
                (
                    "full",
                    RecycleBinResult {
                        trashed: vec![r"D:\Incoming\a.flac".into()],
                        skipped: vec![r"D:\Music\b.flac".into()],
                        errors: vec!["in use ✗".into()],
                    },
                ),
            ],
        );
    }

    #[test]
    fn approved_move_pair_input() {
        assert_input(
            "approved_move_pair",
            via_serde::<crate::file_ops::ApprovedMovePair>,
            vec![
                ("minimal", json!({ "source": "a.flac", "destination": "b.flac" })),
                ("full", json!({ "source": "a.flac", "destination": "b.flac", "is_companion": true, "expected_size_bytes": 1024 })),
                ("null_size", json!({ "source": "a", "destination": "b", "expected_size_bytes": null })),
                ("negative_size_rejected", json!({ "source": "a", "destination": "b", "expected_size_bytes": -1 })),
            ],
        );
    }

    // ------------------------------------------------------------------------- tagger

    fn release_full() -> Value {
        json!({ "source": "musicbrainz", "id": "mbid-1", "title": "Début", "artist": "Björk", "date": "1993-07-05",
                "label": "One Little Indian", "catalog_no": "TPLP 31", "genre": "Electronic", "style": "Trip Hop",
                "release_group_id": "rg-1", "disc_total": 2,
                "tracks": [
                    { "disc": 1, "position": 1, "title": "Human Behaviour", "artist": null, "length_ms": null, "recording_id": null },
                    { "disc": 2, "position": 12, "title": "Ça 🎧", "artist": "Björk", "length_ms": 36_000_000, "recording_id": "rec-1" }
                ] })
    }

    fn release_min() -> Value {
        json!({ "source": "discogs", "id": "1", "title": "", "artist": "", "date": null, "label": null, "catalog_no": null,
                "genre": null, "style": null, "release_group_id": null, "disc_total": 0, "tracks": [] })
    }

    #[test]
    fn tagger_outputs() {
        use crate::tagger::commands::TagSearchResponse;
        use crate::tagger::matcher::{ReleaseCandidate, ReleaseDetail};
        use crate::tagger::{TagApplyResult, TagField, TagPreview, TagUndoCandidate};
        let cand_full = from::<ReleaseCandidate>(json!({ "source": "musicbrainz", "id": "mbid-1", "title": "Début", "artist": "Björk",
            "year": "1993", "country": "GB", "label": "One Little Indian", "catalog_no": "TPLP 31", "format": "CD",
            "track_count": 12, "score": 0.875 }));
        let cand_min = from::<ReleaseCandidate>(json!({ "source": "discogs", "id": "1", "title": "", "artist": "", "year": null,
            "country": null, "label": null, "catalog_no": null, "format": null, "track_count": null, "score": 0.0 }));
        assert_output(
            "tag_search_response",
            vec![
                (
                    "min",
                    TagSearchResponse { artist: String::new(), album: String::new(), file_count: 0, candidates: vec![], discogs_enabled: false, errors: vec![] },
                ),
                (
                    "full",
                    TagSearchResponse {
                        artist: "Björk".into(),
                        album: "Début".into(),
                        file_count: 12,
                        candidates: vec![cand_full, cand_min],
                        discogs_enabled: true,
                        errors: vec!["Discogs: 429 ✗".into()],
                    },
                ),
            ],
        );
        assert_output(
            "release_detail",
            vec![("min", from::<ReleaseDetail>(release_min())), ("full", from::<ReleaseDetail>(release_full()))],
        );
        let preview_full = json!({
            "release": release_full(), "unmatched_tracks": 1,
            "files": [
                { "path": r"D:\Music\a.flac", "taggable": false, "reason": "read-only archive", "matched": null,
                  "duration_warning": false, "changes": [] },
                { "path": r"\\?\D:\Incoming\Ça.flac", "taggable": true, "reason": null,
                  "matched": { "disc": 2, "position": 12, "title": "Ça 🎧", "length_ms": 36_000_000 },
                  "duration_warning": true,
                  "changes": [ { "field": "album_artist", "current": null, "proposed": "Björk" },
                               { "field": "musicbrainz_release_group_id", "current": "old", "proposed": "rg-1" } ] }
            ] });
        assert_output(
            "tag_preview",
            vec![
                ("min", from::<TagPreview>(json!({ "release": release_min(), "files": [], "unmatched_tracks": 0 }))),
                ("full", from::<TagPreview>(preview_full)),
            ],
        );
        assert_output(
            "tag_apply_result",
            vec![
                ("min", TagApplyResult::default()),
                (
                    "full",
                    TagApplyResult {
                        operation_id: "op-1".into(),
                        applied: 10,
                        skipped: 1,
                        failed: 1,
                        undo_available: true,
                        changed_paths: vec![r"D:\Incoming\Ça.flac".into()],
                        errors: vec!["verify failed ✗".into()],
                        halted: true,
                    },
                ),
            ],
        );
        assert_output(
            "tag_undo_candidate",
            vec![
                (
                    "min",
                    TagUndoCandidate { operation_id: "op-1".into(), created_at: "2026-12-11T10:00:00Z".into(), source: None, release_label: None, paths: vec![], total_pending: 0 },
                ),
                (
                    "full",
                    TagUndoCandidate {
                        operation_id: "op-2".into(),
                        created_at: "2026-12-11T10:00:00+01:00".into(),
                        source: Some("musicbrainz".into()),
                        release_label: Some("Björk – Début".into()),
                        paths: vec![r"D:\Incoming\Ça.flac".into()],
                        total_pending: 1,
                    },
                ),
            ],
        );
        // Every TagField spelling the UI may send or receive.
        let all: Vec<(&str, TagField)> = [
            TagField::Artist, TagField::AlbumArtist, TagField::Album, TagField::Title, TagField::TrackNumber,
            TagField::TrackTotal, TagField::DiscNumber, TagField::DiscTotal, TagField::Date, TagField::Label,
            TagField::CatalogNumber, TagField::Genre, TagField::Style, TagField::MusicbrainzReleaseId,
            TagField::MusicbrainzRecordingId, TagField::MusicbrainzReleaseGroupId, TagField::DiscogsReleaseId,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, f)| (["0","1","2","3","4","5","6","7","8","9","10","11","12","13","14","15","16"][i], f))
        .collect();
        assert_output("tag_field", all);
    }

    #[test]
    fn tagger_inputs() {
        use crate::tagger::matcher::ReleaseDetail;
        use crate::tagger::TagApplyFile;
        assert_input(
            "tag_apply_file",
            via_serde::<TagApplyFile>,
            vec![
                ("empty_set", json!({ "path": "a.flac", "set": {} })),
                ("fields", json!({ "path": r"D:\Incoming\Ça.flac",
                    "set": { "album_artist": "Björk", "track_number": "12", "musicbrainz_release_id": "mbid-1" } })),
                ("unknown_field_rejected", json!({ "path": "a.flac", "set": { "albumArtist": "x" } })),
            ],
        );
        // `tagger_preview(release)` gets back the ReleaseDetail the UI received from `tagger_release`.
        assert_input(
            "release_detail",
            via_serde::<ReleaseDetail>,
            vec![("roundtrip_full", release_full()), ("roundtrip_min", release_min())],
        );
    }

    // ------------------------------------------------------------------------- scout

    fn scout_item_full() -> Value {
        json!({ "item_id": "si-1", "source": "bandcamp", "kind": "release", "artist": "Björk", "title": "Ça 🎧",
                "label": "OLI", "release_date": "2026-12-01", "cover_url": "https://x/c.jpg", "external_url": "https://x",
                "preview_url": "https://x/p.mp3", "seed_reason": "Because you play Björk", "score": 0.875,
                "fetched_at": "2026-12-11T10:00:00Z", "dismissed_at": "2026-12-11T11:00:00Z" })
    }

    fn want_full() -> Value {
        json!({ "want_id": "w-1", "artist": "Björk", "title": "Début", "label": "OLI", "release_date": "1993",
                "cover_url": "https://x/c.jpg", "external_url": "https://x", "source": "scout", "status": "acquired",
                "matched_release_id": "mbid-1", "added_at": "2026-12-01T00:00:00Z", "acquired_at": "2026-12-11T00:00:00Z" })
    }

    #[test]
    fn scout_outputs() {
        use crate::db::telemetry::{ScoutItem, ScoutMute, WantlistItem};
        use crate::scout::{PreviewResolved, ScoutSnapshot};
        let item_min = from::<ScoutItem>(json!({ "item_id": "si-0", "source": "", "kind": "", "artist": "", "title": "",
            "label": null, "release_date": null, "cover_url": null, "external_url": null, "preview_url": null,
            "seed_reason": "", "score": 0.0, "fetched_at": "", "dismissed_at": null }));
        let want_min = from::<WantlistItem>(json!({ "want_id": "w-0", "artist": "", "title": "", "label": null,
            "release_date": null, "cover_url": null, "external_url": null, "source": "", "status": "wanted",
            "matched_release_id": null, "added_at": "", "acquired_at": null }));
        let mute = from::<ScoutMute>(json!({ "kind": "artist", "name_norm": "bjork", "display_name": "Björk", "created_at": "2026-12-11T10:00:00Z" }));
        assert_output("scout_item", vec![("min", item_min.clone()), ("full", from::<ScoutItem>(scout_item_full()))]);
        assert_output("wantlist_item", vec![("min", want_min.clone()), ("full", from::<WantlistItem>(want_full()))]);
        assert_output("scout_mute", vec![("full", mute.clone())]);
        assert_output(
            "scout_snapshot",
            vec![
                ("min", ScoutSnapshot { items: vec![], wantlist: vec![], mutes: vec![], last_fetched_at: None, refreshing: false }),
                (
                    "full",
                    ScoutSnapshot {
                        items: vec![item_min, from(scout_item_full())],
                        wantlist: vec![want_min, from(want_full())],
                        mutes: vec![mute],
                        last_fetched_at: Some("2026-12-11T10:00:00Z".into()),
                        refreshing: true,
                    },
                ),
            ],
        );
        assert_output(
            "preview_resolved",
            vec![
                ("min", PreviewResolved { local_path: String::new(), track_id: String::new(), preview_url: String::new(), cover_url: None }),
                (
                    "full",
                    PreviewResolved {
                        local_path: r"C:\Temp\scout\Ça.mp3".into(),
                        track_id: "pack:scout:1".into(),
                        preview_url: "https://x/p.mp3".into(),
                        cover_url: Some("https://x/c.jpg".into()),
                    },
                ),
            ],
        );
    }

    #[test]
    fn taste_profile() {
        use crate::db::taste::{TasteProfile, TasteSeed};
        let seed = |name: &str, score: f64| TasteSeed { name: name.into(), score, plays: 42, avg_completion: 0.875, likes: 3, track_count: 12 };
        assert_output(
            "taste_profile",
            vec![
                (
                    "min",
                    TasteProfile { top_artists: vec![], top_labels: vec![], top_genres: vec![], avoided_artists: vec![], signal_source: String::new(), total_play_events: 0 },
                ),
                (
                    "full",
                    TasteProfile {
                        top_artists: vec![seed("Björk", 12.5)],
                        top_labels: vec![seed("OLI", 3.0)],
                        top_genres: vec![seed("Trip Hop", 1.0)],
                        avoided_artists: vec!["Nobody ✗".into()],
                        signal_source: "telemetry".into(),
                        total_play_events: 18_087,
                    },
                ),
                // plan §4.7: a NaN taste_prior row propagates to `score` today and arrives as null.
                (
                    "nonfinite",
                    TasteProfile { top_artists: vec![seed("X", f64::NAN)], top_labels: vec![], top_genres: vec![], avoided_artists: vec![], signal_source: String::new(), total_play_events: 0 },
                ),
            ],
        );
    }

    // ------------------------------------------------------------------------- sample jar / discovery

    #[test]
    fn discovery_outputs() {
        use crate::commands::RoulettePackSummary;
        use crate::db::telemetry::{OmakasePick, StagedRouletteItem};
        assert_output(
            "omakase_pick",
            vec![
                ("min", OmakasePick { session_id: "om-1".into(), track_id: "t1".into(), prior_score: 0.0 }),
                ("full", OmakasePick { session_id: "om-2".into(), track_id: "sha256:ab12".into(), prior_score: -0.75 }),
            ],
        );
        let staged = |start: Option<i64>, end: Option<i64>| StagedRouletteItem {
            item_id: "sr-1".into(),
            track_id: "sha256:ab12".into(),
            start_bar: 16,
            end_bar: 24,
            start_ms: start,
            end_ms: end,
            lane_hint: "drums".into(),
            created_at: "2026-12-11T10:00:00Z".into(),
        };
        assert_output("staged_roulette_item", vec![("min", staged(None, None)), ("full", staged(Some(30_000), Some(45_000)))]);
        let pack = |provenance: Value, full: bool| RoulettePackSummary {
            pack_name: if full { "Ça Pack 🎧".into() } else { String::new() },
            pack_dir: r"D:\Packs\Ça Pack".into(),
            als_path: full.then(|| r"D:\Packs\Ça Pack\set.als".into()),
            adg_path: full.then(|| r"D:\Packs\Ça Pack\rack.adg".into()),
            preview_path: full.then(|| r"D:\Packs\Ça Pack\preview.wav".into()),
            modified_ms: if full { 1_796_000_000_000 } else { 0 },
            provenance,
        };
        assert_output(
            "roulette_pack_summary",
            vec![
                ("min", pack(Value::Null, false)),
                (
                    "full",
                    pack(json!({ "lanes": [{ "lane": "drums", "track_id": "sha256:ab12", "start_ms": 30_000 }], "seed": 7 }), true),
                ),
            ],
        );
    }
}

// ============================================================================ slice 4: settings,
// diagnostics, shell, core

mod settings_diagnostics_shell_core {
    use super::*;
    use crate::commands::{
        catalog_diag, telemetry_diag, AiReadiness, Diagnostics, InspectTrackInput, InspectedTrackProperties, LogEntry,
        ResolvedShellBatch, ResolvedShellOpen, RevealResult, TailscaleStatus, TrackPropertiesReport,
        TrackPropertiesSummary, UpdateInfo, UpdateProgressEvent,
    };
    use crate::core_client::{CoreStatus, SearchHit};
    use crate::db::indexer::ScanProgress;
    use crate::shell_menu::ShellMenuStatus;

    #[test]
    fn settings_outputs() {
        assert_output(
            "ai_readiness",
            vec![
                (
                    "min",
                    AiReadiness {
                        platform: "linux".into(),
                        accelerator: "cpu".into(),
                        gpu_name: None,
                        uv_available: false,
                        core_detected: false,
                        core_reachable: false,
                        detected_core_dir: None,
                        ableton_detected: false,
                        ableton_path: None,
                        m4l_bridge_installed: false,
                    },
                ),
                (
                    "full",
                    AiReadiness {
                        platform: "windows".into(),
                        accelerator: "cuda".into(),
                        gpu_name: Some("NVIDIA GeForce RTX ✓".into()),
                        uv_available: true,
                        core_detected: true,
                        core_reachable: true,
                        detected_core_dir: Some(r"C:\core".into()),
                        ableton_detected: true,
                        ableton_path: Some(r"C:\ProgramData\Ableton\Live 12 Suite\Program\Ableton Live 12 Suite.exe".into()),
                        m4l_bridge_installed: true,
                    },
                ),
            ],
        );
        assert_output(
            "tailscale_status",
            vec![
                ("min", TailscaleStatus { installed: false, ipv4: None, mobile_url: None }),
                (
                    "full",
                    TailscaleStatus { installed: true, ipv4: Some("100.64.0.1".into()), mobile_url: Some("http://100.64.0.1:8765/m".into()) },
                ),
            ],
        );
        assert_output(
            "update_info",
            vec![
                (
                    "min",
                    UpdateInfo {
                        current_version: "0.5.7".into(),
                        latest_version: None,
                        update_available: false,
                        can_auto_install: false,
                        release_url: None,
                        release_notes: None,
                        note: None,
                    },
                ),
                (
                    "full",
                    UpdateInfo {
                        current_version: "0.5.7".into(),
                        latest_version: Some("0.6.0".into()),
                        update_available: true,
                        can_auto_install: true,
                        release_url: Some("https://github.com/x/releases/tag/v0.6.0".into()),
                        release_notes: Some("* Ça ✓\n* 漢字".into()),
                        note: Some("portable build".into()),
                    },
                ),
            ],
        );
        assert_output(
            "update_progress_event",
            vec![
                ("min", UpdateProgressEvent { stage: "downloading".into(), downloaded: 0, total: None }),
                ("full", UpdateProgressEvent { stage: "installing".into(), downloaded: 120_000_000, total: Some(120_000_000) }),
            ],
        );
        assert_output(
            "shell_menu_status",
            vec![
                ("min", ShellMenuStatus { enabled: false, supported: false, platform: "linux".into(), detail: String::new() }),
                ("full", ShellMenuStatus { enabled: true, supported: true, platform: "windows".into(), detail: "HKCU ✓".into() }),
            ],
        );
    }

    #[test]
    fn library_scan_events() {
        // `indexer://progress` and `library://updated` share ScanProgress; `playlists://updated`
        // carries a count and `shell://inbox-updated` a sequence number.
        assert_output(
            "scan_progress_event",
            vec![
                ("min", ScanProgress { phase: "scanning".into(), scanned: 0, total: 0, added: 0, updated: 0, message: String::new() }),
                ("full", ScanProgress { phase: "done".into(), scanned: 18_087, total: 18_087, added: 12, updated: 3, message: "Ça ✓".into() }),
            ],
        );
        assert_output("count_events", vec![("playlists_updated", 4usize), ("shell_inbox_updated_seq", 9_007usize)]);
        use crate::scout::ScoutProgress;
        assert_output(
            "scout_progress_event",
            vec![
                ("min", ScoutProgress { phase: "seeding".into(), done: 0, total: 0, message: String::new(), found: 0 }),
                ("full", ScoutProgress { phase: "done".into(), done: 12, total: 12, message: "Björk ✓".into(), found: 40 }),
            ],
        );
    }

    #[test]
    fn audio_device_info() {
        // Shared by the WASAPI and cpal backends (step 0a); this golden runs on all three CI OSes.
        use crate::audio::output::AudioDeviceInfo;
        assert_output(
            "audio_device_info",
            vec![
                ("min", AudioDeviceInfo { name: String::new(), is_default: false, is_virtual: false }),
                ("full", AudioDeviceInfo { name: "Speakers (Realtek®)".into(), is_default: true, is_virtual: true }),
            ],
        );
    }

    #[test]
    fn diagnostics() {
        let core_full = CoreStatus {
            reachable: true,
            ws_connected: true,
            last_sync: Some(json!({ "tracks": 18_087, "status": "ok" })),
            last_sync_at: Some("2026-12-11T10:00:00Z".into()),
            last_error: Some("timeout ✗".into()),
        };
        assert_output("core_status", vec![("min", CoreStatus::default()), ("full", core_full.clone())]);
        // Both branches of each blob (opened vs failed), with today's concrete types.
        let cat = r"D:\Music_Index\catalog.sqlite".to_string();
        let tel = r"D:\Music_Index\telemetry.sqlite".to_string();
        let cat_ok = catalog_diag(&cat, Ok::<_, String>((18_087i64, vec!["tracks".to_string(), "covers".to_string()])));
        let cat_err = catalog_diag(&cat, Err::<(i64, Vec<String>), _>("unable to open ✗".to_string()));
        let tel_ok = telemetry_diag(&tel, Ok::<_, String>("wal".to_string()));
        let tel_err = telemetry_diag(&tel, Err::<String, _>("locked".to_string()));
        assert_output("diagnostics_blobs", vec![("catalog_ok", cat_ok.clone()), ("catalog_err", cat_err.clone()), ("telemetry_ok", tel_ok.clone()), ("telemetry_err", tel_err.clone())]);
        assert_output(
            "diagnostics",
            vec![
                (
                    "min",
                    Diagnostics {
                        anomalies: vec![],
                        taste_gaps: vec![],
                        engine: Default::default(),
                        core: CoreStatus::default(),
                        catalog: cat_err,
                        telemetry: tel_err,
                        log: vec![],
                    },
                ),
                (
                    "full",
                    Diagnostics {
                        // Catalog-query rows, passed through as JSON (they stay `JsonValue`, plan §4.10).
                        anomalies: vec![json!({ "track_id": "t1", "kind": "zero_duration" })],
                        taste_gaps: vec![json!({ "genre": "Footwork", "tracks": 3 })],
                        engine: Default::default(),
                        core: core_full,
                        catalog: cat_ok,
                        telemetry: tel_ok,
                        log: vec![LogEntry { at: "2026-12-11T10:00:00+00:00".into(), source: "core".into(), message: "Ça ✓".into() }],
                    },
                ),
            ],
        );
    }

    fn inspected_min() -> InspectedTrackProperties {
        InspectedTrackProperties {
            track_id: None,
            display_path: r"D:\Music\gone.flac".into(),
            exists: false,
            resolution: "missing".into(),
            file_size_bytes: None,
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
            cue_locator: None,
            cue_start_sample: None,
            cue_end_sample: None,
            error: Some("not found ✗".into()),
        }
    }

    fn inspected_full() -> InspectedTrackProperties {
        InspectedTrackProperties {
            track_id: Some("sha256:ab12".into()),
            display_path: r"\\nas\share\Étoile\Ça 漢字 🎧.flac".into(),
            exists: true,
            resolution: "catalog".into(),
            file_size_bytes: Some(4_000_000_000),
            modified_at: Some("2026-12-11T10:00:00Z".into()),
            codec: Some("FLAC".into()),
            sample_rate: Some(384_000),
            bit_depth: Some(32),
            channels: Some(8),
            bitrate_kbps: Some(9_216),
            duration_ms: Some(36_000_000),
            title: Some("Ça 🎧".into()),
            artist: Some("Björk".into()),
            album: Some("Début".into()),
            album_artist: Some("Various".into()),
            track_no: Some(12),
            disc_no: Some(2),
            year: Some(1993),
            genre: Some("Electronic".into()),
            comment: Some("line1\nline2".into()),
            cue_locator: Some("cue://album.cue#3".into()),
            cue_start_sample: Some(0),
            cue_end_sample: Some(13_824_000_000),
            error: None,
        }
    }

    #[test]
    fn library_misc_outputs() {
        assert_output(
            "reveal_result",
            vec![
                ("min", RevealResult { revealed: 0, errors: vec![] }),
                ("full", RevealResult { revealed: 3, errors: vec!["not found ✗".into()] }),
            ],
        );
        assert_output(
            "search_hit",
            vec![
                ("min", SearchHit { track_id: "t1".into(), score: None }),
                ("full", SearchHit { track_id: "sha256:ab12".into(), score: Some(0.875) }),
            ],
        );
        let summary = |full: bool| TrackPropertiesSummary {
            total_entries: if full { 3 } else { 0 },
            unique_files: if full { 2 } else { 0 },
            existing_files: if full { 1 } else { 0 },
            missing_files: if full { 1 } else { 0 },
            total_size_bytes: if full { 4_000_000_000 } else { 0 },
            total_duration_ms: if full { 36_000_000 } else { 0 },
            unique_folders: if full { 2 } else { 0 },
            // HashMap: random iteration order; the tree comparison makes that irrelevant.
            codecs: if full { [("FLAC".to_string(), 2usize), ("MP3".to_string(), 1)].into_iter().collect() } else { Default::default() },
        };
        assert_output(
            "track_properties_report",
            vec![
                ("min", TrackPropertiesReport { items: vec![], summary: summary(false) }),
                ("full", TrackPropertiesReport { items: vec![inspected_min(), inspected_full()], summary: summary(true) }),
            ],
        );
    }

    #[test]
    fn shell_open_batch() {
        let open = |full: bool| ResolvedShellOpen {
            action: if full { "enqueue".into() } else { "play".into() },
            track_ids: if full { vec!["sha256:ab12".into(), "ext:9f86".into()] } else { vec![] },
            external_tracks: if full { vec![track_full()] } else { vec![] },
            unmatched_paths: if full { vec![r"D:\gone.flac".into()] } else { vec![] },
        };
        // `#[serde(flatten)]`: `seq` sits beside the flattened fields.
        assert_output(
            "resolved_shell_batch",
            vec![("min", ResolvedShellBatch { seq: 0, resolved: open(false) }), ("full", ResolvedShellBatch { seq: 9_007, resolved: open(true) })],
        );
    }

    #[test]
    fn inspect_track_input() {
        let debug = |v: Value| match serde_json::from_value::<InspectTrackInput>(v) {
            Ok(a) => json!(format!("{a:?}")),
            Err(_) => json!({ "rejected": true }),
        };
        assert_input(
            "inspect_track_input",
            debug,
            vec![
                ("empty", json!({})),
                ("track_id_only", json!({ "track_id": "sha256:ab12" })),
                ("locator_nulls", json!({ "track_id": null, "locator": r"D:\Music\a.flac", "cue_locator": null })),
                ("full", json!({ "track_id": "t1", "locator": "a.cue", "cue_locator": "cue://a.cue#2" })),
                ("wrong_type_rejected", json!({ "track_id": 7 })),
            ],
        );
    }
}

// ============================================================================ step 4 W4:
// non-finite floats. serde_json writes NaN/±inf as `null`, inside fields the UI types as
// `number`, and `f32::NAN.clamp(..)` is still NaN. One test per source (ipc-types-plan §4.7).

mod non_finite_floats {
    use super::*;
    use crate::audio::radio::{parse_core_arc, RadioParams};

    /// Every number in `v`, recursively, with its path; fails on any `null` at `paths`.
    fn assert_numbers(v: &Value, paths: &[&str]) {
        for p in paths {
            let got = v.pointer(p).unwrap_or_else(|| panic!("no {p} in {v}"));
            assert!(got.is_number(), "{p} is {got}, expected a finite number");
        }
    }

    /// JSON `1e40` is `inf` as an `f32`; the radio commands sanitize params on the way in.
    #[test]
    fn radio_params_from_the_ui() {
        let p: RadioParams =
            serde_json::from_value(json!({ "screw_bias_pct": 1e40, "arc_drift": -1e40, "unheard_ratio": 0.5 })).unwrap();
        assert!(p.screw_bias_pct.is_infinite() && p.arc_drift.is_infinite());
        let s = p.sanitized();
        assert_eq!((s.screw_bias_pct, s.arc_drift, s.unheard_ratio), (0.0, 0.35, 0.5));
        let wire = serde_json::to_value(&s).unwrap();
        assert_numbers(&wire, &["/screw_bias_pct", "/arc_drift", "/anchor_gravity", "/unheard_ratio"]);
    }

    /// `music-core` arc items: f32 pitch/loudness overflow to inf.
    #[test]
    fn core_arc_item_floats() {
        let mut it = super::audio_radio_events::core_arc_item();
        it["pitch_pct"] = json!(1e40);
        it["lufs_integrated"] = json!(-1e40);
        let (_, arc) = parse_core_arc(&json!({ "arc": [it] })).unwrap().unwrap();
        assert_eq!((arc[0].pitch_pct, arc[0].lufs_integrated), (0.0, -14.0));
        assert_numbers(&serde_json::to_value(&arc[0]).unwrap(), &["/pitch_pct", "/lufs_integrated"]);
    }

    /// Arc items with a zero, negative or corrupt-huge tempo are dropped: they would divide by
    /// zero in the planner or overflow `effective_bpm` (bpm × ratio × 10) to inf → `null`.
    #[test]
    fn core_arc_item_bpm() {
        let good = super::audio_radio_events::core_arc_item();
        let mut items = vec![good.clone()];
        for (field, v) in [("bpm", 0.0), ("bpm", -90.0), ("bpm", 1e308), ("effective_bpm", 1e308)] {
            let mut it = good.clone();
            it[field] = json!(v);
            items.push(it);
        }
        let (_, arc) = parse_core_arc(&json!({ "arc": items })).unwrap().unwrap();
        assert_eq!(arc.len(), 1);
        let mut only_bad = good.clone();
        only_bad["bpm"] = json!(0.0);
        assert!(parse_core_arc(&json!({ "arc": [only_bad] })).unwrap().is_none(), "falls back to the built-in planner");
        assert!(crate::audio::radio::sane_bpm(174.0) && !crate::audio::radio::sane_bpm(0.0));
    }

    /// Catalog numbers: a stored inf/NaN, or text too long for an f64, reads as absent.
    #[test]
    fn catalog_numbers() {
        use crate::db::v_f64;
        use rusqlite::types::ValueRef;
        assert_eq!(v_f64(ValueRef::Real(1.5)), Some(1.5));
        assert_eq!(v_f64(ValueRef::Real(f64::INFINITY)), None);
        assert_eq!(v_f64(ValueRef::Real(f64::NAN)), None);
        let huge = "9".repeat(400);
        assert_eq!(v_f64(ValueRef::Text(huge.as_bytes())), None);
        assert_eq!(v_f64(ValueRef::Text(b"-7.25 dB")), Some(-7.25));
        // a corrupt but finite true peak overflows the dB -> linear conversion
        use crate::db::catalog::peak_from_dbtp;
        assert_eq!(peak_from_dbtp(-20.0), Some(0.1));
        assert_eq!(peak_from_dbtp(1e4), None);
    }

    /// Taste profile: non-finite priors, ratings and completion sums count as absent.
    #[test]
    fn taste_scores() {
        use crate::db::taste::compute_from_maps;
        use crate::db::telemetry::PlayBehaviorStat;
        use std::collections::HashMap;
        let mut tracks = Vec::new();
        for (i, artist) in ["Burial", "Kode9", "Loraine James"].iter().enumerate() {
            let mut t = track_full();
            t.id = format!("t{i}");
            t.artist = artist.to_string();
            t.taste_prior = Some([f64::INFINITY, f64::NAN, 0.8][i]);
            tracks.push(t);
        }
        let behavior: HashMap<String, PlayBehaviorStat> = (0..3)
            .map(|i| {
                let st = PlayBehaviorStat { plays: 6, completed_plays: 5, early_skips: 0, completion_sum: [f64::NAN, f64::INFINITY, 4.8][i] };
                (format!("t{i}"), st)
            })
            .collect();
        let ratings: HashMap<String, f64> = [("t0".to_string(), f64::NAN)].into();
        let prof = compute_from_maps(&tracks, &behavior, &ratings, &HashMap::new());
        let wire = serde_json::to_value(&prof).unwrap();
        let mut seen = 0;
        for list in ["top_artists", "top_labels", "top_genres"] {
            for (i, _) in wire[list].as_array().unwrap().iter().enumerate() {
                assert_numbers(&wire, &[&format!("/{list}/{i}/score"), &format!("/{list}/{i}/avg_completion")]);
                seen += 1;
            }
        }
        assert!(seen > 0, "fixture produced no seeds: {wire}");
    }
}

mod projection_ipc {
    use super::*;
    use crate::db::projection::{BulkSelectionSummary, ProjectionMeta, ProjectionQuery};

    #[test]
    fn projection_meta() {
        assert_output(
            "projection_meta",
            vec![
                ("min", ProjectionMeta { projection_id: 1, total_rows: 0, catalog_size: 0 }),
                ("full", ProjectionMeta { projection_id: 42, total_rows: 150_000, catalog_size: 150_000 }),
            ],
        );
    }

    #[test]
    fn bulk_selection_summary() {
        assert_output(
            "bulk_selection_summary",
            vec![
                (
                    "min",
                    BulkSelectionSummary {
                        requested: 0,
                        resolved: 0,
                        invalid: 0,
                        total_duration_ms: 0,
                        unique_artists: 0,
                        unique_albums: 0,
                    },
                ),
                (
                    "full",
                    BulkSelectionSummary {
                        requested: 50_000,
                        resolved: 49_998,
                        invalid: 2,
                        total_duration_ms: 12_345_678_900,
                        unique_artists: 842,
                        unique_albums: 3_120,
                    },
                ),
            ],
        );
    }

    #[test]
    fn projection_query() {
        assert_input(
            "projection_query",
            via_serde::<ProjectionQuery>,
            vec![
                ("min", json!({})),
                (
                    "full",
                    json!({
                        "search": "坂本龍一",
                        "genre": "Ambient",
                        "scene": "Late Night",
                        "artist": "Boards of Canada",
                        "album": "Geogaddi",
                        "musical_key": "8A",
                        "min_rating": 4.0,
                        "min_bpm": 90.0,
                        "max_bpm": 130.0,
                        "unplayed_only": true,
                        "sort_key": "bpm",
                        "sort_desc": true
                    }),
                ),
            ],
        );
    }

    #[test]
    fn smart_crate_filter() {
        use crate::db::smart_crate::SmartCrateFilter;
        assert_input(
            "smart_crate_filter",
            via_serde::<SmartCrateFilter>,
            vec![
                ("min", json!({})),
                (
                    "full",
                    json!({
                        "unplayed_only": true,
                        "min_rating": 4.5,
                        "min_bpm": 124.0,
                        "max_bpm": 132.0,
                        "genre": "Techno",
                        "scene": "Berlin",
                        "artist": "Jeff Mills",
                        "album": "Waveform Transmission",
                        "camelot_key": "8A",
                        "max_delta_camelot": 1
                    }),
                ),
            ],
        );
    }

    #[test]
    fn provenance_chip() {
        use crate::db::taste_head::ProvenanceChip;
        assert_output(
            "provenance_chip",
            vec![
                (
                    "min",
                    ProvenanceChip {
                        kind: String::new(),
                        label: String::new(),
                        weight: 0.0,
                    },
                ),
                (
                    "full",
                    ProvenanceChip {
                        kind: "pole".into(),
                        label: "Taste Pole #1".into(),
                        weight: 0.72,
                    },
                ),
            ],
        );
    }

    #[test]
    fn taste_head_status() {
        use crate::db::taste_head::TasteHeadStatus;
        assert_output(
            "taste_head_status",
            vec![
                (
                    "min",
                    TasteHeadStatus {
                        active: false,
                        paused: false,
                        event_count: 0,
                        min_events_gate: 25,
                        ramp_full_events: 100,
                        alpha: 0.0,
                        anchor_count: 0,
                        encoder_matched: true,
                        file_bytes: 0,
                    },
                ),
                (
                    "full",
                    TasteHeadStatus {
                        active: true,
                        paused: false,
                        event_count: 142,
                        min_events_gate: 25,
                        ramp_full_events: 100,
                        alpha: 1.0,
                        anchor_count: 2048,
                        encoder_matched: true,
                        file_bytes: 215_040,
                    },
                ),
            ],
        );
    }

    #[test]
    fn local_sidecar_status() {
        use crate::db::taste_head::LocalSidecarStatus;
        assert_output(
            "local_sidecar_status",
            vec![
                (
                    "min",
                    LocalSidecarStatus {
                        loaded: false,
                        num_slots: 0,
                        num_vecs: 0,
                        hot_ram_bytes: 0,
                        mapped_tracks: 0,
                    },
                ),
                (
                    "full",
                    LocalSidecarStatus {
                        loaded: true,
                        num_slots: 150_000,
                        num_vecs: 3_600_000,
                        hot_ram_bytes: 251_000_000,
                        mapped_tracks: 149_820,
                    },
                ),
            ],
        );
    }

    #[test]
    fn hybrid_track_hit() {
        use crate::commands::HybridTrackHit;
        use crate::db::taste_head::ProvenanceChip;
        assert_output(
            "hybrid_track_hit",
            vec![
                (
                    "min",
                    HybridTrackHit {
                        track_id: "trk_01".into(),
                        score: 0.72,
                        provenance: vec![],
                        unheard: false,
                        delta_camelot: None,
                    },
                ),
                (
                    "full",
                    HybridTrackHit {
                        track_id: "trk_99".into(),
                        score: 0.915,
                        provenance: vec![
                            ProvenanceChip { kind: "harmonic".into(), label: "8A exact".into(), weight: 0.9 },
                            ProvenanceChip { kind: "sidecar".into(), label: "unheard gem".into(), weight: 0.55 },
                        ],
                        unheard: true,
                        delta_camelot: Some(0),
                    },
                ),
            ],
        );
    }

    #[test]
    fn cuda_runtime_types() {
        use crate::audio::cuda_runtime::{CudaRuntimeProgress, CudaRuntimeStatus, CUDA_PACK_VERSION};
        assert_output(
            "cuda_runtime_status",
            vec![
                (
                    "min",
                    CudaRuntimeStatus {
                        supported_platform: false,
                        nvidia_gpu_name: None,
                        installed: false,
                        enabled: false,
                        active_provider: None,
                        restart_required: false,
                        installed_bytes: 0,
                        pack_version: CUDA_PACK_VERSION.into(),
                        install_dir: "".into(),
                        downloading: false,
                        last_error: None,
                    },
                ),
                (
                    "full",
                    CudaRuntimeStatus {
                        supported_platform: true,
                        nvidia_gpu_name: Some("NVIDIA GeForce RTX 4090".into()),
                        installed: true,
                        enabled: true,
                        active_provider: Some("CUDA".into()),
                        restart_required: false,
                        installed_bytes: 2_100_000_000,
                        pack_version: CUDA_PACK_VERSION.into(),
                        install_dir: r"C:\Users\dev\AppData\Local\music-deck\runtime\cuda".into(),
                        downloading: false,
                        last_error: Some("fallback note".into()),
                    },
                ),
            ],
        );
        assert_output(
            "cuda_runtime_progress",
            vec![
                (
                    "min",
                    CudaRuntimeProgress {
                        stage: "downloading".into(),
                        component_index: 1,
                        component_count: 7,
                        component_name: "onnxruntime-win-x64-gpu_cuda12-1.32.0".into(),
                        downloaded_bytes: 0,
                        total_bytes: 2_000_000_000,
                        message: None,
                    },
                ),
                (
                    "full",
                    CudaRuntimeProgress {
                        stage: "ready".into(),
                        component_index: 7,
                        component_count: 7,
                        component_name: CUDA_PACK_VERSION.into(),
                        downloaded_bytes: 2_000_000_000,
                        total_bytes: 2_000_000_000,
                        message: Some("NVIDIA CUDA stem runtime installed".into()),
                    },
                ),
            ],
        );
    }
}

