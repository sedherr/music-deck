//! Cross-OS file-manager context menu registration ("Play in music-deck" and
//! "Add to current playlist in music-deck"), toggleable from Settings without admin elevation.
//!
//! - Windows: `HKCU\Software\Classes\...` (`Directory` + `SystemFileAssociations\.{ext}`)
//! - macOS:   `~/Library/Services/*.workflow` Quick Actions
//! - Linux:   `~/.local/share/kio/servicemenus/music-deck.desktop` + Nautilus scripts

use serde::{Deserialize, Serialize};

#[cfg(not(windows))]
use std::fs;
#[cfg(not(windows))]
use std::path::PathBuf;

use crate::paths;

pub const CONTEXT_AUDIO_EXTS: &[&str] = &[
    "flac", "fla", "mp3", "m4a", "aac", "ogg", "opus", "wav", "aiff", "aif", "wv", "ape", "alac",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellMenuStatus {
    pub enabled: bool,
    pub supported: bool,
    pub platform: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellOpenPayload {
    /// `"play"` | `"enqueue"`
    pub action: String,
    pub paths: Vec<String>,
}

/// Parses `--play` / `--enqueue` CLI arguments from process args (either cold launch
/// or forwarded by `tauri-plugin-single-instance`).
pub fn parse_cli_open_args(args: &[String]) -> Option<ShellOpenPayload> {
    let mut action: Option<&str> = None;
    let mut out_paths = Vec::new();
    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--play" {
            action = Some("play");
        } else if arg == "--enqueue" {
            action = Some("enqueue");
        } else if !arg.starts_with('-') && action.is_some() {
            out_paths.push(arg.clone());
        }
    }
    let act = action?;
    if out_paths.is_empty() {
        return None;
    }
    Some(ShellOpenPayload {
        action: act.to_string(),
        paths: out_paths,
    })
}

fn current_exe_str() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    Ok(paths::display_path(&exe.to_string_lossy()))
}

pub fn get_status(config_enabled: bool) -> ShellMenuStatus {
    let platform = std::env::consts::OS.to_string();
    #[cfg(windows)]
    {
        let installed = windows_is_registered();
        ShellMenuStatus {
            enabled: installed,
            supported: true,
            platform,
            detail: if installed {
                "Registered in Explorer for audio files and folders (HKCU)".into()
            } else if config_enabled {
                "Not registered yet in Explorer".into()
            } else {
                "Disabled — toggle on to add Explorer right-click actions".into()
            },
        }
    }
    #[cfg(target_os = "macos")]
    {
        let installed = macos_is_registered();
        ShellMenuStatus {
            enabled: installed,
            supported: true,
            platform,
            detail: if installed {
                "Installed Finder Quick Actions in ~/Library/Services".into()
            } else {
                "Disabled — toggle on to install Finder Quick Actions".into()
            },
        }
    }
    #[cfg(target_os = "linux")]
    {
        let installed = linux_is_registered();
        ShellMenuStatus {
            enabled: installed,
            supported: true,
            platform,
            detail: if installed {
                "Installed file manager actions (Dolphin / Nautilus)".into()
            } else {
                "Disabled — toggle on to install file manager actions".into()
            },
        }
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = config_enabled;
        ShellMenuStatus {
            enabled: false,
            supported: false,
            platform,
            detail: "Not supported on this platform".into(),
        }
    }
}

pub fn set_enabled(enable: bool) -> Result<ShellMenuStatus, String> {
    #[cfg(windows)]
    {
        if enable {
            windows_register(&current_exe_str()?)?;
        } else {
            windows_unregister()?;
        }
        Ok(get_status(enable))
    }
    #[cfg(target_os = "macos")]
    {
        if enable {
            macos_register(&current_exe_str()?)?;
        } else {
            macos_unregister()?;
        }
        Ok(get_status(enable))
    }
    #[cfg(target_os = "linux")]
    {
        if enable {
            linux_register(&current_exe_str()?)?;
        } else {
            linux_unregister()?;
        }
        Ok(get_status(enable))
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = enable;
        Err("Context menu registration is not supported on this OS".into())
    }
}

// ================================================================== Windows

#[cfg(windows)]
fn run_reg(args: &[&str]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("reg.exe failed: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("reg.exe error: {}", stderr.trim()));
    }
    Ok(())
}

