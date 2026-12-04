# music-deck

Native Windows desktop music player, 3D Sonic Galaxy, and 2-deck DJ / Pirate Radio client built with **Tauri v2**, **Rust** (`symphonia` + `wasapi` + `rusqlite`), and **TypeScript** (`Vite` + `Three.js`).

## Architecture

`music-deck` is the desktop frontend/player paired with the **`music-core`** Python backend:

- **`music-core`** scans your local music library (strictly read-only), computes CLAP embeddings, 3D UMAP coordinates, beat/key/loudness metadata, cover-art atlases, and writes `catalog.sqlite` + `umap_3d.parquet`, then serves `http://127.0.0.1:7700/v1` (`WS /v1/events`).
- **`music-deck`** reads `catalog.sqlite` (read-only), writes playback telemetry to `telemetry.sqlite`, owns hardware audio playback via Rust WASAPI, and talks to `music-core` for semantic search, geodesic pathing, and DJ/radio arc planning.

## Prerequisites (Windows)

- **Windows 10/11 (x64)** — WASAPI audio, SMTC media controls, and `\\?\` NTFS paths are Windows-specific.
- **Rust toolchain** (`rustup` / `cargo`, stable MSVC target)
- **Visual Studio Build Tools** with the *Desktop development with C++* workload
- **Node.js 20+** (`npm`)
- **Microsoft Edge WebView2 Runtime** (preinstalled on Windows 11)

## Build & Run

```powershell
# 1. Install JS dependencies
npm ci

# 2. Typecheck + bundle frontend
npm run build

# 3. Run in development mode (launches Vite + Tauri desktop window)
npm run tauri dev

# 4. Compile release binary + installer
npm run tauri build
```

Release artifacts are written under `src-tauri/target/release/` (standalone `.exe` and installers under `bundle/`).

### Rust tests
```powershell
cargo test --manifest-path src-tauri/Cargo.toml
```

## Running with a Local Library (`music-core`)

To run `music-deck` with your own music library (not just compile it), clone and index your library with **`music-core`** first:

1. Clone `music-core` alongside this repo, install Python 3.12 + `uv`, and run `uv sync`.
2. Index your audio library to generate `catalog.sqlite`, cover atlases, and `umap_3d.parquet`.
3. Start the backend daemon (`music-core serve`, listening on `http://127.0.0.1:7700`), or set `MUSIC_CORE_DIR` so `music-deck` can auto-start it.

## Environment Variables

All local paths and URLs can be configured via environment variables (matching `music-core`'s naming):

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `MUSIC_CORE_INDEX_ROOT` | `D:\Music_Index` | Directory containing `catalog.sqlite`, `telemetry.sqlite`, `umap_3d.parquet`, and cover atlases |
| `MUSIC_CORE_RAW_ROOT` | `D:\Music` | Read-only write-protection guard for your raw audio archive |
| `MUSIC_CORE_CANONICAL_ROOT` | `D:\Music_Canonical` | Read-only write-protection guard for projected NTFS hardlinks |
| `MUSIC_CORE_URL` | `http://127.0.0.1:7700` | Base URL for the `music-core` HTTP & WebSocket API |
| `MUSIC_CORE_DIR` | sibling `../music-core` | Path to your `music-core` checkout for auto-starting `music-core serve` |
| `FB2K_PLAYLIST_DIR` | `%APPDATA%\foobar2000-v2\playlists-v2.0` | Optional read-only foobar2000 v2 playlist import directory (ignored if absent) |
