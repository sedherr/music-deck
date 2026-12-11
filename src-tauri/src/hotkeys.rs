//! Cross-platform dynamic system-wide global hotkeys (Windows, macOS, Linux) via
//! `tauri-plugin-global-shortcut`.
//!
//! Bindings live in `AppConfig.global_hotkeys` (`"previous"`, `"toggle"`, `"next"`) and can
//! be updated live from Settings -> Shortcuts without restarting the app.

use std::collections::HashMap;

use crate::ipc_events::EmitEvent;
use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

/// Registers the initial global transport hotkeys configured in `config.json`.
pub fn spawn(app: AppHandle) {
    let bindings = crate::config::get().global_hotkeys;
    let conflicts = apply_bindings(&app, &bindings);
    if !conflicts.is_empty() {
        let msg = format!(
            "Global hotkey conflict ({}); in-window shortcuts remain active",
            conflicts.join(", ")
        );
        app.state::<crate::commands::AppState>().push_log("hotkeys", &msg);
        app.emit_event(crate::ipc_events::AUDIO_ERROR, &msg);
    }
}

/// Unregisters all previously bound global shortcuts and registers `bindings`.
/// Returns a list of human-readable conflict/parse warnings (empty on full success).
pub fn apply_bindings(app: &AppHandle, bindings: &HashMap<String, String>) -> Vec<String> {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();

    let mut warnings = Vec::new();
    for action in ["previous", "toggle", "next"] {
        let Some(raw) = bindings.get(action).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let normalized = normalize_shortcut(raw);
        let shortcut: Shortcut = match normalized.parse() {
            Ok(s) => s,
            Err(e) => {
                warnings.push(format!("{action} ({raw}): {e}"));
                continue;
            }
        };
        let action_owned = action.to_string();
        let res = gs.on_shortcut(shortcut, move |app_handle, _shortcut, event| {
            if event.state != ShortcutState::Pressed {
                return;
            }
            if action_owned == "toggle" {
                let st = app_handle.state::<crate::commands::AppState>();
                let has_loaded =
                    st.engine.status().track_id.is_some() || st.engine.radio_status().active;
                if has_loaded {
                    let _ = st.engine.send(crate::audio::engine::EngineCmd::Toggle);
                    return;
                }
            }
            app_handle.emit_event(crate::ipc_events::AUDIO_MEDIA_KEY, &action_owned);
        });
        if let Err(e) = res {
            warnings.push(format!("{raw} ({e})"));
        }
    }
    warnings
}

fn normalize_shortcut(raw: &str) -> String {
    raw.split('+')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "mod" | "cmdorctrl" => {
                if cfg!(target_os = "macos") {
                    "Super".to_string()
                } else {
                    "Ctrl".to_string()
                }
            }
            "ctrl" | "control" => "Ctrl".to_string(),
            "cmd" | "meta" | "super" => "Super".to_string(),
            "alt" | "option" => "Alt".to_string(),
            "shift" => "Shift".to_string(),
            "space" | " " => "Space".to_string(),
            other => {
                if other.len() == 1 {
                    other.to_ascii_uppercase()
                } else if other.starts_with('f') && other[1..].chars().all(|c| c.is_ascii_digit()) {
                    other.to_ascii_uppercase()
                } else {
                    part.trim().to_string()
                }
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}
