// Release builds use the GUI subsystem; `--verify-stage2` re-attaches to the parent console.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod commands;
mod config;
mod core_client;
mod db;
mod file_ops;
mod hotkeys;
mod ipc_events;
mod os_shell;
mod paths;
mod scout;
mod shell_menu;
mod tagger;
mod verify;
#[cfg(test)]
mod invariants_test;
#[cfg(test)]
mod ipc_bindings;
#[cfg(test)]
mod ipc_golden;

use std::sync::{mpsc, Arc};

use ipc_events::EmitEvent;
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
    // Finish any deferred CUDA runtime directory cleanup before ORT DLLs can be loaded.
    audio::cuda_runtime::cleanup_pending_removal();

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
    if std::env::args().any(|a| a == "--rt-torture") {
        attach_parent_console();
        let cli_args: Vec<String> = std::env::args().skip(1).collect();
        let secs = cli_args
            .windows(2)
            .find(|w| w[0] == "--duration-secs")
            .and_then(|w| w[1].parse::<u64>().ok())
            .unwrap_or(2)
            .max(1);
        let with_gpu_stems = cli_args.iter().any(|a| a == "--with-gpu-stems");
        let code = verify::run_rt_torture(secs, with_gpu_stems);
        std::process::exit(code);
    }
    if std::env::args().any(|a| a == "--eval-systems") {
        attach_parent_console();
        let cli_args: Vec<String> = std::env::args().skip(1).collect();
        let code = verify::run_eval_systems(&cli_args);
        std::process::exit(code);
    }
    if std::env::args().any(|a| a == "--eval-stems-sisdr") {
        attach_parent_console();
        let cli_args: Vec<String> = std::env::args().skip(1).collect();
        let code = verify::run_eval_stems_sisdr(&cli_args);
        std::process::exit(code);
    }
    if std::env::args().any(|a| a == "--eval-canaries") {
        attach_parent_console();
        let cli_args: Vec<String> = std::env::args().skip(1).collect();
        let code = verify::run_eval_canaries(&cli_args);
        std::process::exit(code);
    }
    if std::env::args().any(|a| a == "--build-sidecar") {
        attach_parent_console();
        let cli_args: Vec<String> = std::env::args().skip(1).collect();
        let code = db::sidecar_builder::run_cli(&cli_args);
        std::process::exit(code);
    }
    if std::env::args().any(|a| a == "--install-cuda-runtime") {
        attach_parent_console();
        let code = audio::cuda_runtime::run_cli_install();
        std::process::exit(code);
    }

    // P1-1: Construct ONLY cheap shared ingress before `tauri_plugin_single_instance::init`.
    // Audio engine, SQLite handles, and CoreClient are deferred into `.setup(...)` so secondary
    // Explorer `--enqueue` / `--play` invocations forward args and exit without cold-starting
    // the full runtime.
    let ingress = Arc::new(shell_menu::ShellIngress::new());
    let cold_args: Vec<String> = std::env::args().collect();
    let cold_cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().to_string());
    if let Some(payload) = shell_menu::parse_cli_open_args_with_cwd(&cold_args, cold_cwd.as_deref()) {
        ingress.push(payload);
    }

    let ingress_cb = ingress.clone();
    let ingress_setup = ingress.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(move |app, args, cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
            if let Some(payload) = shell_menu::parse_cli_open_args_with_cwd(&args, Some(cwd.as_str())) {
                let seq = ingress_cb.push(payload);
                app.emit_event(crate::ipc_events::SHELL_INBOX_UPDATED, &seq);
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(move |app| {
            let (evt_tx, evt_rx) = mpsc::channel();
            let engine = audio::engine::spawn(evt_tx);
            let core = core_client::CoreClient::new();
            let state = AppState::new(engine, core.clone(), ingress_setup);
            app.manage(state);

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
            commands::query_library_projection,
            commands::fetch_track_window_bin,
            commands::bulk_select_dense_bin,
            commands::list_scenes,
            commands::list_playlists,
            commands::get_playlist,
            commands::create_playlist,
            commands::mutate_playlist,
            commands::reveal_in_file_manager,
            commands::inspect_track_properties,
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
            commands::set_stem_gains,
            commands::set_stem_strip_open,
            commands::preview_track,
            commands::stop_preview,
            commands::engine_status,
            commands::list_audio_devices,
            commands::set_audio_device,
            commands::get_stem_cache_stats,
            commands::prune_stem_cache,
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
            commands::hybrid_search_crate,
            commands::local_sidecar_status,
            commands::get_taste_head_status,
            commands::set_taste_head_paused,
            commands::reset_taste_head,
            commands::record_taste_feedback,
            commands::semantic_search,
            commands::geodesic,
            commands::core_sync,
            commands::core_status,
            commands::core_health,
            commands::core_enrich_delta,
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
            commands::get_cuda_runtime_status,
            commands::install_cuda_runtime,
            commands::cancel_cuda_runtime_install,
            commands::remove_cuda_runtime,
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
            commands::cancel_move_to_library,
            commands::undo_move_to_library,
            tagger::commands::tagger_search,
            tagger::commands::tagger_release,
            tagger::commands::tagger_preview,
            tagger::commands::tagger_apply,
            tagger::commands::tagger_undo,
            tagger::commands::tagger_undo_candidates,
            tagger::commands::discogs_token_status,
            tagger::commands::discogs_token_set,
            tagger::commands::discogs_token_clear,
            tagger::commands::discogs_token_test,
            commands::scan_incoming_folders,
            commands::set_incoming_folders,
            commands::move_to_recycle_bin,
            commands::get_shell_menu_status,
            commands::set_shell_menu_enabled,
            commands::drain_shell_ingress,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build music-deck")
        .run(move |app, event| {
            if let tauri::RunEvent::Exit = event {
                if let Some(st) = app.try_state::<AppState>() {
                    let _ = st.engine.send(audio::engine::EngineCmd::Shutdown);
                    st.core.shutdown_daemon();
                }
            }
        });
}
