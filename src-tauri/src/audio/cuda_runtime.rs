//! Opt-in NVIDIA CUDA 12 + cuDNN 9 + ONNX Runtime GPU dynamic runtime manager (Windows x64).
//!
//! Downloads pinned official ONNX Runtime GPU and NVIDIA CUDA 12 / cuDNN 9 redistributables into
//! `%LOCALAPPDATA%\music-deck\runtime\cuda\` with streaming SHA-256 verification, atomic staging,
//! cancellation, and clean removal. Registers the runtime directory via Win32 `AddDllDirectory`
//! before `ort::init_from` so `onnxruntime_providers_cuda.dll` and `cudnn64_9.dll` resolve sibling
//! DLLs without modifying system `PATH`.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::paths;

pub const CUDA_PACK_VERSION: &str = "ort-1.32.0-cu12-cudnn9";
const MANIFEST_SCHEMA_VERSION: u32 = 1;
const MANIFEST_FILENAME: &str = "manifest.json";

pub struct RuntimeArtifact {
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub approx_bytes: u64,
    pub extract_prefix: &'static str,
}

/// Pinned official Windows x64 archives compatible with `ort = "=2.0.0-rc.15"` (`api-31`).
pub const CUDA_ARTIFACTS: &[RuntimeArtifact] = &[
    RuntimeArtifact {
        name: "onnxruntime-win-x64-gpu_cuda12-1.32.0",
        url: "https://github.com/microsoft/onnxruntime/releases/download/v1.32.0/onnxruntime-win-x64-gpu_cuda12-1.32.0.zip",
        sha256: "11b2ee6bc3c25b559503ec52eca14515d6e38dc4c532cc3017644b0f01d83a39",
        approx_bytes: 463_262_000,
        extract_prefix: "/lib/",
    },
    RuntimeArtifact {
        name: "nvidia-cuda-runtime-cu12-12.9.79",
        url: "https://files.pythonhosted.org/packages/59/df/e7c3a360be4f7b93cee39271b792669baeb3846c58a4df6dfcf187a7ffab/nvidia_cuda_runtime_cu12-12.9.79-py3-none-win_amd64.whl",
        sha256: "8e018af8fa02363876860388bd10ccb89eb9ab8fb0aa749aaf58430a9f7c4891",
        approx_bytes: 3_565_000,
        extract_prefix: "nvidia/cuda_runtime/bin/",
    },
    RuntimeArtifact {
        name: "nvidia-nvjitlink-cu12-12.9.86",
        url: "https://files.pythonhosted.org/packages/dd/7e/2eecb277d8a98184d881fb98a738363fd4f14577a4d2d7f8264266e82623/nvidia_nvjitlink_cu12-12.9.86-py3-none-win_amd64.whl",
        sha256: "cc6fcec260ca843c10e34c936921a1c426b351753587fdd638e8cff7b16bb9db",
        approx_bytes: 35_546_000,
        extract_prefix: "nvidia/nvjitlink/bin/",
    },
    RuntimeArtifact {
        name: "nvidia-curand-cu12-10.3.10.19",
        url: "https://files.pythonhosted.org/packages/e5/98/1bd66fd09cbe1a5920cb36ba87029d511db7cca93979e635fd431ad3b6c0/nvidia_curand_cu12-10.3.10.19-py3-none-win_amd64.whl",
        sha256: "e8129e6ac40dc123bd948e33d3e11b4aa617d87a583fa2f21b3210e90c743cde",
        approx_bytes: 68_786_000,
        extract_prefix: "nvidia/curand/bin/",
    },
    RuntimeArtifact {
        name: "nvidia-cufft-cu12-11.4.1.4",
        url: "https://files.pythonhosted.org/packages/20/ee/29955203338515b940bd4f60ffdbc073428f25ef9bfbce44c9a066aedc5c/nvidia_cufft_cu12-11.4.1.4-py3-none-win_amd64.whl",
        sha256: "8e5bfaac795e93f80611f807d42844e8e27e340e0cde270dcb6c65386d795b80",
        approx_bytes: 200_068_000,
        extract_prefix: "nvidia/cufft/bin/",
    },
    RuntimeArtifact {
        name: "nvidia-cublas-cu12-12.9.2.10",
        url: "https://files.pythonhosted.org/packages/20/e2/fc9a0e985249d873150276d5afb02e39a66817fedbf1a385724393e505ed/nvidia_cublas_cu12-12.9.2.10-py3-none-win_amd64.whl",
        sha256: "623f43027d40d44ceadf0043f002bd25cf353e8f13ce90b9a87057019f560661",
        approx_bytes: 553_123_000,
        extract_prefix: "nvidia/cublas/bin/",
    },
    RuntimeArtifact {
        name: "nvidia-cudnn-cu12-9.29.0.40",
        url: "https://files.pythonhosted.org/packages/3e/fe/ed733d2337cdde5af83f6520778c90d5fe6bd5e5cbca16e368e8392ae5f8/nvidia_cudnn_cu12-9.29.0.40-py3-none-win_amd64.whl",
        sha256: "69e3b98a4307d9981cdb9503e252a9c7d1d760ded838b5728db98b714ba97088",
        approx_bytes: 698_351_000,
        extract_prefix: "nvidia/cudnn/bin/",
    },
];

