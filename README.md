# music-deck

A fast, cross-platform desktop music player and optional AI crate-digging studio built with **Tauri v2**, **Rust** (`symphonia` + `wasapi` / `cpal` + `rusqlite`), and **TypeScript** (`Vite` + `Three.js`).

**What it does:** plays your local library through a bit-perfect native audio engine, lets you audition new downloads and move the keepers into your library safely, fixes tags from MusicBrainz / Discogs, and — if you add the optional `music-core` AI engine — maps your collection into a 3D sonic galaxy and mixes it for you.

It runs **standalone out of the box** on **Windows, macOS, and Linux**. No Python, no GPU, no account.

## Standalone setup (5 minutes)

1. **Install & launch** `music-deck` (Windows `.exe` per-user installer, macOS `.dmg`, or Linux `.AppImage` / `.deb`).
2. **Pick your music folders** in the welcome dialog (several folders are fine).
3. **Play.** The built-in scanner reads tags, `.cue` sheets and audio headers in seconds; album art and waveforms fill in quietly in the background.
4. **Close it any time.** Next launch reopens the last playlist with the last-played track highlighted and stopped — press Play to resume (turn this off in **Settings → Playback**).

**Your files are safe.** `music-deck` never renames, moves or deletes files inside your music folders. Two things only happen when *you* confirm them in a preview: **Move to Library** (from Incoming, below) and **Find Tags** (edits tags in place, with Undo). Your index and play history live in your OS app data folder.

### What works standalone vs. what needs Music Core

| Feature | Standalone | Needs `music-core` |
| :--- | :---: | :---: |
| Library, search, filters, Smart Crates, playlists (`.m3u`, foobar2000 import) | ✅ | |
| Bit-perfect playback (WASAPI Exclusive on Windows), gapless, media keys, configurable shortcuts | ✅ | |
| Likes / Dislikes, play counts, Recently Played, Surprise Me | ✅ | |
| Incoming: audition downloads, Move to Library, Undo | ✅ | |
| Find Tags (MusicBrainz, optional Discogs) | ✅ | |
| 3D Sonic Galaxy (CLAP embeddings + UMAP) | | ✅ |
| DJ Mode (autonomous harmonic mixing) | | ✅ |
| Sample Jar (stem separation, Ableton Live 12 pack export) | | ✅ (+ Ableton) |

Connect `music-core` any time in **Settings → AI Engine & Studio** (CUDA, Apple Silicon MPS, or CPU). Both sides use the same content-addressed `track_id` (`flac_<md5>` / `b3_<hex32>`), so likes, plays and crates carry over.

## Incoming quickstart: from downloads to library

1. **Choose a downloads folder.** Click **Incoming** in the left rail → **Choose Incoming Folder…** (your Soulseek, Bandcamp or Downloads folder).
2. **Audition.** Everything in that folder is listed but *not* in your library yet. Double-click to listen; send duds to the Recycle Bin with **Recycle Bin**.
3. **Fix tags (optional).** **Find Tags…** looks the album up on MusicBrainz / Discogs and shows every change before writing it.
4. **Preview the move.** Select tracks (or nothing, for everything) and click **Move to Library…**. The preview groups files by album, renames them with your template (default `{artist}/{album}/{track_num} - {title}`), flags conflicts, possible duplicates and lossy→FLAC upgrades, and warns if the destination drive is short on space. Uncheck anything you want to keep out. When a whole album folder is selected, its `.cue`, cover art and `.log` files travel with it.
5. **Confirm.** Files are copied, verified (BLAKE3), published without ever overwriting an existing file, and only then removed from the downloads folder; emptied download folders are cleaned up. Playlists that pointed at the old locations are relinked.
6. **Undo Last Move** is offered right after a move (in the toast and in the Move panel) until you start another move. It puts every moved file back under its original name and folder — but only if the file is unchanged since the move — reverts relinked playlist entries, and refreshes Incoming. Journals live in `<index_root>/move_journals`.

## Building playlists: browser, search & clipboard

The **Genre → Artist → Album** browser above the track list always shows your **whole library**, whatever the list below is showing.

- **Library open:** picking in the browser filters the track list, as before.
- **A playlist open:** the playlist stays put while you browse. Pick an artist or album, then press **Enter** (or double-click, or use the *Add to "…"* chip in the status bar), right-click → **Add to "…"**, or drag it onto the playlist (dropped at a row, or onto any playlist in the rail).
- **Type to jump:** with a browser column focused, type a name ("tel", "dlm") to jump to it; one letter pressed repeatedly cycles through that letter. Spacing, symbols, accents and full-width letters are ignored, so "telepath" finds `t e l e p a t h テレパシー能力者`.
- **Clipboard:** **Ctrl+C** copies the selected tracks (or the browser's picks), **Ctrl+X** cuts them from the open playlist, **Ctrl+V** pastes after the focused row of the open playlist. Each paste is one Undo.
- **Ctrl+K search** lists **Artists** and **Albums** before tracks; choosing one shows it in the browser without leaving your playlist. Type a description instead of a name ("warm dub techno with vinyl crackle") and, with `music-core` connected, the sound matches are listed first.

## Find Tags (auto-tagger)

Right-click tracks → **Find Tags…** (or **Incoming → Find Tags…**). Pick a release, review the per-file *current → proposed* diff, untick anything you disagree with, **Apply**. Undo restores the previous tags (unless a file was retagged elsewhere since).

- Tags are edited **in place** through the open file — no rename, no copy-and-replace — so hardlinked copies (e.g. a `D:\Music_Canonical` projection) see the change. Canonical projection paths themselves are refused.
- **Library tracks need a stable audio ID.** Today that is FLAC files with a `flac_` ID. Other files (MP3/M4A/WAV and FLACs without an MD5) are keyed by a whole-file hash that a retag would change, orphaning ratings and plays; they show "needs an ID upgrade" until `music-core` moves them to audio-only IDs. Incoming files can always be tagged.
- Writes: FLAC and MP3. Ogg/Opus and M4A are preview-only for now. A file that is playing or open in another app is skipped.
- **Discogs** is optional: paste a personal access token (discogs.com → Settings → Developers) in **Settings → Library → Tagging**. It is stored in the OS credential store (Windows Credential Manager / macOS Keychain / Secret Service), never in `config.json`.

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
| `MUSIC_CORE_RAW_ROOT` | Configured music folders (`D:\Music` on Windows) | Guarded music folders: no file operations (tag edits only via Find Tags) |
| `MUSIC_CORE_CANONICAL_ROOT` | `D:\Music_Canonical` (Windows) | Read-only write-protection guard for projected hardlinks |
| `MUSIC_CORE_URL` | Default local `music-core` server | Base URL for the optional `music-core` HTTP & WebSocket daemon |
| `MUSIC_CORE_DIR` | Managed sidecar or sibling `../music-core` | Path to a `music-core` checkout for auto-starting the daemon |
| `ABLETON_ROULETTE_PACKS` | `<index_root>/packs` | Output folder scanned by Sample Jar for spun packs |
| `MUSIC_STEMS_ROOT` | `<index_root>/stems` | Cached 16-bit FLAC stem directory allowed for local audition |
| `FB2K_PLAYLIST_DIR` | `%APPDATA%\foobar2000-v2\playlists-v2.0` | Optional read-only foobar2000 v2 playlist import folder |
| `MUSIC_DECK_RELEASE_REPO` | `sedherr/music-deck` | GitHub `owner/repo` checked by the optional update notifier |
