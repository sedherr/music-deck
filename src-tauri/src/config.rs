//! Persistent cross-platform user configuration (`config.json`).
//!
//! Resolution precedence:
//! 1. Explicit environment variables (`MUSIC_CORE_INDEX_ROOT`, `MUSIC_CORE_URL`, etc.)
//! 2. Persisted `config.json` in the OS config directory (`%APPDATA%\music-deck\config.json` on
//!    Windows, `~/Library/Application Support/music-deck/config.json` on macOS,
//!    `$XDG_CONFIG_HOME/music-deck/config.json` on Linux).
//! 3. Auto-detected legacy `D:\Music_Index\catalog.sqlite` on Windows (`ExternalCore` mode)
//!    so existing power-user setups continue working untouched.
//! 4. Clean `Standalone` defaults (triggers First-Run Onboarding when no folders are configured).

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use serde::{Deserialize, Serialize};

use crate::paths;

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum CatalogMode {
    Standalone,
    ExternalCore,
}

impl Default for CatalogMode {
    fn default() -> Self {
        Self::Standalone
    }
}

pub fn default_global_hotkeys() -> HashMap<String, String> {
    let mut m = HashMap::new();
    m.insert("previous".into(), "F9".into());
    m.insert("toggle".into(), "F10".into());
    m.insert("next".into(), "F11".into());
    m
}

pub const DEFAULT_STEM_CACHE_CAP_GB: u32 = 2;
pub const MIN_STEM_CACHE_CAP_GB: u32 = 1;
pub const MAX_STEM_CACHE_CAP_GB: u32 = 500;

fn default_stem_cache_cap_gb() -> u32 {
    DEFAULT_STEM_CACHE_CAP_GB
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
#[serde(default)]
pub struct AppConfig {
    pub version: u32,
    pub mode: CatalogMode,
    pub library_folders: Vec<String>,
    pub external_index_root: Option<String>,
    pub core_url: Option<String>,
    pub core_dir: Option<String>,
    pub core_bearer_token: Option<String>,
    pub core_tailscale_enabled: bool,
    pub core_tailscale_ip: Option<String>,
    pub stems_root: Option<String>,
    #[serde(default = "default_stem_cache_cap_gb")]
    pub stem_cache_cap_gb: u32,
    #[serde(default)]
    pub stem_gpu_cuda_enabled: bool,
    pub packs_root: Option<String>,
    pub ableton_path: Option<String>,
    pub global_hotkeys: HashMap<String, String>,
    pub check_updates: bool,
    pub onboarding_completed: bool,
    pub move_template: String,
    pub move_to_library_enabled: bool,
    pub ingest_root: Option<String>,
    pub incoming_folders: Vec<String>,
    pub context_menu_enabled: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            mode: CatalogMode::Standalone,
            library_folders: Vec::new(),
            external_index_root: None,
            core_url: None,
            core_dir: None,
            core_bearer_token: None,
            core_tailscale_enabled: false,
            core_tailscale_ip: None,
            stems_root: None,
            stem_cache_cap_gb: DEFAULT_STEM_CACHE_CAP_GB,
            stem_gpu_cuda_enabled: false,
            packs_root: None,
            ableton_path: None,
            global_hotkeys: default_global_hotkeys(),
            check_updates: true,
            onboarding_completed: false,
            move_template: crate::file_ops::DEFAULT_MOVE_TEMPLATE.to_string(),
            move_to_library_enabled: false,
            ingest_root: None,
            incoming_folders: Vec::new(),
            context_menu_enabled: false,
        }
    }
}

static STATE: OnceLock<RwLock<AppConfig>> = OnceLock::new();

pub fn config_dir() -> PathBuf {
    if let Ok(v) = std::env::var("MUSIC_DECK_CONFIG_DIR") {
        let t = v.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("music-deck")
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.json")
}

pub fn local_data_dir() -> PathBuf {
    if let Ok(v) = std::env::var("MUSIC_DECK_DATA_DIR") {
        let t = v.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("music-deck")
        .join("data")
}

fn detect_initial_config() -> AppConfig {
    // 1. If explicit MUSIC_CORE_INDEX_ROOT env var is present, respect ExternalCore mode.
    if let Ok(idx) = std::env::var("MUSIC_CORE_INDEX_ROOT") {
        let trimmed = idx.trim();
        if !trimmed.is_empty() {
            return AppConfig {
                mode: CatalogMode::ExternalCore,
                external_index_root: Some(trimmed.trim_end_matches(['\\', '/']).to_string()),
                onboarding_completed: true,
                ..AppConfig::default()
            };
        }
    }

    // 2. Auto-detect existing Windows D:\Music_Index\catalog.sqlite power-user setup.
    #[cfg(windows)]
    {
        let legacy_cat = paths::to_unc_path(r"D:\Music_Index\catalog.sqlite");
        if legacy_cat.is_file() {
            return AppConfig {
                mode: CatalogMode::ExternalCore,
                external_index_root: Some(paths::DEFAULT_INDEX_ROOT.to_string()),
                stems_root: Some(paths::DEFAULT_STEMS_ROOT.to_string()),
                packs_root: Some(paths::DEFAULT_PACKS_ROOT.to_string()),
                onboarding_completed: true,
                ..AppConfig::default()
            };
        }
    }

    // 3. Brand-new public install: clean standalone defaults.
    AppConfig::default()
}

fn load_from_disk() -> AppConfig {
    let path = config_file();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(mut parsed) = serde_json::from_str::<AppConfig>(&raw) {
            if parsed.version == 0 {
                parsed.version = CONFIG_VERSION;
            }
            return parsed;
        }
    }
    detect_initial_config()
}

fn lock() -> &'static RwLock<AppConfig> {
    STATE.get_or_init(|| RwLock::new(load_from_disk()))
}

