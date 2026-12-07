# music-deck

A fast, cross-platform desktop music player and optional AI crate-digging studio built with **Tauri v2**, **Rust** (`symphonia` + `wasapi` / `cpal` + `rusqlite`), and **TypeScript** (`Vite` + `Three.js`).

`music-deck` runs **100% standalone out of the box** on **Windows, macOS, and Linux**—just pick your music folders and start listening within seconds—and optionally connects to local AI (`music-core`) and **Ableton Live 12** (`ableton-sample-roulette`) whenever you want 3D sonic mapping, autonomous DJ mixing, or stem-pack export.

## Quickstart (Standalone — No Python / No GPU Required)

1. **Install & Launch** `music-deck` (Windows `.exe` per-user NSIS installer, macOS `.dmg`, or Linux `.AppImage` / `.deb`).
2. **Pick Your Music Folders** in the First-Run Welcome dialog (multi-folder support).
   - **Strictly Read-Only Guarantee:** `music-deck` never renames, moves, retags, or writes files inside your music folders. Your index and play history live safely in your OS app data directory.
3. **Play Immediately:** The built-in Rust scanner streams tags, `.cue` sheets, and audio headers into the 120 FPS Library in seconds while extracting album-art sprite atlases quietly in the background and computing waveform scrubber peaks on play.

### Core Player Features (Always Included)
- **120 FPS Virtualized Library** — Instant search (`Ctrl+K` / `⌘+K`), Artist/Album/Label/Genre/Scene filters, Smart Crates, Recently Played, `.cue` disc slices, `.m3u`/`.m3u8` + foobar2000 `.fplite` playlist import, Likes/Dislikes, and **Surprise Me** discovery.
- **Native Hardware Audio Engine** — Single-owner Rust audio engine (zero browser `<audio>` or WebAudio):
  - **Windows:** Native **WASAPI Exclusive** (bit-perfect integer DAC lock) + Shared 32-bit float DSP with varispeed pitch & SMTC media controls.
  - **macOS & Linux:** Native CoreAudio / PipeWire / ALSA via `cpal` + OS media controls (`MPNowPlayingInfoCenter` / MPRIS).
- **Configurable Shortcuts** — Rebind both in-window shortcuts and system-wide global transport hotkeys (`Play/Pause`, `Previous`, `Next`) in **Settings → Shortcuts** (`Ctrl+,` / `⌘+,`) with live conflict detection and `?` sheet sync.

### Optional AI & Studio Features (Tier-2 `music-core` + Ableton Live)
When you want AI-powered crate digging, open **Settings → AI Engine & Studio** to connect `music-core` (CUDA, Apple Silicon MPS, or CPU). Because the standalone Rust indexer uses the exact same content-addressed `track_id` fingerprints (`flac_<md5>` / `b3_<hex32>`), all of your likes, dislikes, play counts, and crates carry over automatically:
- **3D Sonic Galaxy** — 120 FPS WebGL 3D star-chart built from 512-D CLAP embeddings & UMAP, hover auditioning, and sonic flight paths.
- **DJ Mode** — Autonomous 2-deck harmonic mixer with `< 120 Hz` bass swaps, dynamic Camelot key tracking, and vocal-clash avoidance.
- **Sample Jar** — Loop Scout + local GPU/CPU stem separation + Ableton Live 12 `.als` / `.adg` pack export.

## Build, Check & Run from Source

```bash
# 1. Install frontend dependencies
npm ci

# 2. Run all checks (architectural invariants + regression tests + TypeScript + Rust tests)
npm run check

# 3. Launch in development mode (Vite + Tauri desktop window)
npm run tauri dev

# 4. Build native installer bundles (NSIS / DMG / AppImage / DEB)
npm run tauri build
```

## Power-User Configuration & Environment Variables

`music-deck` persists user settings in `config.json` (`%APPDATA%\music-deck\config.json` on Windows, `~/Library/Application Support/music-deck/config.json` on macOS, `$XDG_CONFIG_HOME/music-deck/config.json` on Linux). Existing Windows `D:\Music_Index\catalog.sqlite` setups are auto-detected on first boot. Environment variables always take top precedence:

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `MUSIC_CORE_INDEX_ROOT` | OS AppData (`D:\Music_Index` if auto-detected) | Directory holding `catalog.sqlite`, `telemetry.sqlite`, and cover atlases |
| `MUSIC_CORE_RAW_ROOT` | Configured music folders (`D:\Music` on Windows) | Read-only write-protection guard for raw audio folders |
| `MUSIC_CORE_CANONICAL_ROOT` | `D:\Music_Canonical` (Windows) | Read-only write-protection guard for projected hardlinks |
| `MUSIC_CORE_URL` | Default local `music-core` server | Base URL for the optional `music-core` HTTP & WebSocket daemon |
| `MUSIC_CORE_DIR` | Managed sidecar or sibling `../music-core` | Path to a `music-core` checkout for auto-starting the daemon |
| `ABLETON_ROULETTE_PACKS` | `<index_root>/packs` | Output folder scanned by Sample Jar for spun packs |
| `MUSIC_STEMS_ROOT` | `<index_root>/stems` | Cached 16-bit FLAC stem directory allowed for local audition |
| `FB2K_PLAYLIST_DIR` | `%APPDATA%\foobar2000-v2\playlists-v2.0` | Optional read-only foobar2000 v2 playlist import folder |
| `MUSIC_DECK_RELEASE_REPO` | `sedherr/music-deck` | GitHub `owner/repo` checked by the optional update notifier |
