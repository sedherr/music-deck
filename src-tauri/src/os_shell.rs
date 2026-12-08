//! Safe, interpreter-free OS shell actions (URL open, local file/folder open, reveal in file manager).
//!
//! Security invariant (P0-1):
//! Never invoke `cmd /C` or any shell interpreter on URLs or file paths.
//! On Windows, call native Win32 Shell APIs (`ShellExecuteW`, `SHOpenFolderAndSelectItems`)
//! with explicit wide strings.

use std::path::Path;

use crate::scout;

/// Opens a validated public `https://` URL in the user's default browser without invoking a shell.
pub fn open_https_url(raw: &str) -> Result<(), String> {
    let valid = scout::validate_external_url(raw)
        .ok_or_else(|| "Only public https:// URLs without credentials or control characters can be opened".to_string())?;
    open_target_native(&valid)
}

/// Opens an existing local file or directory using the OS default association without invoking a shell.
pub fn open_local_path(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("path does not exist: {}", path.display()));
    }
    let target = crate::paths::display_path(&path.to_string_lossy());
    open_target_native(&target)
}

/// Reveals a local file or directory in the OS file manager (selecting the item on Windows/macOS).
#[allow(dead_code)]
pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("path does not exist: {}", path.display()));
    }
    let display = crate::paths::display_path(&path.to_string_lossy());

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        use windows::Win32::UI::Shell::{ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName};

        let wide: Vec<u16> = std::ffi::OsStr::new(&display)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let mut pidl = std::ptr::null_mut();
            let parse_res = SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None);
            let res = match parse_res {
                Ok(()) if !pidl.is_null() => {
                    let open_res = SHOpenFolderAndSelectItems(pidl, None, 0);
                    ILFree(Some(pidl));
                    open_res.map_err(|e| format!("SHOpenFolderAndSelectItems failed: {e}"))
                }
                Ok(()) => Err("SHParseDisplayName returned null PIDL".to_string()),
                Err(e) => Err(format!("SHParseDisplayName failed: {e}")),
            };
            if com_hr.is_ok() {
                CoUninitialize();
            }
            res
        }
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-R", "--", &display])
            .spawn()
            .map_err(|e| format!("reveal path: {e}"))?;
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let parent = path
            .parent()
            .map(|p| crate::paths::display_path(&p.to_string_lossy()))
            .unwrap_or(display);
        std::process::Command::new("xdg-open")
            .arg(&parent)
            .spawn()
            .map_err(|e| format!("reveal path: {e}"))?;
        Ok(())
    }
}

fn open_target_native(target: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        let wide_target: Vec<u16> = std::ffi::OsStr::new(target)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let hinst = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(wide_target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = hinst.0 as isize;
        if code <= 32 {
            return Err(format!("ShellExecuteW failed with code {code}"));
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["--", target])
            .spawn()
            .map_err(|e| format!("open target: {e}"))?;
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(|e| format!("open target: {e}"))?;
        Ok(())
    }
}
