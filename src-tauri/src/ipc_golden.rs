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
    fn core_arc_item() -> Value {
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
                    track_started_payload(9_007, "sha256:ab12", &Some("Ça 🎧".into()), &Some("Björk".into()), "32f Radio", &Some("om-1".into())),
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
            active_deck: "B".into(),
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
    /// `music_core/server/radio.py::_make_item`, must deserialize into `RadioArcItem`. When they
    /// don't, `plan_arc_with_fallback` drops the **whole** core arc (`.ok()`) and silently uses the
    /// Rust planner. The `nullable_*` cases pin that behaviour today: core sends `artist`, `album`
    /// and `lufs_integrated` via `row.get(...)`, which can be `null` (ipc-types-plan step-4 drift).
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
}