pub const REQUIRED_SENTINEL_DLLS: &[&str] = &[
    "onnxruntime.dll",
    "onnxruntime_providers_cuda.dll",
    "cudart64_12.dll",
    "cublas64_12.dll",
    "cudnn64_9.dll",
    "cufft64_11.dll",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CudaRuntimeManifest {
    pub schema_version: u32,
    pub pack_version: String,
    pub installed_at_utc: String,
    pub total_bytes: u64,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct CudaRuntimeStatus {
    pub supported_platform: bool,
    pub nvidia_gpu_name: Option<String>,
    pub installed: bool,
    pub enabled: bool,
    pub active_provider: Option<String>,
    pub restart_required: bool,
    pub installed_bytes: u64,
    pub pack_version: String,
    pub install_dir: String,
    pub downloading: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct CudaRuntimeProgress {
    #[ts(type = "\"downloading\" | \"verifying\" | \"extracting\" | \"ready\" | \"cancelled\" | \"error\"")]
    pub stage: String,
    pub component_index: u32,
    pub component_count: u32,
    pub component_name: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub message: Option<String>,
}

#[derive(Default)]
struct ActiveOrtState {
    dylib_loaded: bool,
    dylib_has_cuda: bool,
    active_provider: Option<String>,
    last_error: Option<String>,
}

static DOWNLOADING: AtomicBool = AtomicBool::new(false);
static CANCEL_REQUESTED: AtomicBool = AtomicBool::new(false);
static CANCEL_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();
static ACTIVE_STATE: OnceLock<RwLock<ActiveOrtState>> = OnceLock::new();
#[cfg(windows)]
static DEFAULT_DLL_DIRS_SET: OnceLock<()> = OnceLock::new();

const PENDING_REMOVE_MARKER: &str = ".pending_remove";

fn cancel_notify() -> &'static tokio::sync::Notify {
    CANCEL_NOTIFY.get_or_init(tokio::sync::Notify::new)
}

fn state_lock() -> &'static RwLock<ActiveOrtState> {
    ACTIVE_STATE.get_or_init(|| RwLock::new(ActiveOrtState::default()))
}

pub fn record_ort_dylib_loaded(has_cuda: bool) {
    if let Ok(mut g) = state_lock().write() {
        g.dylib_loaded = true;
        g.dylib_has_cuda = has_cuda;
    }
}

pub fn record_active_provider(provider: &str) {
    if let Ok(mut g) = state_lock().write() {
        g.active_provider = Some(provider.to_string());
    }
}

pub fn record_last_error(err: Option<String>) {
    if let Ok(mut g) = state_lock().write() {
        g.last_error = err;
    }
}

pub fn is_downloading() -> bool {
    DOWNLOADING.load(Ordering::Acquire)
}

pub fn request_cancel() {
    CANCEL_REQUESTED.store(true, Ordering::Release);
    cancel_notify().notify_waiters();
}

/// Completes any deferred CUDA runtime directory cleanup left over from a previous session where
/// loaded DLLs prevented immediate removal. Safe to call once early in `main()` before ORT loads.
pub fn cleanup_pending_removal() {
    let dir = cuda_runtime_dir();
    if dir.join(PENDING_REMOVE_MARKER).is_file() && ensure_app_owned_runtime_dir(&dir).is_ok() {
        cleanup_dir_guarded(&dir);
    }
}

/// Ensures `dir` is an app-owned CUDA runtime directory before any recursive delete/replacement.
fn ensure_app_owned_runtime_dir(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        return Ok(());
    }
    if dir.join(MANIFEST_FILENAME).is_file() || dir.join(PENDING_REMOVE_MARKER).is_file() {
        return Ok(());
    }
    let norm = dir.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    if norm.ends_with("/music-deck/runtime/cuda")
        || norm.ends_with("/music-deck/runtime/cuda.staging")
        || norm.ends_with("/music-deck/runtime/cuda.old")
    {
        return Ok(());
    }
    Err(format!(
        "refusing to modify non-runtime directory {} (missing manifest.json)",
        dir.display()
    ))
}

