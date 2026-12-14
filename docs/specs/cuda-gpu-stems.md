# Spec: Opt-In NVIDIA CUDA GPU Stem Acceleration

## 1. Goal & Non-Goals
- **Goal:** Ship an opt-in **GPU Stem Acceleration (NVIDIA CUDA)** runtime pack on Windows x64 that auto-downloads pinned ONNX Runtime GPU + NVIDIA CUDA 12 / cuDNN 9 DLLs into `%LOCALAPPDATA%\music-deck\runtime\cuda\` with SHA-256 verification, live progress, cancel, and remove; switches `ort` to dynamic loading (`load-dynamic`) with `AddDllDirectory` and clean `CUDA -> CPU -> COLA` fallback; and passes `node eval/harness/run_eval.mjs --rt-secs 10 --with-gpu-stems` (`is_gpu: true`, `provider: "CUDA"`, `chunks_completed > 0`, `0` RT deadline misses).
- **Non-Goals:** No DirectML (`ort-directml` removed due to WDDM TDR hang `0x887A0006` on RTX 4090), no Linux/macOS CUDA downloads, no TensorRT/cuDNN-exhaustive autotuning, no full CUDA Toolkit installer, and no bundling of ~1.9 GB CUDA DLLs in the NSIS installer.

## 2. Pinned Runtime Manifest (Windows x64, CUDA 12 + cuDNN 9)
All 7 archives are official GitHub Releases / PyPI `.whl` (standard ZIP) packages compatible with `ort = "=2.0.0-rc.15"` (`api-31` -> ORT `>= 1.31.0`). Only `*.dll` files are extracted flat into `%LOCALAPPDATA%\music-deck\runtime\cuda\`; temporary archives are deleted immediately after extraction.

| Component | Version | Size | SHA-256 |
| :--- | :--- | ---: | :--- |
| `onnxruntime-win-x64-gpu_cuda12` | `1.32.0` | 441.8 MB | `11b2ee6bc3c25b559503ec52eca14515d6e38dc4c532cc3017644b0f01d83a39` |
| `nvidia-cuda-runtime-cu12` | `12.9.79` | 3.4 MB | `8e018af8fa02363876860388bd10ccb89eb9ab8fb0aa749aaf58430a9f7c4891` |
| `nvidia-cublas-cu12` | `12.9.2.10` | 527.5 MB | `623f43027d40d44ceadf0043f002bd25cf353e8f13ce90b9a87057019f560661` |
| `nvidia-cufft-cu12` | `11.4.1.4` | 190.8 MB | `8e5bfaac795e93f80611f807d42844e8e27e340e0cde270dcb6c65386d795b80` |
| `nvidia-curand-cu12` | `10.3.10.19` | 65.6 MB | `e8129e6ac40dc123bd948e33d3e11b4aa617d87a583fa2f21b3210e90c743cde` |
| `nvidia-nvjitlink-cu12` | `12.9.86` | 33.9 MB | `cc6fcec260ca843c10e34c936921a1c426b351753587fdd638e8cff7b16bb9db` |
| `nvidia-cudnn-cu12` | `9.29.0.40` | 666.0 MB | `69e3b98a4307d9981cdb9503e252a9c7d1d760ded838b5728db98b714ba97088` |

## 3. DLL Loading & `CUDA -> CPU -> COLA` Fallback
- `ort = { version = "=2.0.0-rc.15", default-features = false, features = ["std", "load-dynamic", "cuda", "api-31"] }`.
- Windows calls `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)` and `AddDllDirectory(<cuda_dir>)` before `ort::init_from(<cuda_dir>/onnxruntime.dll)`.
- CUDA EP uses `ConvAlgorithmSearch::Heuristic` and `ArenaExtendStrategy::SameAsRequested` to avoid multi-second autotune stalls and greedy VRAM doubling.
- If CUDA session creation fails, `OnnxHtDemucsSession::load` falls back cleanly to CPU EP; if no `onnxruntime.dll` is present anywhere, `stem_worker` falls back cleanly to `BandSplitColaBackend`.

## 4. Config, IPC & Settings UX
- `AppConfig.stem_gpu_cuda_enabled: bool` (default `false`, backward-compatible).
- Commands: `get_cuda_runtime_status`, `install_cuda_runtime`, `cancel_cuda_runtime_install`, `remove_cuda_runtime`.
- Event: `cuda-runtime://progress` (`CudaRuntimeProgress`).
- CLI helper: `music-deck --install-cuda-runtime` for headless setup/eval.
- Settings UI (Audio tab): "GPU Stem Acceleration (NVIDIA CUDA)" card with GPU detection, download progress bar, cancel, enable toggle, and 2-step remove.

## 5. Invariants & Verification
- Every Rust FS write/delete/rename in `cuda_runtime.rs` is guarded by `paths::assert_writable(...)`.
- ZIP extraction rejects path traversal (`..`, absolute paths) and only extracts `*.dll` basenames.
- Verification: `npm run gen:bindings`, `npm run check`, `cargo build --release`, `music-deck.exe --install-cuda-runtime`, and `node eval/harness/run_eval.mjs --rt-secs 10 --with-gpu-stems`.
