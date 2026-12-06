//! System-wide Windows global hotkeys (`F9` = Previous, `F10` = Play/Pause, `F11` = Next).

use std::thread;

use tauri::{AppHandle, Emitter, Manager};

pub fn spawn(app: AppHandle) {
    #[cfg(windows)]
    {
        thread::Builder::new()
            .name("global-hotkeys".into())
            .spawn(move || run_loop(app))
            .expect("spawn global-hotkeys thread");
    }
    #[cfg(not(windows))]
    let _ = app;
}

#[cfg(windows)]
fn run_loop(app: AppHandle) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, MOD_NOREPEAT, VK_F10, VK_F11, VK_F9,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

    let keys = [
        (1i32, VK_F9.0 as u32, "F9", "previous"),
        (2i32, VK_F10.0 as u32, "F10", "toggle"),
        (3i32, VK_F11.0 as u32, "F11", "next"),
    ];

    let mut conflict = false;
    unsafe {
        for (id, vk, label, _) in keys {
            if let Err(e) = RegisterHotKey(HWND::default(), id, MOD_NOREPEAT, vk) {
                conflict = true;
                let msg = format!("RegisterHotKey {label} failed: {e}");
                app.state::<crate::commands::AppState>().push_log("hotkeys", &msg);
            }
        }
    }
    if conflict {
        let _ = app.emit(
            "audio://error",
            "Global hotkey F9/F10/F11 already held by another app (e.g. foobar2000); in-window shortcuts remain active",
        );
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            if msg.message == WM_HOTKEY {
                match msg.wParam.0 as i32 {
                    1 => {
                        let _ = app.emit("audio://media-key", "previous");
                    }
                    2 => {
                        let st = app.state::<crate::commands::AppState>();
                        let has_loaded = st.engine.status().track_id.is_some() || st.engine.radio_status().active;
                        if has_loaded {
                            let _ = st.engine.send(crate::audio::engine::EngineCmd::Toggle);
                        } else {
                            let _ = app.emit("audio://media-key", "toggle");
                        }
                    }
                    3 => {
                        let _ = app.emit("audio://media-key", "next");
                    }
                    _ => {}
                }
            }
        }
    }
}
