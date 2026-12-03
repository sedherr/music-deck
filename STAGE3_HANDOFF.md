# Stage 2 -> Stage 3 Handoff (`music-deck`)

## 1. Verified Baseline & Commits
- **`music-deck`** (`c:\Users\sebas\.gemini\antigravity\scratch\music-deck`, commit `3b56977`):
  - Stage 2 MVP verified (`--verify-stage2`: 4/4 hardware WASAPI Exclusive `16/44.1`, `24/48`, `24/96`, `.cue` sample-accurate seek, SQLite split).
  - Global/in-window `F9`/`F10`/`F11` hotkeys (`src-tauri/src/hotkeys.rs`).
  - foobar2000 Columns UI cursor-follows-playback (`src/views/LibraryView.ts`).
  - Multi-value `;`-delimited Genre/Scene and ` · `-delimited Creator facets (`src-tauri/src/db/catalog.rs`, `src/views/LibraryView.ts`).
- **`music-core`** (`c:\Users\sebas\.gemini\antigravity\scratch\music-core`, commit `d28dc29`):
  - v2 tag & curation hygiene applied to `D:\Music_Index\catalog.sqlite` (`18,076` live tracks, `1,660` releases, `10` creators, `8` curated scenes, `629` labeled releases with `175` recovered from Bandcamp/custom URLs, `1,808` untagged tracks down from `6,090`), synced into `projector.py`.
  - Purged-track filter added to `SemanticEngine.search()` and `SemanticEngine.geodesic()` in `src/music_core/server/search.py` (`54 passed` in `pytest`).

## 2. Stage 3 Goal: 3D CLAP Sonic Galaxy Tab
Replace the placeholder in `src/views/GalaxyView.ts` with a 120 FPS Three.js / WebGL instanced-mesh 3D Sonic Galaxy mounted inside `music-deck`.

## 3. Verified Data & Existing Plumbing
- **`D:\Music_Index\umap_3d.parquet`** (`0.97 MB`, `18,609` rows, columns `['track_id', 'x', 'y', 'z']`):
  - **Pitfall**: Contains `533` purged ghost `track_id`s. Always filter against live `store.byId` / `catalog.sqlite` `tracks` (`18,076` rows).
  - Use 3D UMAP strictly for WebGL layout—never for pathfinding. Geodesics run in 512-D CLAP space via `POST http://127.0.0.1:7700/v1/geodesic`.
- **Cover Atlases**: `D:\Music_Index\covers\atlas_0.webp` .. `atlas_6.webp` (`7` mipmapped WebP atlases covering `1,660` releases) + `D:\Music_Index\covers\atlas_manifest.json` (`tile_size`, `grid`, `atlases`, `releases`).
  - `load_cover_atlas(atlas_id)` already exists in `src-tauri/src/commands.rs` and `src/covers.ts`.
  - `Track` already exposes `cover_atlas_id`, `cover_atlas_uv`, `taste_prior`, `rating`, `play_count`, `genre`, `scene`, and `label`.
- **Beacons & Repulsion**:
  - `5.0★` (`rating >= 4.5` or high `taste_prior`) glow as beacons.
  - 0-play albums in `5.0★` neighborhoods highlight as *"High-Conviction Unheard Gems"*.
  - `0.5★` (`rating <= 1.0` / high `nearest_neg_pole_sim`) dim/warn.

## 4. Non-Negotiable Guardrails & Build Quirks
- **Single-Owner Hardware DAC Rule**: Never use browser `<audio>` or `AudioContext` for hover/scrub previews in `GalaxyView.ts` (WASAPI Exclusive locks out WebAudio). Route all hover/scrub audio through the Rust audio engine (`src-tauri/src/audio/engine.rs`).
- **Single-Writer SQLite**: `D:\Music_Index\catalog.sqlite` is strictly read-only in `music-deck`; `D:\Music_Index\telemetry.sqlite` (`WAL`) is written only by `music-deck`. `D:\Music` is strictly read-only forever.
- **Windows Build Command**: Stop running `music-deck.exe` (`Stop-Process -Name "music-deck" -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500`) before `npx.cmd tauri build --no-bundle`, and prepend `$env:PATH += ";$env:USERPROFILE\.cargo\bin"`.
- **Stage 3 Verification Gate**: 120 FPS WebGL rendering within target VRAM budget using mipmapped WebP atlases; hover audio routes through Rust engine with zero WASAPI conflicts; visual inspection of rendered Galaxy Tab UI.

## 5. Starter Prompt for Fresh Chat
```text
@STAGE3_HANDOFF.md Let's start Stage 3 (3D CLAP Sonic Galaxy Tab in music-deck).
/grill-me on the Galaxy Tab UX (camera controls, cluster labels, hover-preview behavior, and geodesic path builder) before we scaffold Three.js/WebGL.
```