#[cfg(windows)]
fn windows_is_registered() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("reg.exe")
        .args([
            "query",
            r"HKCU\Software\Classes\Directory\shell\music-deck-enqueue",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(windows)]
fn windows_reg_verb(base_key: &str, verb_id: &str, label: &str, exe: &str, flag: &str) -> Result<(), String> {
    let verb_key = format!(r"{base_key}\shell\{verb_id}");
    let cmd_key = format!(r"{verb_key}\command");
    let cmd_val = format!("\"{exe}\" {flag} \"%1\"");
    run_reg(&["add", &verb_key, "/ve", "/t", "REG_SZ", "/d", label, "/f"])?;
    run_reg(&["add", &verb_key, "/v", "Icon", "/t", "REG_SZ", "/d", exe, "/f"])?;
    run_reg(&["add", &cmd_key, "/ve", "/t", "REG_SZ", "/d", &cmd_val, "/f"])?;
    Ok(())
}

#[cfg(windows)]
fn windows_register(exe: &str) -> Result<(), String> {
    let mut roots = vec![r"HKCU\Software\Classes\Directory".to_string()];
    for ext in CONTEXT_AUDIO_EXTS {
        roots.push(format!(r"HKCU\Software\Classes\SystemFileAssociations\.{ext}"));
    }
    for root in &roots {
        windows_reg_verb(root, "music-deck-play", "Play in music-deck", exe, "--play")?;
        windows_reg_verb(
            root,
            "music-deck-enqueue",
            "Add to current playlist in music-deck",
            exe,
            "--enqueue",
        )?;
    }
    Ok(())
}

#[cfg(windows)]
fn windows_unregister() -> Result<(), String> {
    let mut keys = vec![
        r"HKCU\Software\Classes\Directory\shell\music-deck-play".to_string(),
        r"HKCU\Software\Classes\Directory\shell\music-deck-enqueue".to_string(),
    ];
    for ext in CONTEXT_AUDIO_EXTS {
        keys.push(format!(
            r"HKCU\Software\Classes\SystemFileAssociations\.{ext}\shell\music-deck-play"
        ));
        keys.push(format!(
            r"HKCU\Software\Classes\SystemFileAssociations\.{ext}\shell\music-deck-enqueue"
        ));
    }
    for k in &keys {
        // Ignore missing keys when unregistering.
        let _ = run_reg(&["delete", k, "/f"]);
    }
    Ok(())
}

// ================================================================== macOS

#[cfg(target_os = "macos")]
fn macos_services_dir() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or("Could not resolve home directory")?;
    Ok(home.join("Library").join("Services"))
}