pub fn get() -> AppConfig {
    lock().read().map(|g| g.clone()).unwrap_or_default()
}

pub fn save(mut cfg: AppConfig) -> Result<AppConfig, String> {
    cfg.version = CONFIG_VERSION;
    // Normalize and deduplicate library folders.
    let mut seen = std::collections::HashSet::new();
    let mut clean_folders = Vec::new();
    for f in cfg.library_folders.drain(..) {
        let trimmed = f.trim().trim_end_matches(['\\', '/']).to_string();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(paths::compare_key(&trimmed)) {
            clean_folders.push(trimmed);
        }
    }
    cfg.library_folders = clean_folders;

    // Normalize and validate stems_root if configured (must not point into read-only music roots).
    if let Some(raw_stems) = cfg.stems_root.take() {
        let trimmed = raw_stems.trim().trim_end_matches(['\\', '/']).to_string();
        if !trimmed.is_empty() {
            paths::assert_writable(&trimmed)?;
            for folder in &cfg.library_folders {
                if paths::is_inside_root(&trimmed, folder) || paths::is_inside_root(folder, &trimmed) {
                    return Err(format!(
                        "Stem cache folder ({trimmed}) must be separate from read-only library folder ({folder})"
                    ));
                }
            }
            cfg.stems_root = Some(trimmed);
        }
    }
    cfg.stem_cache_cap_gb = if cfg.stem_cache_cap_gb == 0 {
        DEFAULT_STEM_CACHE_CAP_GB
    } else {
        cfg.stem_cache_cap_gb.clamp(MIN_STEM_CACHE_CAP_GB, MAX_STEM_CACHE_CAP_GB)
    };

    // Normalize and validate dedicated writable ingest_root if configured.
    if let Some(raw_ingest) = cfg.ingest_root.take() {
        let trimmed = raw_ingest.trim().trim_end_matches(['\\', '/']).to_string();
        if !trimmed.is_empty() {
            // Validate against both existing read-only roots and the new cfg.library_folders.
            paths::validate_ingest_root(&trimmed)?;
            for folder in &cfg.library_folders {
                if paths::is_inside_root(&trimmed, folder) || paths::is_inside_root(folder, &trimmed) {
                    return Err(format!(
                        "Ingestion folder ({trimmed}) must be separate from read-only library folder ({folder})"
                    ));
                }
            }
            cfg.ingest_root = Some(trimmed);
        }
    }

    // Incoming folders must stay clear of the library (the tagger treats files there as
    // uncatalogued downloads). Checked against the folders being saved, not the old config.
    for inc in &cfg.incoming_folders {
        paths::validate_incoming_folder(inc, &cfg.library_folders)?;
    }

    let file = config_file();
    let file_str = file.to_string_lossy().to_string();
    let writable_target = paths::assert_writable(&file_str)?;
    if let Some(parent) = writable_target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create config dir: {e}"))?;
    }
    let tmp = writable_target.with_extension("json.tmp");
    let tmp_str = tmp.to_string_lossy().to_string();
    let writable_tmp = paths::assert_writable(&tmp_str)?;
    let json = serde_json::to_string_pretty(&cfg).map_err(|e| format!("serialize config: {e}"))?;
    fs::write(&writable_tmp, json).map_err(|e| format!("write config tmp: {e}"))?;
    fs::rename(&writable_tmp, &writable_target).map_err(|e| format!("commit config: {e}"))?;

    if let Ok(mut g) = lock().write() {
        *g = cfg.clone();
    }
    Ok(cfg)
}

#[cfg(test)]
pub fn replace_in_memory_for_test(cfg: AppConfig) {
    if let Ok(mut g) = lock().write() {
        *g = cfg;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_config_backward_compatible_deserialization() {
        let legacy_json = r#"{
            "version": 1,
            "mode": "external_core",
            "library_folders": ["D:\\Music"],
            "external_index_root": "D:\\Music_Index",
            "core_url": "http://127.0.0.1:7700",
            "onboarding_completed": true
        }"#;
        let parsed: AppConfig = serde_json::from_str(legacy_json).expect("legacy AppConfig must parse");
        assert_eq!(parsed.mode, CatalogMode::ExternalCore);
        assert_eq!(parsed.core_bearer_token, None);
        assert!(!parsed.core_tailscale_enabled);
        assert_eq!(parsed.core_tailscale_ip, None);
    }
}
