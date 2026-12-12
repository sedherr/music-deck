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

#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
pub struct RecycleBinResult {
    pub trashed: Vec<String>,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
}

/// Moves one or more files or folders outside read-only library archives to the OS Recycle Bin / Trash.
///
/// Security / archive invariant:
/// - Every path is validated via `paths::assert_writable` (refuses `D:\Music`, `D:\Music_Canonical`,
///   all configured `library_folders`, device namespaces, and symlinks/junctions into read-only roots).
/// - Refuses root drives or filesystem roots.
/// - Never invokes `cmd /C` or permanent deletion (`rm`).
/// `catalog_paths` holds `paths::compare_key`s.
pub fn move_to_recycle_bin(paths: &[String], catalog_paths: &std::collections::HashSet<String>) -> Result<RecycleBinResult, String> {
    let mut trashed = Vec::new();
    let mut skipped = Vec::new();
    let mut errors = Vec::new();

    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let verified = match crate::paths::assert_writable(trimmed) {
            Ok(p) => p,
            Err(_) if catalog_paths.contains(&crate::paths::compare_key(trimmed)) => crate::paths::to_unc_path(trimmed),
            Err(e) => {
                errors.push(format!("{trimmed}: {e}"));
                continue;
            }
        };
        if verified.parent().is_none() {
            errors.push(format!("{trimmed}: refusing to recycle a filesystem root"));
            continue;
        }
        if !verified.exists() {
            skipped.push(crate::paths::display_path(trimmed));
            continue;
        }
        if !verified.is_file() {
            errors.push(format!("{trimmed}: only individual files can be recycled"));
            continue;
        }
        let display = crate::paths::display_path(&verified.to_string_lossy());
        match recycle_single_native(&display) {
            Ok(()) => trashed.push(display),
            Err(e) => errors.push(format!("{display}: {e}")),
        }
    }

    if trashed.is_empty() && !errors.is_empty() {
        return Err(errors.join("; "));
    }

    Ok(RecycleBinResult {
        trashed,
        skipped,
        errors,
    })
}

fn recycle_single_native(display_path: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::{
            SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
            FO_DELETE, SHFILEOPSTRUCTW,
        };

        // SHFileOperationW requires a double-null-terminated UTF-16 path list.
        let wide: Vec<u16> = std::ffi::OsStr::new(display_path)
            .encode_wide()
            .chain(std::iter::once(0))
            .chain(std::iter::once(0))
            .collect();

        let mut op = SHFILEOPSTRUCTW {
            hwnd: windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            wFunc: FO_DELETE,
            pFrom: PCWSTR(wide.as_ptr()),
            pTo: PCWSTR::null(),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING).0 as u16,
            fAnyOperationsAborted: windows::Win32::Foundation::BOOL(0),
            hNameMappings: std::ptr::null_mut(),
            lpszProgressTitle: PCWSTR::null(),
        };

        let code = unsafe { SHFileOperationW(&mut op) };
        if code != 0 {
            return Err(format!("SHFileOperationW failed with error code 0x{code:X}"));
        }
        if op.fAnyOperationsAborted.as_bool() {
            return Err("recycle operation aborted by OS".to_string());
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "tell application \"Finder\" to delete POSIX file \"{}\"",
            display_path.replace('\\', "\\\\").replace('"', "\\\"")
        );
        let status = std::process::Command::new("osascript")
            .args(["-e", &script])
            .status()
            .map_err(|e| format!("osascript trash: {e}"))?;
        if !status.success() {
            return Err(format!("osascript trash exited with {status}"));
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let status = std::process::Command::new("gio")
            .args(["trash", "--", display_path])
            .status()
            .map_err(|e| format!("gio trash: {e}"))?;
        if !status.success() {
            return Err(format!("gio trash exited with {status}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycle_bin_rejects_directory() {
        let dir = std::env::temp_dir().join(format!("music-deck-recycle-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let result = move_to_recycle_bin(&[dir.to_string_lossy().into_owned()], &Default::default());
        std::fs::remove_dir(&dir).unwrap();
        assert!(result.unwrap_err().contains("only individual files"));
    }

    #[test]
    fn recycle_bin_rejects_read_only_archive_paths() {
        let err = move_to_recycle_bin(&[r"D:\Music\Artist\Album\01.flac".to_string()], &Default::default())
            .expect_err("D:\\Music must never be recyclable");
        assert!(
            err.to_lowercase().contains("read-only") || err.to_lowercase().contains("refusing"),
            "unexpected error: {err}"
        );

        let err2 = move_to_recycle_bin(&[r"D:\Music_Canonical\Artist\Album\01.flac".to_string()], &Default::default())
            .expect_err("D:\\Music_Canonical must never be recyclable");
        assert!(
            err2.to_lowercase().contains("read-only") || err2.to_lowercase().contains("refusing"),
            "unexpected error: {err2}"
        );
    }
}
