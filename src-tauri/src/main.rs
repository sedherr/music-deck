// Release builds use the GUI subsystem; `--verify-stage2` re-attaches to the parent console.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod commands;
mod config;
mod core_client;
mod db;
mod file_ops;
mod hotkeys;
mod os_shell;
mod paths;
mod scout;
mod shell_menu;
mod verify;
#[cfg(test)]
mod invariants_test;

use std::sync::mpsc;

use tauri::Manager;

use commands::AppState;

fn attach_parent_console() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    // Isolate dev builds' WebView2 user-data directory so `npm run tauri dev` never collides
    // (HRESULT 0x800700AA) with a running release `music-deck.exe`.
    #[cfg(all(windows, debug_assertions))]
    if std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_none() {
        if let Some(local) = dirs::data_local_dir() {
            let dev_dir = local.join("com.sdh.musicdeck").join("EBWebView-dev");
            std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", dev_dir);
        }
    }

    if std::env::args().any(|a| a == "--verify-stage2") {
        attach_parent_console();
        let code = verify::run();
        std::process::exit(code);
    }
    if std::env::args().any(|a| a == "--verify-stage3") {
        attach_parent_console();
        let code = verify::run_stage3();
        std::process::exit(code);
    }
    if std::env::args().any(|a| a == "--verify-stage4") {
        attach_parent_console();
        let code = verify::run_stage4();
        std::process::exit(code);
    }

    let (evt_tx, evt_rx) = mpsc::channel();
    let engine = audio::engine::spawn(evt_tx);
    let core = core_client::CoreClient::new();
    let state = AppState::new(engine.clone(), core.clone());
    let cold_args: Vec<String> = std::env::args().collect();
    if let Some(payload) = shell_menu::parse_cli_open_args(&cold_args) {
        state.set_pending_shell_open(payload);
    }
    let core_exit = core.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            use tauri::Emitter;
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
            if let Some(payload) = shell_menu::parse_cli_open_args(&args) {
                let app_h = app.clone();
                std::thread::spawn(move || {
                    let st = app_h.state::<AppState>();
                    let resolved = commands::resolve_shell_open_inner(&st, &payload);
                    let _ = app_h.emit("shell://open-paths", resolved);
                });
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(state)
        .setup(move |app| {
            let handle = app.handle().clone();
            {
                let handle = handle.clone();
                std::thread::Builder::new()
                    .name("engine-events".into())
                    .spawn(move || commands::forward_engine_events(handle, evt_rx))?;
            }
            core.spawn_boot(handle.clone());
            hotkeys::spawn(handle);
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.center();
                let _ = win.show();
                let _ = win.set_focus();
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_tracks,
            commands::list_scenes,
            commands::list_playlists,
            commands::append_playlist_tracks,
            commands::list_recently_played,
            commands::load_cover_atlas,
            commands::load_umap_points,
            commands::load_waveform_peaks,
            commands::get_diagnostics,
            commands::play_track,
            commands::queue_next,
            commands::transport,
            commands::seek,
            commands::set_volume,
            commands::set_pitch,
            commands::set_dac_lock,
            commands::preview_track,
            commands::stop_preview,
            commands::engine_status,
            commands::list_audio_devices,
            commands::set_audio_device,
            commands::get_stem_cache_stats,
            commands::rate_track,
            commands::surprise_me,
            commands::reveal_omakase,
            commands::rate_omakase,
            commands::stage_roulette,
            commands::list_staged_roulette,
            commands::remove_staged_roulette,
            commands::update_staged_lane,
            commands::list_roulette_packs,
            commands::play_local_pack_audio,
            commands::open_pack_in_shell,
            commands::search_loops,
            commands::request_stems,
            commands::get_stem_job,
            commands::track_neighbors,
            commands::semantic_search,
            commands::geodesic,
            commands::core_sync,
            commands::core_status,
            commands::radio_start,
            commands::radio_stop,
            commands::radio_update_params,
            commands::radio_deck_control,
            commands::radio_status,
            commands::load_radio_peaks,
            commands::list_radio_crates,
            commands::get_app_config,
            commands::save_app_config,
            commands::pick_music_folder,
            commands::start_library_scan,
            commands::get_scan_status,
            commands::detect_ai_readiness,
            commands::detect_tailscale_status,
            commands::generate_core_token,
            commands::check_for_updates,
            commands::install_update,
            commands::get_taste_profile,
            commands::scout_snapshot,
            commands::scout_refresh,
            commands::scout_rabbit_hole,
            commands::scout_play_preview,
            commands::scout_dismiss_item,
            commands::scout_mute_entity,
            commands::scout_unmute_entity,
            commands::scout_wantlist_add,
            commands::scout_wantlist_remove,
            commands::open_external_url,
            commands::pick_move_sources,
            commands::preview_move_to_library,
            commands::execute_move_to_library,
            commands::undo_move_to_library,
            commands::get_shell_menu_status,
            commands::set_shell_menu_enabled,
            commands::take_pending_shell_open,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build music-deck")
        .run(move |_app, event| {
            if let tauri::RunEvent::Exit = event {
                let _ = engine.send(audio::engine::EngineCmd::Shutdown);
                core_exit.shutdown_daemon();
            }
        });
}