#[cfg(target_os = "macos")]
fn macos_is_registered() -> bool {
    macos_services_dir()
        .map(|d| d.join("Add to current playlist in music-deck.workflow").exists())
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn macos_write_workflow(dir: &PathBuf, name: &str, exe: &str, flag: &str) -> Result<(), String> {
    let wf = dir.join(format!("{name}.workflow")).join("Contents");
    let wf_str = wf.to_string_lossy().to_string();
    paths::assert_writable(&wf_str)?;
    fs::create_dir_all(&wf).map_err(|e| format!("create workflow dir: {e}"))?;

    let info_plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>NSServices</key>
  <array>
    <dict>
      <key>NSMenuItem</key>
      <dict><key>default</key><string>{name}</string></dict>
      <key>NSMessage</key><string>runWorkflowAsService</string>
      <key>NSSendFileTypes</key>
      <array>
        <string>public.audio</string>
        <string>public.folder</string>
      </array>
    </dict>
  </array>
</dict>
</plist>
"#
    );
    let escaped_exe = exe.replace('\'', "'\\''");
    let script = format!("'{escaped_exe}' {flag} \"$@\" &");
    let doc_wflow = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>AMApplicationBuild</key><string>523</string>
  <key>AMApplicationVersion</key><string>2.10</string>
  <key>AMDocumentVersion</key><string>2</string>
  <key>actions</key>
  <array>
    <dict>
      <key>action</key>
      <dict>
        <key>AMActionVersion</key><string>2.0.3</string>
        <key>AMApplication</key><array><string>Automator</string></array>
        <key>AMParameterProperties</key><dict/>
        <key>ActionBundlePath</key><string>/System/Library/Automator/Run Shell Script.action</string>
        <key>ActionName</key><string>Run Shell Script</string>
        <key>ActionParameters</key>
        <dict>
          <key>COMMAND_STRING</key><string>{script}</string>
          <key>CheckedForUserDefaultShell</key><true/>
          <key>inputMethod</key><integer>1</integer>
          <key>shell</key><string>/bin/zsh</string>
          <key>source</key><string></string>
        </dict>
        <key>BundleIdentifier</key><string>com.apple.RunShellScript</string>
      </dict>
    </dict>
  </array>
  <key>workflowMetaData</key>
  <dict>
    <key>serviceInputTypeIdentifier</key><string>com.apple.Automator.fileSystemObject</string>
    <key>serviceOutputTypeIdentifier</key><string>com.apple.Automator.nothing</string>
    <key>workflowTypeIdentifier</key><string>com.apple.Automator.servicesMenu</string>
  </dict>
</dict>
</plist>
"#
    );
    fs::write(wf.join("Info.plist"), info_plist).map_err(|e| format!("write Info.plist: {e}"))?;
    fs::write(wf.join("document.wflow"), doc_wflow).map_err(|e| format!("write document.wflow: {e}"))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_register(exe: &str) -> Result<(), String> {
    let dir = macos_services_dir()?;
    macos_write_workflow(&dir, "Play in music-deck", exe, "--play")?;
    macos_write_workflow(&dir, "Add to current playlist in music-deck", exe, "--enqueue")?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_unregister() -> Result<(), String> {
    let dir = macos_services_dir()?;
    for name in [
        "Play in music-deck.workflow",
        "Add to current playlist in music-deck.workflow",
    ] {
        let p = dir.join(name);
        if p.exists() {
            paths::assert_writable(&p.to_string_lossy())?;
            let _ = fs::remove_dir_all(&p);
        }
    }
    Ok(())
}

// ================================================================== Linux

#[cfg(target_os = "linux")]
fn linux_kio_path() -> Result<PathBuf, String> {
    let data = dirs::data_local_dir().ok_or("Could not resolve XDG data dir")?;
    Ok(data.join("kio").join("servicemenus").join("music-deck.desktop"))
}

#[cfg(target_os = "linux")]
fn linux_nautilus_dir() -> Result<PathBuf, String> {
    let data = dirs::data_local_dir().ok_or("Could not resolve XDG data dir")?;
    Ok(data.join("nautilus").join("scripts"))
}

#[cfg(target_os = "linux")]
fn linux_is_registered() -> bool {
    linux_kio_path().map(|p| p.exists()).unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn linux_register(exe: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let kio = linux_kio_path()?;
    paths::assert_writable(&kio.to_string_lossy())?;
    if let Some(p) = kio.parent() {
        fs::create_dir_all(p).map_err(|e| format!("mkdir kio: {e}"))?;
    }
    let desktop = format!(
        "[Desktop Entry]\nType=Service\nMimeType=audio/*;inode/directory;\nActions=musicDeckPlay;musicDeckEnqueue;\n\n[Desktop Action musicDeckPlay]\nName=Play in music-deck\nExec=\"{exe}\" --play %F\n\n[Desktop Action musicDeckEnqueue]\nName=Add to current playlist in music-deck\nExec=\"{exe}\" --enqueue %F\n"
    );
    fs::write(&kio, desktop).map_err(|e| format!("write kio desktop: {e}"))?;

    let naut = linux_nautilus_dir()?;
    paths::assert_writable(&naut.to_string_lossy())?;
    fs::create_dir_all(&naut).map_err(|e| format!("mkdir nautilus: {e}"))?;
    for (fname, flag) in [
        ("Play in music-deck", "--play"),
        ("Add to current playlist in music-deck", "--enqueue"),
    ] {
        let p = naut.join(fname);
        let script = format!("#!/bin/sh\n\"{exe}\" {flag} \"$@\" &\n");
        fs::write(&p, script).map_err(|e| format!("write nautilus script: {e}"))?;
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_unregister() -> Result<(), String> {
    if let Ok(kio) = linux_kio_path() {
        if kio.exists() && paths::assert_writable(&kio.to_string_lossy()).is_ok() {
            let _ = fs::remove_file(&kio);
        }
    }
    if let Ok(naut) = linux_nautilus_dir() {
        for fname in [
            "Play in music-deck",
            "Add to current playlist in music-deck",
        ] {
            let p = naut.join(fname);
            if p.exists() && paths::assert_writable(&p.to_string_lossy()).is_ok() {
                let _ = fs::remove_file(&p);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cli_open_args_handles_play_and_enqueue() {
        let args = vec![
            "music-deck.exe".into(),
            "--enqueue".into(),
            r"D:\Music\2814\Rain Temple".into(),
        ];
        let parsed = parse_cli_open_args(&args).expect("should parse --enqueue");
        assert_eq!(parsed.action, "enqueue");
        assert_eq!(parsed.paths, vec![r"D:\Music\2814\Rain Temple"]);

        let play_args = vec![
            "music-deck.exe".into(),
            "--play".into(),
            r"D:\Music\a.flac".into(),
            r"D:\Music\b.flac".into(),
        ];
        let p2 = parse_cli_open_args(&play_args).expect("should parse --play");
        assert_eq!(p2.action, "play");
        assert_eq!(p2.paths.len(), 2);

        let none = parse_cli_open_args(&["music-deck.exe".into()]);
        assert!(none.is_none());
    }
}