pub fn cuda_runtime_dir() -> PathBuf {
    if let Ok(raw) = std::env::var("MUSIC_DECK_CUDA_RUNTIME_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("music-deck")
        .join("runtime")
        .join("cuda")
}

pub fn cpu_runtime_dir() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("music-deck")
        .join("runtime")
        .join("cpu")
}

pub fn is_installed_at(dir: &Path) -> bool {
    let manifest_path = dir.join(MANIFEST_FILENAME);
    let Ok(raw) = fs::read_to_string(&manifest_path) else {
        return false;
    };
    let Ok(manifest) = serde_json::from_str::<CudaRuntimeManifest>(&raw) else {
        return false;
    };
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION || manifest.pack_version != CUDA_PACK_VERSION {
        return false;
    }
    REQUIRED_SENTINEL_DLLS
        .iter()
        .all(|dll| dir.join(dll).is_file())
}

pub fn installed_bytes_at(dir: &Path) -> u64 {
    let manifest_path = dir.join(MANIFEST_FILENAME);
    if let Ok(raw) = fs::read_to_string(&manifest_path) {
        if let Ok(manifest) = serde_json::from_str::<CudaRuntimeManifest>(&raw) {
            if manifest.total_bytes > 0 {
                return manifest.total_bytes;
            }
        }
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// Resolves the dynamic `onnxruntime` library path and whether its directory includes CUDA EP.
///
/// Order:
/// 1. `ORT_DYLIB_PATH` env var (explicit override)
/// 2. `%LOCALAPPDATA%\music-deck\runtime\cuda\onnxruntime.dll` (when manifest + sentinels valid)
/// 3. `<exe_dir>\onnxruntime.dll` (bundled CPU or local dev DLL)
/// 4. `%LOCALAPPDATA%\music-deck\runtime\cpu\onnxruntime.dll`
pub fn resolve_ort_dylib_path() -> Option<(PathBuf, bool)> {
    #[cfg(windows)]
    let lib_name = "onnxruntime.dll";
    #[cfg(target_os = "macos")]
    let lib_name = "libonnxruntime.dylib";
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let lib_name = "libonnxruntime.so";

    #[cfg(windows)]
    let cuda_ep_name = "onnxruntime_providers_cuda.dll";
    #[cfg(not(windows))]
    let cuda_ep_name = "libonnxruntime_providers_cuda.so";

    if let Ok(raw) = std::env::var("ORT_DYLIB_PATH") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                let has_cuda = p.parent().is_some_and(|d| d.join(cuda_ep_name).is_file());
                return Some((p, has_cuda));
            }
        }
    }

    let cuda_dir = cuda_runtime_dir();
    if is_installed_at(&cuda_dir) {
        let dll = cuda_dir.join(lib_name);
        if dll.is_file() {
            return Some((dll, true));
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let dll = dir.join(lib_name);
            if dll.is_file() {
                let has_cuda = dir.join(cuda_ep_name).is_file();
                return Some((dll, has_cuda));
            }
        }
    }

    let cpu_dll = cpu_runtime_dir().join(lib_name);
    if cpu_dll.is_file() {
        return Some((cpu_dll, false));
    }

    None
}

