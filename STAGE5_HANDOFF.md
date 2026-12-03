# Stage 5 Handoff — `ableton-sample-roulette`

## Stage 2–4 Status (Verified)
- **Stage 2 (`--verify-stage2`)**: PASS (`wasapi_bit_perfect`, `cue_sample_accurate_seek`, `sqlite_concurrency_zero_busy`, `live_catalog_playlists_and_core`).
- **Stage 3 (`--verify-stage3`)**: PASS (`umap_and_catalog_fields`, `mipmapped_atlases_vram`, `hover_preview_zero_wasapi_conflict`, `geodesic_live_and_repulsion_safe`).
- **Stage 4 (`--verify-stage4`)**: PASS (`100` transitions, `clap_beam` + `sqlite_fallback`, `max_true_peak_dbtp: -1.26`, `max_loudness_delta_lu: 1.22`, `max_downbeat_phase_err_ms: 12.5`, `max_sub120_overshoot_db: 0.37`, `all_harmonic_delta_camelot_le_1: true`, `max_vocal_overlap: 0.029`, `zero_05star_tracks: true`, `single_dac_owner_preserved: true`).

## Stage 4 Summary (`DJ Mode` + 18-Scene Expansion)
- **`music-core` (`18,104` tracks, `97.42%` scene coverage):**
  - `track_scenes` table in `src/music_core/db/schema.py` + `src/music_core/curation/scene_expander.py` (`18` tight scenes, each `< 2,500` tracks).
  - `src/music_core/server/radio.py`: `crate_type` (`none | scene | label | cohort`) + `crate_value`, `GET /v1/radio/crates`, station prototype pull + randomized top-24 opener, `transition_style` (`blend | dub_wash | bumper`), and `plan_cues` short-track tail guard.
  - `src/music_core/server/search.py`: `SemanticEngine.geodesic` snaps un-embedded tracks to live release/moniker siblings.
- **`music-deck` 2-Deck `DJ Mode`:**
  - `core_client.rs` & `main.rs`: Invisibly auto-starts `music-core serve` (`:7700`) on `music-deck` launch and shuts down its child on exit.
  - `src-tauri/src/audio/radio.rs` & `engine.rs`: True physical `A <-> B` ping-pong crossfader + `Auto` latch, DJ Screw `Auto-chop` (beatgrid turnaround phrasing with `1B CHOP` / `CRAB 2×` / `2B ECHO`), `RP54` (`100 Hz` / `10 ms` 3-band `[peak, low, mid, high]`) waveforms, `SeekDeck` + bottom-bar seeking, and `15% / 85%` bottom-bar hysteresis.
  - `src/views/RadioView.ts`, `GalaxyView.ts`, `main.ts`, `store.ts`, `api.ts`: Palette A 3-band waveforms with approaching gold auto-chop tick + ghost-slip highlight, `Crate` selector, `Chop` (`C`), `Jar 8 bars` (`J` -> `telemetry.sqlite` `staged_roulette_items`), `Upcoming | Played` Broadcast Log, and 3D Galaxy On-Air flight trail + `Start DJ set` on constellation spotlights.

## Stage 5 Starter Prompt
Load `d-music-ecosystem` skill (`C:\Users\sebas\.gemini\config\skills\d-music-ecosystem\SKILL.md`) and `C:\Users\sebas\.gemini\antigravity\scratch\ableton-sample-roulette` (`BRIEF.md`) to build Stage 5 (`ableton-sample-roulette`), consuming `D:\Music_Index\catalog.sqlite` (`track_scenes`, `downbeats_json` with middle-60s `t_origin = max(0, dur_s*0.5 - 30)`) and `D:\Music_Index\telemetry.sqlite` (`staged_roulette_items` with `start_bar`, `end_bar`, `lane_hint`).
