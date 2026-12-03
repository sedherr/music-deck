# Stage 3 -> Stage 4 Handoff (`music-deck`)

## 1. Verified Stage 3 Baseline
- **`music-deck`** (`c:\Users\sebas\.gemini\antigravity\scratch\music-deck`):
  - **Stage 2 MVP** (`--verify-stage2` passed): bit-perfect WASAPI Exclusive (`16/44.1`, `24/48`, `24/96`), `.cue` sample-accurate seek, SQLite WAL split.
  - **Stage 3 (3D CLAP Sonic Galaxy Tab)** (`--verify-stage3` passed):
    - `D:\Music_Index\umap_3d.parquet` and `clap_512d.usearch` refreshed over `18,060` live tracks (`0` purged ghosts, `codec_probe_auc_after: 0.2913`) with full `bpm`, `lufs_integrated`, `camelot_key`, `downbeats_json`, and `vocal_presence_curve`.
    - Sleek `4px` architectural charcoal HUD (`src/views/GalaxyView.ts`, `src/styles.css`), crisp Airy-disk starfield (`src/galaxy/renderer.ts`), hover reticle + `36×36` cover micro-card, 3-tier Planetarium Star-Chart landmarks (`src/galaxy/landmarks.ts`), off-thread `preview-loader` (`src-tauri/src/audio/engine.rs`), and exact-count `6/8/12/16` 512-D geodesics.

## 2. Stage 4 Goal: 2-Deck "Screw-to-Slush" Pirate Radio Mode
Replace the placeholder in `src/views/RadioView.ts` with an autonomous **2-Deck SL-1200 Pirate Radio** mode backed by `music-core` (`POST /v1/radio/plan-arc`) and `music-deck`'s Rust DSP bus:
- **2-Deck Varispeed & Half-Time Folding**: `12 * log2(r)` dynamic Camelot key shift + `2:1` half-time tempo folding (bridging `140 BPM` Footwork/HexD ↔ `70 BPM` Screw/Slushwave).
- **DSP Broadcast Bus**: `< 120 Hz` Linkwitz-Riley bass-swap crossover, vocal-overlap avoidance (`< 0.15`), `-14 LUFS` / `-1.0 dBTP` true-peak limiter, and SSB shortwave station bumpers.
- **Tactile CRT / VFD Tuner UI**: Live deck telemetry, station/arc presets, and manual DJ override controls in `src/views/RadioView.ts`.
- **Taste Guardrails**: Hard-ban `0.5★` items, repel `0.5★` acoustic neighborhoods, and use `5.0★` tracks as arc anchors.

## 3. Non-Negotiable Guardrails & Build Quirks
- **Single-Owner Hardware DAC Rule**: All Stage 4 audio runs through Rust (`src-tauri/src/audio/`). Never use WebView `<audio>` or `AudioContext`.
- **Single-Writer SQLite**: `D:\Music_Index\catalog.sqlite` is read-only; `D:\Music_Index\telemetry.sqlite` (`WAL`) is written only by `music-deck`. `D:\Music` is strictly read-only forever.
- **Windows Build Command**: Stop running `music-deck.exe` (`Stop-Process -Name "music-deck" -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500`) before `npx.cmd tauri build --no-bundle`, and prepend `$env:PATH += ";$env:USERPROFILE\.cargo\bin"`.
- **Stage 4 Verification Gate**: 100-transition offline DSP audit (`<= -0.8 dBTP`, `<= ±1.5 LU` jump, `< 25 ms` downbeat phase, `<= 1.0 dB` sub-120 Hz overshoot, `ΔCamelot <= 1`, vocal overlap `< 0.15`).

## 4. Starter Prompt for Fresh Chat
```text
@STAGE4_HANDOFF.md Let's start Stage 4 (2-Deck Screw-to-Slush Pirate Radio Mode in music-deck).
/grill-me on the Pirate Radio UX (CRT/VFD tuner layout, station/arc presets, live DJ override controls, and SSB bumper behavior) before we scaffold the 2-deck Rust DSP bus and RadioView.
```
