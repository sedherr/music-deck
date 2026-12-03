/grill-me Let's design `music-deck`—my flagship native **Tauri v2 + Rust + TypeScript** desktop audio player, 3D CLAP Sonic Galaxy, and 2-Deck Screw-to-Slush Pirate Radio backed by `music-core` (`D:\Music_Index\catalog.sqlite` + `http://127.0.0.1:7700/v1`). Load `C:\Users\sebas\.gemini\config\skills\d-music-ecosystem\SKILL.md`, `gemini-frontend-design`, and `modern-web-guidance`.

### Settled Ecosystem Decisions (Do Not Re-Litigate)
- **Single-Owner Rust Audio Engine**: `symphonia` + `wasapi` + `rubato`/`biquad` owns all hardware DAC output, switching cleanly between **Bit-Perfect WASAPI Exclusive** (`16/44.1`, `24/48`, `24/96`, `.cue` `start_sample`..`end_sample` slicing, gapless ring buffer, ReplayGain, Windows SMTC) and **32-bit Float DSP Mode** (varispeed fader, hover previews, 2-deck Pirate Radio). Zero WebView `<audio>`.
- **Phased Scope**:
  - **Stage 2 (Player MVP)**: 120 FPS virtualized `19k`-row library, GPU waveform scrubber, Creator/Moniker/Label pills (Moniker vs Umbrella toggle), `Ctrl+K` CLAP search & 8-hop geodesics, **Blind Omakase** mode (seeded by `taste_prior_score` with post-reveal ratings feeding back into the unified preference model) + *"High-Conviction Unheard Gems"* (`0`-play albums in `5.0★` clusters), right-click *"Stage Track/Loop to Ableton Roulette"*, and `D:\Music_Index\telemetry.sqlite` (WAL) play/skip/retention logging.
  - **Stage 3 (3D Sonic Galaxy)**: 120 FPS Three.js/WebGL instanced-mesh constellation tab using `music-core` WebP/KTX2 cover atlases, `5.0★` gold beacons, `0.5★` repulsion dimming/avoidance, and 512-D CSLS geodesics, routing hover audio through Rust.
  - **Stage 4 (Pirate Radio Mode)**: 2-deck SL-1200 varispeed (`12 * log2(r)` dynamic Camelot key) + `< 120 Hz` Linkwitz-Riley bass-swap + `2:1` half-time folding + `-14 LUFS` / `-1.0 dBTP` limiter + SSB shortwave bumpers + CRT/VFD tuner + optional stream tee for Tailscale/mobile, hard-banning `0.5★` items and using `5.0★` tracks as arc anchors.

### External Verification Gates
- Stage 2: Bit-perfect WASAPI Exclusive verified across `16/44.1`, `24/48`, `24/96`; sample-accurate `.cue` seeking; zero `SQLITE_BUSY` with `music-core` sync.
- Stage 4: 100-transition offline DSP audit (`<= -0.8 dBTP`, `<= ±1.5 LU` jump, `< 25 ms` downbeat phase, `<= 1.0 dB` sub-120Hz overshoot, `ΔCamelot <= 1`, vocal overlap `< 0.15`).

Interview me (`/grill-me`) on Stage 2–4 UX & layout details: (1) visual aesthetic & layout density for the main player vs. Galaxy vs. CRT Radio views, (2) Blind Omakase reveal/rating rules, and (3) keyboard-first / `Ctrl+K` command palette workflows. Stop after your starter questions.
