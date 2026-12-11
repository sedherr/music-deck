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
