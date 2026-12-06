# music-deck

A native Windows desktop music player and creative crate-digging studio built with **Tauri v2**, **Rust** (`symphonia` + `wasapi` + `rusqlite`), and **TypeScript** (`Vite` + `Three.js`).

`music-deck` turns a large local lossless archive into four connected workspaces — **Library**, **3D Galaxy**, **DJ Mode**, and **Sample Jar** — all driven by a single Rust hardware audio engine.

## What's Inside

- **Library** — Fast virtualized browser for 18k+ tracks with instant text + CLAP semantic search (`Ctrl+K`), GPU waveform scrubbing, Creator/Moniker/Label/Scene filters, `.cue` slice support, `5.0★` / `0.5★` ratings, **Surprise Me** discovery, and toggleable **Bit-Perfect DAC Lock** (WASAPI Exclusive) vs. **Shared 32-bit Float DSP** (with varispeed pitch).
- **3D Galaxy** — 120 FPS WebGL star-chart of your entire catalog built from 512-D CLAP embeddings and 3D UMAP coordinates:
  - Four sky palettes (*Midnight Gold*, *Camelot Harmonic*, *Nebula Aurora*, *Infrared Rose*) with calm slow star breathing.
  - **Hover audition** (plays previews directly through the Rust engine, automatically ducking active Library or DJ Mode playback; hold `Alt` when toggled off).
  - **Follow playing** with smooth camera auto-pan (including when returning from another tab) and a fading **listening constellation trail**.
  - **Flight path** geodesic bridging between any playing track and any target star.
- **DJ Mode** — Autonomous 2-deck DJ mixer running on a 48 kHz 32-bit float broadcast bus:
  - Presets including *Blend* (default), *Screw-to-slush*, *140↔70 Half-time*, *5.0★ Anchors*, *Unheard crate*, and *Seed*, plus Scene/Label/Cohort crate steering.
  - Phase-locked 3-band spectral waveforms (`RP54`), interactive platter scrubbing, `< 120 Hz` Linkwitz-Riley bass swap, dynamic Camelot key tracking under ultra-pitch (`-33%` to `+16%`), twin-platter **Auto-chop** (`C`), and one-key **Jar 8 bars** (`J`).
- **Sample Jar** — Guided **Ableton Live 12** idea generator backed by `ableton-sample-roulette`:
  - Stage favorite tracks from Library or DJ Mode, or search tempo/key-compatible loops in **Loop Scout**.
  - Spin 4-lane cross-era stem packs (*Drums*, *Harmonic*, *Bass*, *Vocal*) in *Staged*, *Steered*, or *Chaos* mode, lock keepers, and re-roll individual lanes.
  - Audition isolated stems (*Solo Stem*) or the rendered 8-bar *Full Mix* through Rust WASAPI, then open the tempo- and micro-tuned `.als` project or 16-pad `.adg` Drum Rack straight in Ableton Live 12.

## How the Ecosystem Fits Together

`music-deck` is the desktop app in a 3-repo local audio system:

1. **[`music-core`](https://github.com/sedherr/music-core)** — Headless Python 3.12 indexer and local API daemon (`http://127.0.0.1:7700/v1`, `WS /v1/events`). Scans your raw music folder strictly read-only, builds `catalog.sqlite`, cover-art atlases, CLAP/HNSW search, 3D UMAP, and serves semantic search, DJ Mode arc planning, and Sample Jar stem jobs.
2. **`music-deck`** *(this repo)* — Native Tauri + Rust desktop client. Reads `catalog.sqlite` strictly read-only, writes play/rating/jar telemetry to `telemetry.sqlite` (WAL), and owns the hardware DAC exclusively (zero browser `<audio>` or WebAudio).
3. **[`ableton-sample-roulette`](https://github.com/sedherr/ableton-sample-roulette)** — Isolated Python 3.12 + CUDA stem-separation worker (`htdemucs_ft`) and Ableton Live 12 `.als`/`.adg` pack builder invoked by `music-core` when you spin a pack in Sample Jar.

## Key Guardrails

- **Read-only audio archive:** `music-deck` never modifies, renames, moves, or deletes files in your raw or canonical music folders, and uses extended-length `\\?\` Windows paths everywhere.
- **Single-owner DAC:** All playback, Galaxy hover previews, DJ Mode mixing, and Sample Jar stem auditions route through the Rust WASAPI engine.
- **Single-writer SQLite split:** `catalog.sqlite` is opened strictly read-only (`PRAGMA query_only=1`); `music-deck` writes only to `telemetry.sqlite`.

## Prerequisites (Windows)

- **Windows 10/11 (x64)** (WASAPI, SMTC media keys, and `\\?\` NTFS paths are Windows-native)
- **Rust toolchain** (`rustup` / `cargo`, stable MSVC target)
- **Visual Studio Build Tools** (*Desktop development with C++* workload)
- **Node.js 20+** (`npm`)
- **Microsoft Edge WebView2 Runtime** (preinstalled on Windows 11)

## Build, Check & Run

```powershell
# 1. Install frontend dependencies
npm ci

# 2. Run all checks (architectural invariants + regression tests + TypeScript + Rust tests)
npm run check

# 3. Launch in development mode (Vite + Tauri desktop window)
npm run tauri dev

# 4. Build standalone release executable (src-tauri/target/release/music-deck.exe)
npm run tauri -- build --no-bundle

# Or build full installer bundles
npm run tauri build
```

## Connecting Your Local Library

1. Clone [`music-core`](https://github.com/sedherr/music-core) (and optionally [`ableton-sample-roulette`](https://github.com/sedherr/ableton-sample-roulette) for Sample Jar) alongside this repo.
2. Index your audio library with `music-core` to generate `catalog.sqlite`, cover atlases, and `umap_3d.parquet`.
3. Launch `music-deck` — it connects to `http://127.0.0.1:7700` automatically and can auto-start `music-core serve` from the sibling `../music-core` directory (or `MUSIC_CORE_DIR`).

## Environment Variables

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `MUSIC_CORE_INDEX_ROOT` | `D:\Music_Index` | Directory holding `catalog.sqlite`, `telemetry.sqlite`, `umap_3d.parquet`, and cover atlases |
| `MUSIC_CORE_RAW_ROOT` | `D:\Music` | Read-only write-protection guard for your raw audio library |
| `MUSIC_CORE_CANONICAL_ROOT` | `D:\Music_Canonical` | Read-only write-protection guard for projected NTFS hardlinks |
| `MUSIC_CORE_URL` | `http://127.0.0.1:7700` | Base URL for the `music-core` HTTP & WebSocket daemon |
| `MUSIC_CORE_DIR` | sibling `../music-core` | Path to your `music-core` checkout for auto-starting the daemon |
| `ABLETON_ROULETTE_PACKS` | `D:\Ableton_Roulette_Packs` | Output folder scanned by the Sample Jar tab for spun packs |
| `MUSIC_STEMS_ROOT` | `D:\Music_Stems` | Cached 16-bit FLAC stem directory allowed for local audition playback |
| `FB2K_PLAYLIST_DIR` | `%APPDATA%\foobar2000-v2\playlists-v2.0` | Optional read-only foobar2000 v2 playlist import folder (ignored if absent) |
