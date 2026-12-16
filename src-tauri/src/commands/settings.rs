//! App config, standalone library scan, AI-readiness detection (Tailscale/Ableton/M4L), updater.

use super::*;

#[derive(Serialize, ts_rs::TS)]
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
/// so the Library actually refreshes. Requests made while a scan runs are coalesced into one more
/// pass (see `RESCAN_AGAIN`), so a change made mid-scan is never left out of the catalog.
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
        // Clears RESCAN_WORKER however the thread ends (a panic in the scan included), so later
        // rescans are never blocked for the rest of the session.
        struct WorkerGuard;
        impl Drop for WorkerGuard {
            fn drop(&mut self) {
                RESCAN_WORKER.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let guard = WorkerGuard;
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
                    app_cb.emit_event(crate::ipc_events::LIBRARY_UPDATED, &prog);
                }
                app_cb.emit_event(crate::ipc_events::INDEXER_PROGRESS, &prog);
            });
            match res {
                // Another scan (e.g. Settings -> Rescan) won the race: wait it out, then run ours.
                Err(e) if e.contains("already running") => RESCAN_AGAIN.store(true, Ordering::SeqCst),
                Err(e) => app.state::<AppState>().push_log("indexer", &e),
                Ok(_) => {}
            }
        }
        drop(guard);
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
        // A scan is already running with the folder list it started with: queue one more pass
        // so folders added since (e.g. just now in Settings) are scanned too.
        spawn_standalone_rescan(app);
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
                    app_cb.emit_event(crate::ipc_events::LIBRARY_UPDATED, &prog);
                }
                app_cb.emit_event(crate::ipc_events::INDEXER_PROGRESS, &prog);
            });
            if let Err(e) = res {
                if e.contains("already running") {
                    // A background rescan started between the check above and this scan: let it
                    // run, then do one more pass instead of reporting an error.
                    spawn_standalone_rescan(app.clone());
                    return;
                }
                app.state::<AppState>().push_log("indexer", &e);
                app.emit_event(
                    crate::ipc_events::INDEXER_PROGRESS,
                    &crate::db::indexer::ScanProgress {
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

#[derive(Serialize, ts_rs::TS)]
pub struct AiReadiness {
    pub platform: String,
    #[ts(type = "\"cuda\" | \"mps\" | \"cpu\"")]
    pub accelerator: String,
    pub gpu_name: Option<String>,
    pub uv_available: bool,
    pub core_detected: bool,
    pub core_reachable: bool,
    pub detected_core_dir: Option<String>,
    pub ableton_detected: bool,
    pub ableton_path: Option<String>,
    pub m4l_bridge_installed: bool,
}

#[derive(Serialize, ts_rs::TS)]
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
        #[cfg_attr(not(windows), allow(unused_mut))]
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
        let detected_core_dir = crate::core_client::resolve_core_dir()
            .map(|p| p.to_string_lossy().to_string());
        let core_detected = core_reachable || detected_core_dir.is_some();

        AiReadiness {
            platform: std::env::consts::OS.to_string(),
            accelerator,
            gpu_name,
            uv_available,
            core_detected,
            core_reachable,
            detected_core_dir,
            ableton_detected: ableton_path.is_some(),
            ableton_path,
            m4l_bridge_installed: detect_m4l_bridge_installed(),
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(info)
}

#[derive(Serialize, ts_rs::TS)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub can_auto_install: bool,
    pub release_url: Option<String>,
    pub release_notes: Option<String>,
    pub note: Option<String>,
}

#[derive(Clone, Serialize, ts_rs::TS)]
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
                app_for_progress.emit_event(
                    crate::ipc_events::UPDATE_PROGRESS,
                    &UpdateProgressEvent {
                        stage: "downloading".into(),
                        downloaded,
                        total: content_len,
                    },
                );
            },
            move || {
                app_for_finish.emit_event(
                    crate::ipc_events::UPDATE_PROGRESS,
                    &UpdateProgressEvent {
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

#[tauri::command]
pub async fn get_cuda_runtime_status() -> R<crate::audio::cuda_runtime::CudaRuntimeStatus> {
    let gpu = tokio::task::spawn_blocking(crate::audio::cuda_runtime::detect_nvidia_gpu_name)
        .await
        .ok()
        .flatten();
    Ok(crate::audio::cuda_runtime::status_snapshot(gpu))
}

#[tauri::command]
pub async fn install_cuda_runtime(app: AppHandle) -> R<crate::audio::cuda_runtime::CudaRuntimeStatus> {
    let app_cb = app.clone();
    crate::audio::cuda_runtime::install_cuda_runtime_with_progress(move |prog| {
        app_cb.emit_event(crate::ipc_events::CUDA_RUNTIME_PROGRESS, &prog);
    })
    .await
}

#[tauri::command]
pub fn cancel_cuda_runtime_install() -> R<()> {
    crate::audio::cuda_runtime::request_cancel();
    Ok(())
}

#[tauri::command]
pub async fn remove_cuda_runtime() -> R<crate::audio::cuda_runtime::CudaRuntimeStatus> {
    tokio::task::spawn_blocking(crate::audio::cuda_runtime::remove_cuda_runtime)
        .await
        .map_err(|e| format!("remove CUDA runtime join: {e}"))?
}