/// Registers `dir` with the Windows DLL loader search order via `SetDefaultDllDirectories` +
/// `AddDllDirectory` so `onnxruntime_providers_cuda.dll` and `cudnn64_9.dll` resolve sibling DLLs
/// without touching system `PATH`.
#[cfg(windows)]
pub fn register_dll_directory(dir: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::{
        AddDllDirectory, SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
    };

    DEFAULT_DLL_DIRS_SET.get_or_init(|| unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
    });

    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let cookie = unsafe { AddDllDirectory(PCWSTR(wide.as_ptr())) };
    if cookie.is_null() {
        return Err(format!(
            "AddDllDirectory({}) failed: {}",
            dir.display(),
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn register_dll_directory(_dir: &Path) -> Result<(), String> {
    Ok(())
}

pub fn detect_nvidia_gpu_name() -> Option<String> {
    let mut cmd = std::process::Command::new("nvidia-smi");
    cmd.args(["--query-gpu=name", "--format=csv,noheader"])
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
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

pub fn status_snapshot(nvidia_gpu_name: Option<String>) -> CudaRuntimeStatus {
    let dir = cuda_runtime_dir();
    let installed = is_installed_at(&dir);
    let installed_bytes = if installed { installed_bytes_at(&dir) } else { 0 };
    let cfg = crate::config::get();
    let (dylib_loaded, dylib_has_cuda, active_provider, last_error) = state_lock()
        .read()
        .map(|g| {
            (
                g.dylib_loaded,
                g.dylib_has_cuda,
                g.active_provider.clone(),
                g.last_error.clone(),
            )
        })
        .unwrap_or((false, false, None, None));

    // Restart is required if ORT was already loaded without CUDA, or if an active stem session is
    // running on a different provider than the user's saved preference.
    let provider_mismatch = match active_provider.as_deref() {
        Some("CUDA") => !cfg.stem_gpu_cuda_enabled || !installed,
        Some("CPU") => installed && cfg.stem_gpu_cuda_enabled,
        _ => false,
    };
    let restart_required =
        (installed && cfg.stem_gpu_cuda_enabled && dylib_loaded && !dylib_has_cuda) || provider_mismatch;

    CudaRuntimeStatus {
        supported_platform: cfg!(all(target_os = "windows", target_arch = "x86_64")),
        nvidia_gpu_name,
        installed,
        enabled: cfg.stem_gpu_cuda_enabled,
        active_provider,
        restart_required,
        installed_bytes,
        pack_version: CUDA_PACK_VERSION.to_string(),
        install_dir: dir.to_string_lossy().to_string(),
        downloading: is_downloading(),
        last_error,
    }
}

/// Validates that `entry_name` is a safe relative ZIP path ending in `.dll` and matching
/// `extract_prefix`, returning its clean flat filename.
fn safe_dll_basename(entry_name: &str, extract_prefix: &str) -> Option<String> {
    if entry_name.is_empty()
        || entry_name.starts_with('/')
        || entry_name.starts_with('\\')
        || entry_name.contains("..")
        || entry_name.contains(':')
    {
        return None;
    }
    let norm = entry_name.replace('\\', "/");
    if !norm.to_ascii_lowercase().ends_with(".dll") {
        return None;
    }
    let matches_prefix = if extract_prefix.starts_with('/') {
        norm.contains(extract_prefix)
    } else {
        norm.starts_with(extract_prefix)
    };
    if !matches_prefix {
        return None;
    }
    let base = norm.rsplit('/').next()?;
    if base.is_empty() || base == "." || base == ".." {
        return None;
    }
    Some(base.to_string())
}

fn extract_dlls_from_zip(
    archive_path: &Path,
    dest_dir: &Path,
    extract_prefix: &str,
) -> Result<Vec<(String, u64)>, String> {
    let dest_str = dest_dir.to_string_lossy().to_string();
    let writable_dest = paths::assert_writable(&dest_str)?;
    fs::create_dir_all(&writable_dest).map_err(|e| format!("create staging dir: {e}"))?;

    let file = File::open(archive_path)
        .map_err(|e| format!("open archive {}: {e}", archive_path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| format!("invalid zip {}: {e}", archive_path.display()))?;

    let mut extracted = Vec::new();
    for i in 0..zip.len() {
        if CANCEL_REQUESTED.load(Ordering::Acquire) {
            return Err("cancelled".to_string());
        }
        let mut entry = zip
            .by_index(i)
            .map_err(|e| format!("read zip entry {i}: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let Some(basename) = safe_dll_basename(entry.name(), extract_prefix) else {
            continue;
        };
        let out_path = writable_dest.join(&basename);
        let out_str = out_path.to_string_lossy().to_string();
        let writable_out = paths::assert_writable(&out_str)?;
        let mut out_file = File::create(&writable_out)
            .map_err(|e| format!("create {}: {e}", writable_out.display()))?;
        let written = io::copy(&mut entry, &mut out_file)
            .map_err(|e| format!("extract {basename}: {e}"))?;
        extracted.push((basename, written));
    }

    if extracted.is_empty() {
        return Err(format!(
            "no matching DLLs (prefix '{extract_prefix}') found in {}",
            archive_path.display()
        ));
    }
    Ok(extracted)
}

fn cleanup_dir_guarded(dir: &Path) {
    if !dir.exists() {
        return;
    }
    let s = dir.to_string_lossy().to_string();
    if let Ok(w) = paths::assert_writable(&s) {
        let _ = fs::remove_dir_all(&w);
    }
}

fn remove_file_guarded(path: &Path) {
    if !path.exists() {
        return;
    }
    let s = path.to_string_lossy().to_string();
    if let Ok(w) = paths::assert_writable(&s) {
        let _ = fs::remove_file(&w);
    }
}

fn commit_staging_dir(staging: &Path, target: &Path, manifest: &CudaRuntimeManifest) -> Result<(), String> {
    let manifest_path = staging.join(MANIFEST_FILENAME);
    let manifest_str = manifest_path.to_string_lossy().to_string();
    let writable_manifest = paths::assert_writable(&manifest_str)?;
    let json = serde_json::to_string_pretty(manifest).map_err(|e| format!("serialize manifest: {e}"))?;
    fs::write(&writable_manifest, json).map_err(|e| format!("write manifest: {e}"))?;

    let staging_str = staging.to_string_lossy().to_string();
    let writable_staging = paths::assert_writable(&staging_str)?;
    let target_str = target.to_string_lossy().to_string();
    let writable_target = paths::assert_writable(&target_str)?;

    if let Some(parent) = writable_target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create runtime parent dir: {e}"))?;
    }

    let backup = target.with_extension("old");
    if backup.exists() {
        cleanup_dir_guarded(&backup);
    }
    let had_existing = writable_target.exists();
    if had_existing {
        let backup_str = backup.to_string_lossy().to_string();
        let writable_backup = paths::assert_writable(&backup_str)?;
        fs::rename(&writable_target, &writable_backup)
            .map_err(|e| format!("move previous CUDA runtime aside: {e}"))?;
    }
    if let Err(e) = fs::rename(&writable_staging, &writable_target) {
        if had_existing {
            let backup_str = backup.to_string_lossy().to_string();
            if let Ok(writable_backup) = paths::assert_writable(&backup_str) {
                let _ = fs::rename(&writable_backup, &writable_target);
            }
        }
        return Err(format!("commit CUDA runtime dir: {e}"));
    }
    if had_existing {
        cleanup_dir_guarded(&backup);
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Downloads, SHA-256 verifies, extracts, and commits the pinned CUDA 12 / cuDNN 9 / ORT GPU pack.
pub async fn install_cuda_runtime_with_progress<F>(on_progress: F) -> Result<CudaRuntimeStatus, String>
where
    F: Fn(CudaRuntimeProgress) + Send + Sync + 'static,
{
    if !cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        return Err("CUDA runtime auto-download is supported on Windows x64 only.".to_string());
    }
    if DOWNLOADING.swap(true, Ordering::AcqRel) {
        return Err("CUDA runtime download is already in progress.".to_string());
    }
    CANCEL_REQUESTED.store(false, Ordering::Release);
    record_last_error(None);

    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            DOWNLOADING.store(false, Ordering::Release);
        }
    }
    let _guard = Guard;

    let target_dir = cuda_runtime_dir();
    ensure_app_owned_runtime_dir(&target_dir)?;
    let staging_dir = target_dir.with_extension("staging");
    cleanup_dir_guarded(&staging_dir);

    let staging_str = staging_dir.to_string_lossy().to_string();
    let writable_staging = paths::assert_writable(&staging_str)?;
    fs::create_dir_all(&writable_staging).map_err(|e| format!("create staging dir: {e}"))?;

    let total_expected: u64 = CUDA_ARTIFACTS.iter().map(|a| a.approx_bytes).sum();
    let count = CUDA_ARTIFACTS.len() as u32;
    let client = reqwest::Client::builder()
        .https_only(true)
        .user_agent(format!("music-deck/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(20))
        .read_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| format!("build HTTP client: {e}"))?;

    let mut cumulative_downloaded: u64 = 0;
    let mut extracted_files: Vec<String> = Vec::new();
    let mut extracted_bytes: u64 = 0;

    let result: Result<(), String> = async {
        for (idx, art) in CUDA_ARTIFACTS.iter().enumerate() {
            if CANCEL_REQUESTED.load(Ordering::Acquire) {
                return Err("cancelled".to_string());
            }
            let comp_idx = (idx + 1) as u32;
            on_progress(CudaRuntimeProgress {
                stage: "downloading".into(),
                component_index: comp_idx,
                component_count: count,
                component_name: art.name.to_string(),
                downloaded_bytes: cumulative_downloaded,
                total_bytes: total_expected,
                message: None,
            });

            let req_cancel = cancel_notify().notified();
            tokio::pin!(req_cancel);
            req_cancel.as_mut().enable();
            if CANCEL_REQUESTED.load(Ordering::Acquire) {
                return Err("cancelled".to_string());
            }
            let resp = tokio::select! {
                _ = &mut req_cancel => return Err("cancelled".to_string()),
                r = client.get(art.url).send() => r.map_err(|e| format!("download {} failed: {e}", art.name))?,
            };
            if !resp.status().is_success() {
                return Err(format!(
                    "download {} returned HTTP {}",
                    art.name,
                    resp.status().as_u16()
                ));
            }

            let archive_path = writable_staging.join(format!("{}.archive.tmp", art.name));
            let archive_str = archive_path.to_string_lossy().to_string();
            let writable_archive = paths::assert_writable(&archive_str)?;
            let mut out = File::create(&writable_archive)
                .map_err(|e| format!("create temp archive {}: {e}", art.name))?;

            let mut hasher = Sha256::new();
            let mut stream = resp.bytes_stream();
            let mut last_emit_bytes = cumulative_downloaded;
            let mut artifact_bytes: u64 = 0;
            let max_artifact_bytes = art.approx_bytes.saturating_mul(2).max(64 * 1024 * 1024);

            loop {
                let chunk_cancel = cancel_notify().notified();
                tokio::pin!(chunk_cancel);
                chunk_cancel.as_mut().enable();
                if CANCEL_REQUESTED.load(Ordering::Acquire) {
                    drop(out);
                    remove_file_guarded(&writable_archive);
                    return Err("cancelled".to_string());
                }
                let next_chunk = tokio::select! {
                    _ = &mut chunk_cancel => {
                        drop(out);
                        remove_file_guarded(&writable_archive);
                        return Err("cancelled".to_string());
                    }
                    c = stream.next() => c,
                };
                let Some(chunk_res) = next_chunk else { break };
                let chunk = chunk_res.map_err(|e| format!("read stream {}: {e}", art.name))?;
                artifact_bytes = artifact_bytes.saturating_add(chunk.len() as u64);
                if artifact_bytes > max_artifact_bytes {
                    drop(out);
                    remove_file_guarded(&writable_archive);
                    return Err(format!(
                        "download {} exceeded maximum size cap ({} bytes)",
                        art.name, max_artifact_bytes
                    ));
                }
                out.write_all(&chunk)
                    .map_err(|e| format!("write temp archive {}: {e}", art.name))?;
                hasher.update(&chunk);
                cumulative_downloaded = cumulative_downloaded.saturating_add(chunk.len() as u64);
                if cumulative_downloaded.saturating_sub(last_emit_bytes) >= 2 * 1024 * 1024 {
                    last_emit_bytes = cumulative_downloaded;
                    on_progress(CudaRuntimeProgress {
                        stage: "downloading".into(),
                        component_index: comp_idx,
                        component_count: count,
                        component_name: art.name.to_string(),
                        downloaded_bytes: cumulative_downloaded.min(total_expected),
                        total_bytes: total_expected,
                        message: None,
                    });
                }
            }
            out.flush().map_err(|e| format!("flush {}: {e}", art.name))?;
            drop(out);

            on_progress(CudaRuntimeProgress {
                stage: "verifying".into(),
                component_index: comp_idx,
                component_count: count,
                component_name: art.name.to_string(),
                downloaded_bytes: cumulative_downloaded.min(total_expected),
                total_bytes: total_expected,
                message: None,
            });

            let actual_sha = hex_lower(&hasher.finalize());
            if !actual_sha.eq_ignore_ascii_case(art.sha256) {
                remove_file_guarded(&writable_archive);
                return Err(format!(
                    "SHA-256 mismatch for {}: expected {}, got {}",
                    art.name, art.sha256, actual_sha
                ));
            }

            on_progress(CudaRuntimeProgress {
                stage: "extracting".into(),
                component_index: comp_idx,
                component_count: count,
                component_name: art.name.to_string(),
                downloaded_bytes: cumulative_downloaded.min(total_expected),
                total_bytes: total_expected,
                message: None,
            });

            let arch_clone = writable_archive.clone();
            let stage_clone = writable_staging.clone();
            let prefix = art.extract_prefix;
            let files = tokio::task::spawn_blocking(move || {
                extract_dlls_from_zip(&arch_clone, &stage_clone, prefix)
            })
            .await
            .map_err(|e| format!("extract join {}: {e}", art.name))??;

            remove_file_guarded(&writable_archive);
            for (fname, sz) in files {
                extracted_bytes = extracted_bytes.saturating_add(sz);
                if !extracted_files.contains(&fname) {
                    extracted_files.push(fname);
                }
            }
        }

        for sentinel in REQUIRED_SENTINEL_DLLS {
            if !writable_staging.join(sentinel).is_file() {
                return Err(format!("missing required CUDA runtime DLL after extraction: {sentinel}"));
            }
        }

        extracted_files.sort();
        let manifest = CudaRuntimeManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            pack_version: CUDA_PACK_VERSION.to_string(),
            installed_at_utc: chrono::Utc::now().to_rfc3339(),
            total_bytes: extracted_bytes,
            files: extracted_files,
        };
        commit_staging_dir(&writable_staging, &target_dir, &manifest)?;
        Ok(())
    }
    .await;

    // Clear downloading flag BEFORE emitting terminal events or building the return snapshot.
    drop(_guard);

    match result {
        Ok(()) => {
            let mut cfg = crate::config::get();
            cfg.stem_gpu_cuda_enabled = true;
            if let Err(e) = crate::config::save(cfg) {
                let msg = format!("CUDA runtime downloaded, but saving config failed: {e}");
                record_last_error(Some(msg.clone()));
                on_progress(CudaRuntimeProgress {
                    stage: "error".into(),
                    component_index: count,
                    component_count: count,
                    component_name: CUDA_PACK_VERSION.to_string(),
                    downloaded_bytes: total_expected,
                    total_bytes: total_expected,
                    message: Some(msg.clone()),
                });
                return Err(msg);
            }
            on_progress(CudaRuntimeProgress {
                stage: "ready".into(),
                component_index: count,
                component_count: count,
                component_name: CUDA_PACK_VERSION.to_string(),
                downloaded_bytes: total_expected,
                total_bytes: total_expected,
                message: Some("NVIDIA CUDA stem runtime installed".into()),
            });
            let gpu = tokio::task::spawn_blocking(detect_nvidia_gpu_name)
                .await
                .ok()
                .flatten();
            Ok(status_snapshot(gpu))
        }
        Err(e) if e == "cancelled" => {
            cleanup_dir_guarded(&staging_dir);
            on_progress(CudaRuntimeProgress {
                stage: "cancelled".into(),
                component_index: 0,
                component_count: count,
                component_name: String::new(),
                downloaded_bytes: 0,
                total_bytes: total_expected,
                message: Some("Download cancelled".into()),
            });
            Err("CUDA runtime download cancelled.".to_string())
        }
        Err(e) => {
            cleanup_dir_guarded(&staging_dir);
            record_last_error(Some(e.clone()));
            on_progress(CudaRuntimeProgress {
                stage: "error".into(),
                component_index: 0,
                component_count: count,
                component_name: String::new(),
                downloaded_bytes: 0,
                total_bytes: total_expected,
                message: Some(e.clone()),
            });
            Err(e)
        }
    }
}

/// Disables CUDA stems in config and deletes `%LOCALAPPDATA%\music-deck\runtime\cuda\`.
pub fn remove_cuda_runtime() -> Result<CudaRuntimeStatus, String> {
    if is_downloading() {
        return Err("Cancel the active CUDA runtime download before removing.".to_string());
    }
    let mut cfg = crate::config::get();
    cfg.stem_gpu_cuda_enabled = false;
    let _ = crate::config::save(cfg);

    let dir = cuda_runtime_dir();
    if dir.exists() {
        ensure_app_owned_runtime_dir(&dir)?;
        let dir_str = dir.to_string_lossy().to_string();
        let writable = paths::assert_writable(&dir_str)?;
        // Always remove manifest first so even if DLLs are locked by the active process,
        // the runtime is treated as uninstalled on next launch.
        remove_file_guarded(&writable.join(MANIFEST_FILENAME));
        if let Err(e) = fs::remove_dir_all(&writable) {
            let marker = writable.join(PENDING_REMOVE_MARKER);
            let marker_str = marker.to_string_lossy().to_string();
            if let Ok(w_marker) = paths::assert_writable(&marker_str) {
                let _ = fs::write(&w_marker, b"pending");
            }
            record_last_error(Some(format!(
                "CUDA DLLs are in use; restart music-deck to finish automatic cleanup ({e})"
            )));
        } else {
            record_last_error(None);
        }
    }
    Ok(status_snapshot(detect_nvidia_gpu_name()))
}

/// Headless CLI entrypoint for `music-deck --install-cuda-runtime`.
pub fn run_cli_install() -> i32 {
    let dir = cuda_runtime_dir();
    if is_installed_at(&dir) {
        let mut cfg = crate::config::get();
        if !cfg.stem_gpu_cuda_enabled {
            cfg.stem_gpu_cuda_enabled = true;
            let _ = crate::config::save(cfg);
        }
        eprintln!(
            "[cuda-runtime] already installed ({CUDA_PACK_VERSION}) at {}",
            dir.display()
        );
        return 0;
    }
    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        eprintln!("[cuda-runtime] failed to create tokio runtime");
        return 1;
    };
    let res = rt.block_on(install_cuda_runtime_with_progress(|p| {
        let dl_mb = p.downloaded_bytes as f64 / (1024.0 * 1024.0);
        let tot_mb = p.total_bytes as f64 / (1024.0 * 1024.0);
        eprintln!(
            "[cuda-runtime] [{}/{}] {} {} ({:.1}/{:.1} MB)",
            p.component_index, p.component_count, p.stage, p.component_name, dl_mb, tot_mb
        );
    }));
    match res {
        Ok(st) => {
            eprintln!(
                "[cuda-runtime] ready: {} ({:.1} MB on disk)",
                st.install_dir,
                st.installed_bytes as f64 / (1024.0 * 1024.0)
            );
            0
        }
        Err(e) => {
            eprintln!("[cuda-runtime] error: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    #[test]
    fn safe_dll_basename_rejects_traversal_and_non_dlls() {
        assert_eq!(
            safe_dll_basename("onnxruntime-win-x64-gpu/lib/onnxruntime.dll", "/lib/"),
            Some("onnxruntime.dll".to_string())
        );
        assert_eq!(
            safe_dll_basename("nvidia/cudnn/bin/cudnn64_9.dll", "nvidia/cudnn/bin/"),
            Some("cudnn64_9.dll".to_string())
        );
        assert_eq!(safe_dll_basename("../evil/onnxruntime.dll", "/lib/"), None);
        assert_eq!(safe_dll_basename("/abs/lib/onnxruntime.dll", "/lib/"), None);
        assert_eq!(safe_dll_basename("C:/lib/onnxruntime.dll", "/lib/"), None);
        assert_eq!(safe_dll_basename("nvidia/cudnn/bin/readme.txt", "nvidia/cudnn/bin/"), None);
        assert_eq!(safe_dll_basename("other/bin/cudnn64_9.dll", "nvidia/cudnn/bin/"), None);
    }

    #[test]
    fn extract_dlls_from_zip_filters_and_writes_flat() {
        let tmp = std::env::temp_dir().join(format!("md_cuda_zip_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        let zip_path = tmp.join("test.whl");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("nvidia/cuda_runtime/bin/cudart64_12.dll", opts).unwrap();
            zw.write_all(b"MZ-fake-dll").unwrap();
            zw.start_file("nvidia/cuda_runtime/bin/ignore.txt", opts).unwrap();
            zw.write_all(b"text").unwrap();
            zw.start_file("../escape/bad.dll", opts).unwrap();
            zw.write_all(b"bad").unwrap();
            zw.finish().unwrap();
        }
        let dest = tmp.join("out");
        let files = extract_dlls_from_zip(&zip_path, &dest, "nvidia/cuda_runtime/bin/").unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, "cudart64_12.dll");
        assert!(dest.join("cudart64_12.dll").is_file());
        assert!(!dest.join("ignore.txt").exists());
        assert!(!dest.join("bad.dll").exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn manifest_validation_requires_all_sentinels() {
        let tmp = std::env::temp_dir().join(format!("md_cuda_man_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        assert!(!is_installed_at(&tmp));

        let manifest = CudaRuntimeManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            pack_version: CUDA_PACK_VERSION.to_string(),
            installed_at_utc: "2026-12-14T00:00:00Z".into(),
            total_bytes: 123,
            files: REQUIRED_SENTINEL_DLLS.iter().map(|s| s.to_string()).collect(),
        };
        fs::write(tmp.join(MANIFEST_FILENAME), serde_json::to_string(&manifest).unwrap()).unwrap();
        // Missing sentinel DLLs -> not installed.
        assert!(!is_installed_at(&tmp));

        for dll in REQUIRED_SENTINEL_DLLS {
            fs::write(tmp.join(dll), b"stub").unwrap();
        }
        assert!(is_installed_at(&tmp));
        assert_eq!(installed_bytes_at(&tmp), 123);
        let _ = fs::remove_dir_all(&tmp);
    }
}
