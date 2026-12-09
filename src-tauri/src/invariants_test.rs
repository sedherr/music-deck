//! Executable tests for repository architectural invariants.

use std::sync::Mutex;

use rusqlite::Connection;

use crate::core_client;
use crate::db::catalog::Catalog;
use crate::db::telemetry::Telemetry;
use crate::paths;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn temp_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "music_deck_inv_{label}_{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn catalog_open_enforces_strict_read_only() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = temp_dir("catalog_ro");
    let db_path = dir.join("catalog.sqlite");
    {
        let conn = Connection::open(&db_path).expect("create temp catalog");
        conn.execute_batch("CREATE TABLE tracks (track_id TEXT PRIMARY KEY, title TEXT);")
            .expect("seed catalog");
    }

    let prev = std::env::var("MUSIC_CORE_INDEX_ROOT").ok();
    std::env::set_var("MUSIC_CORE_INDEX_ROOT", dir.to_string_lossy().as_ref());
    let res = Catalog::open();
    match prev {
        Some(v) => std::env::set_var("MUSIC_CORE_INDEX_ROOT", v),
        None => std::env::remove_var("MUSIC_CORE_INDEX_ROOT"),
    }

    let catalog = res.expect("Catalog::open should succeed on temp db");
    let query_only: i64 = catalog
        .conn()
        .query_row("PRAGMA query_only", [], |r| r.get(0))
        .expect("read PRAGMA query_only");
    assert_eq!(query_only, 1, "catalog.sqlite must enforce PRAGMA query_only=1");

    let write_err = catalog
        .conn()
        .execute("INSERT INTO tracks (track_id, title) VALUES ('t1', 'bad')", []);
    assert!(write_err.is_err(), "catalog.sqlite must reject writes");

    drop(catalog);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn telemetry_enforces_wal_rating_bounds_and_readonly_archive_guard() {
    let dir = temp_dir("telemetry_wal");
    let db_path = dir.join("telemetry.sqlite");
    let db_str = db_path.to_string_lossy().to_string();

    let t = Telemetry::open_at(&db_str).expect("Telemetry::open_at temp db");
    assert!(
        t.journal_mode.eq_ignore_ascii_case("wal"),
        "telemetry.sqlite must use WAL journal mode, got {}",
        t.journal_mode
    );

    // rate_track clamps into [0.0, 5.0] and SQLite CHECK rejects raw out-of-range inserts.
    assert!(t.rate_track("t1", Some(5.5), "test").is_ok());
    assert_eq!(t.ratings().unwrap().get("t1").copied(), Some(5.0));
    assert!(t.rate_track("t1", Some(-0.5), "test").is_ok());
    assert_eq!(t.ratings().unwrap().get("t1").copied(), Some(0.0));
    let raw_conn = Connection::open(&db_path).expect("reopen temp telemetry");
    assert!(raw_conn
        .execute(
            "INSERT INTO track_ratings (track_id, stars, source, updated_at) VALUES ('t2', 5.5, 'test', '2026-01-01')",
            [],
        )
        .is_err());
    drop(raw_conn);

    // Refuses writing inside read-only media roots.
    assert!(Telemetry::open_at(r"D:\Music\telemetry.sqlite").is_err());
    assert!(Telemetry::open_at(r"D:\Music_Canonical\telemetry.sqlite").is_err());
    assert!(Telemetry::open_at(r"\\?\D:\Music\sub\..\telemetry.sqlite").is_err());

    drop(t);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn core_client_normalizes_base_and_ws_urls() {
    let _guard = ENV_LOCK.lock().unwrap();
    let prev = std::env::var("MUSIC_CORE_URL").ok();

    std::env::set_var("MUSIC_CORE_URL", "http://127.0.0.1:7700/");
    assert_eq!(core_client::core_base(), "http://127.0.0.1:7700/v1");
    assert_eq!(core_client::core_ws(), "ws://127.0.0.1:7700/v1/events");

    std::env::set_var("MUSIC_CORE_URL", "https://core.local:8443/v1/");
    assert_eq!(core_client::core_base(), "https://core.local:8443/v1");
    assert_eq!(core_client::core_ws(), "wss://core.local:8443/v1/events");

    match prev {
        Some(v) => std::env::set_var("MUSIC_CORE_URL", v),
        None => std::env::remove_var("MUSIC_CORE_URL"),
    }
}

#[test]
fn paths_guard_extended_and_traversal_readonly_roots() {
    assert!(paths::is_read_only_root(r"\\?\D:\Music\album\track.flac"));
    assert!(paths::is_read_only_root("file:///D:/Music/nested/track.flac"));
    assert!(paths::assert_writable(r"D:\Music\x\..\y.flac").is_err());
    assert!(paths::assert_writable(r"d:/music_canonical/Artist/Album").is_err());
    #[cfg(windows)]
    assert!(paths::assert_move_destination(r"D:\Music\album\new.flac", r"D:\Music").is_ok());
    assert!(paths::assert_move_destination(r"D:\Music_Canonical\new.flac", r"D:\Music").is_err());
}

#[test]
fn surprise_me_bans_negative_poles_normalizes_prior_and_logs_release_id() {
    use std::collections::HashMap;

    let dir = temp_dir("omakase_prior");
    let db_path = dir.join("telemetry.sqlite");
    let t = Telemetry::open_at(&db_path.to_string_lossy()).expect("open temp telemetry");

    let candidates = vec![
        ("bad_seed".to_string(), Some("rel_bad_seed".to_string()), Some(0.95)),
        ("bad_rated".to_string(), Some("rel_bad_rated".to_string()), Some(0.95)),
        ("good_track".to_string(), Some("rel_good".to_string()), Some(-0.2)),
    ];
    let counts = HashMap::new();
    let mut ratings = HashMap::new();
    ratings.insert("bad_rated".to_string(), 0.5);
    let mut seeds = HashMap::new();
    seeds.insert("bad_seed".to_string(), 0.5);

    for _ in 0..10 {
        let pick = t
            .pick_surprise_track(&candidates, &counts, &ratings, &seeds, None)
            .expect("pick_surprise_track")
            .expect("should pick good_track");
        assert_eq!(pick.track_id, "good_track");
        assert!((pick.prior_score - (-0.2)).abs() < 1e-9);
    }

    let raw = Connection::open(&db_path).expect("reopen temp telemetry");
    let rel: Option<String> = raw
        .query_row(
            "SELECT release_id FROM omakase_sessions WHERE track_id = 'good_track' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("read release_id");
    assert_eq!(rel.as_deref(), Some("rel_good"));

    drop(raw);
    drop(t);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn standalone_indexer_writes_compatible_catalog_and_protects_user_folders() {
    let _guard = ENV_LOCK.lock().unwrap();
    let root = temp_dir("standalone_idx");
    let music_dir = root.join("MyMusic").join("ArtistA").join("AlbumA");
    let data_dir = root.join("data");
    std::fs::create_dir_all(&music_dir).expect("create music dir");
    std::fs::create_dir_all(&data_dir).expect("create data dir");

    // Seed a minimal valid FLAC header file inside the user's music folder.
    let flac_p = music_dir.join("01 Intro.flac");
    let mut flac_bytes = Vec::new();
    flac_bytes.extend_from_slice(b"fLaC");
    flac_bytes.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    let mut si = [0u8; 34];
    let packed: u64 = (44_100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 88_200u64;
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    si[18..34].copy_from_slice(&[0x12; 16]);
    flac_bytes.extend_from_slice(&si);
    std::fs::write(&flac_p, &flac_bytes).expect("write flac");

    let folder_str = root.join("MyMusic").to_string_lossy().to_string();
    let prev_cfg = crate::config::get();
    let mut test_cfg = crate::config::AppConfig::default();
    test_cfg.mode = crate::config::CatalogMode::Standalone;
    test_cfg.library_folders = vec![folder_str.clone()];
    crate::config::replace_in_memory_for_test(test_cfg);

    // Every configured user music folder must be strictly write-blocked.
    assert!(paths::is_read_only_root(&flac_p.to_string_lossy()));
    assert!(paths::assert_writable(&music_dir.join("catalog.sqlite").to_string_lossy()).is_err());

    // Run standalone indexer into data_dir and read back via strictly read-only Catalog::open.
    let cat_path = data_dir.join("catalog.sqlite").to_string_lossy().to_string();
    let covers_path = data_dir.join("covers").to_string_lossy().to_string();
    let prog = crate::db::indexer::index_folders_at(&[folder_str], &cat_path, &covers_path, |_| {})
        .expect("index_folders_at");
    assert_eq!(prog.phase, "done");
    assert_eq!(prog.added, 1);

    let prev_env = std::env::var("MUSIC_CORE_INDEX_ROOT").ok();
    std::env::set_var("MUSIC_CORE_INDEX_ROOT", data_dir.to_string_lossy().as_ref());
    let cat = Catalog::open().expect("Catalog::open on standalone db");
    match prev_env {
        Some(v) => std::env::set_var("MUSIC_CORE_INDEX_ROOT", v),
        None => std::env::remove_var("MUSIC_CORE_INDEX_ROOT"),
    }
    let tracks = cat.tracks().expect("list standalone tracks");
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].id, format!("flac_{}", "12".repeat(16)));
    assert_eq!(tracks[0].sample_rate, Some(44_100));
    assert_eq!(tracks[0].bit_depth, Some(16));
    assert_eq!(tracks[0].duration_ms, Some(2000));
    drop(cat);

    // ExternalCore mode must refuse standalone indexer writes.
    let mut ext_cfg = crate::config::AppConfig::default();
    ext_cfg.mode = crate::config::CatalogMode::ExternalCore;
    crate::config::replace_in_memory_for_test(ext_cfg);
    assert!(crate::db::indexer::run_standalone_scan(|_| {}).is_err());

    crate::config::replace_in_memory_for_test(prev_cfg);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn telemetry_recently_played_and_clipped_roulette_window() {
    let dir = std::env::temp_dir().join(format!("music_deck_track_a_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("telemetry.sqlite");
    let t = Telemetry::open_at(&db_path.to_string_lossy()).expect("open temp telemetry");

    // Record plays across library, omakase, and radio_stream modes with explicit ordering.
    t.begin_play_with_ratio("tr_a", "library", 1.0, None).expect("play a1");
    std::thread::sleep(std::time::Duration::from_millis(5));
    t.begin_play_with_ratio("tr_b", "omakase", 1.0, None).expect("play b");
    std::thread::sleep(std::time::Duration::from_millis(5));
    t.begin_play_with_ratio("tr_c", "radio", 1.02, None).expect("play c");
    std::thread::sleep(std::time::Duration::from_millis(5));
    t.begin_play_with_ratio("tr_a", "library", 1.0, None).expect("play a2");

    let recent = t.recently_played(10).expect("recently_played");
    let ids: Vec<&str> = recent.iter().map(|r| r.track_id.as_str()).collect();
    assert_eq!(ids, vec!["tr_a", "tr_c", "tr_b"]);
    assert_eq!(recent[1].listen_mode, "radio");
    assert_eq!(recent[2].listen_mode, "omakase");

    // Stage a clipped 4-bar waveform loop and verify exact ms & bar window round-trip.
    let item_id = t
        .stage_roulette("tr_clip", "loop", Some(16), Some(20), Some(32_000), Some(40_000))
        .expect("stage_roulette");
    let staged = t.list_staged_roulette().expect("list_staged_roulette");
    let item = staged.iter().find(|x| x.item_id == item_id).expect("staged item present");
    assert_eq!(item.track_id, "tr_clip");
    assert_eq!(item.start_bar, 16);
    assert_eq!(item.end_bar, 20);
    assert_eq!(item.start_ms, Some(32_000));
    assert_eq!(item.end_ms, Some(40_000));

    drop(t);
    let _ = std::fs::remove_dir_all(&dir);
}
