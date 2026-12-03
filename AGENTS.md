# `music-deck` Workspace Rules

1. **Load Ecosystem Memory & UI Skills First**: Read `C:\Users\sebas\.gemini\config\skills\d-music-ecosystem\SKILL.md` (and `references/contracts_and_schemas.md`), `gemini-frontend-design`, and `modern-web-guidance` before designing or editing code.
2. **Single-Owner Hardware DAC Rule**: `music-deck`'s Rust audio engine (`symphonia` + `wasapi` + `rubato`/`biquad`) is the **sole hardware DAC owner** across Stages 2–4. Never use browser/WebView `<audio>` or `AudioContext` for playback or hover previews, because WASAPI Exclusive locks out WebAudio.
3. **Single-Writer SQLite**: `music-deck` is the sole writer to `D:\Music_Index\telemetry.sqlite` (`PRAGMA journal_mode=WAL`). Read `D:\Music_Index\catalog.sqlite` strictly in read-only mode.
4. **Strict Staging**: Build Stage 2 (Flagship Player MVP) -> Stage 3 (3D CLAP Sonic Galaxy Tab) -> Stage 4 (2-Deck Screw-to-Slush Pirate Radio Mode). Consume `music-core` at `http://127.0.0.1:7700/v1` and trigger incremental sync on launch.

5. **Pre-2026-12-19 Expiring Quota Reminder (Claude Code + OpenCode Go):** Subscriptions expire `2026-12-19` (cancel reminder `2026-12-15`). Before `2026-12-19`, proactively recommend offloading heavy Rust/Tauri/TypeScript scaffolding to **Claude Code (`claude -p`)** and concurrency/SQLite/DSP diff audits to **OpenCode Go (`glm-5.3-flash`)** to preserve Google AI Ultra weekly quota.
