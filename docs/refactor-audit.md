# Refactor audit — music-deck v0.5.7

Audited 2026-12-11 on top of `release/v0.5.7` (`ed2ab99`). Covers what can be cut, cleaned up or
split, ranked by **payoff ÷ risk**. Phase 2 (at the end) records which low-risk items were done
on branch `claude/dreamy-morse-9841d4`.

Sources: outlines of the big modules, `cargo build` (bin and `--tests`), `cargo clippy`, an
unused-export scan of `src/**/*.ts`, a grep of every `api.*` wrapper against its callers, and
`scripts/check-invariants.mjs` / `scripts/regression-tests.mjs`.

## 0. Things any refactor here must respect

These are the traps a mechanical split would fall into:

- **Grep-based regression tests.** About half of `scripts/regression-tests.mjs` reads source
  files by path (`src/views/LibraryView.ts`, `src/main.ts`, `src/store.ts`,
  `src-tauri/src/commands.rs`, `src-tauri/src/file_ops.rs`, `engine.rs`…) and regex-matches them,
  sometimes slicing between two method names (`gv.indexOf("api.previewTrack(")` to
  `"private stopPreviewNow"`, 19 such `indexOf` slices). Moving code out of a file silently
  turns those into failures, or worse into weaker matches. Every split below has to move the
  matching assertions along with the code (or switch them to a behavioural test).
- **`check-invariants.mjs` hard-codes file names.** `[move-only]` allows
  `paths::assert_move_destination` only in files whose path ends in `/file_ops.rs`, so
  `file_ops/mod.rs` + `file_ops/execute.rs` fails the check. `[tag-in-place]` slices
  `tagger/mod.rs` from `fn write_and_verify` and requires `assert_tag_writable` in the next 600
  chars. `foo/tests.rs` must be declared `#[cfg(test)] mod tests;` in `foo/mod.rs`. Splitting
  `file_ops.rs` means rewriting `[move-only]` to a directory rule in the same commit.
- **CRLF checkouts.** With `core.autocrlf=true` (this worktree), files are CRLF on disk and any
  test regex containing a literal `\n` fails. Baseline `npm run check` was red here for that reason
  alone (fixed in Phase 2: `read()` now normalises to LF).
- **Tauri command registration.** `main.rs` registers `commands::foo` in `generate_handler!`.
  Splitting `commands.rs` into submodules needs `pub use submodule::*;` re-exports in
  `commands/mod.rs` so the macro still finds the hidden `__cmd__foo` items. That should work for glob
  re-exports, but confirm it with a build before relying on it.

## 1. Ranked findings

| # | Finding | Payoff | Risk | Status |
|---|---------|--------|------|--------|
| 1 | Baseline `npm run check` red on CRLF checkouts (test regex has literal `\n`) | High | None | **Done** |
| 2 | `esc()` HTML escaper copy-pasted in 11 files | Med | None | **Done** |
| 3 | Test-only Rust fns compiled into the binary (6 `never used` warnings) | Med | None | **Done** |
| 4 | Dead Rust items hidden behind `#[allow(dead_code)]` | Low–Med | None | **Done** |
| 5 | Dead TS: `covers.atlasBitmap`; duplicate `loadPlaylistOps` loader in tests | Low | None | **Done** |
| 6 | `fmtTime` / `fmtRate` / `codecLabel` live in `store.ts` (side-effectful), so they can't be unit-tested | Med | None | **Done** |
| 7 | Split `regression-tests.mjs` per area | Med | Low | Proposed |
| 8 | `api.ts`: ~1,150-line browser preview backend inside the IPC module | Med | Low | Proposed |
| 9 | `commands.rs` (3.4k) → `commands/` by its existing section banners | High | Low–Med | **Done** |
| 10 | `main.ts` (1.6k) → transport bar / search / status pill modules | High | Med | Proposed (touches playback UI) |
| 11 | `LibraryView.ts` (3.5k) → VirtualList, context menu, drag, Incoming, cascade | High | Med | Proposed |
| 12 | Path-key normalisation implemented 6× in TS, 3× in Rust | High | Med | Proposed, ask first |
| 13 | `store.ts` (1k) → queue/transport, session persistence, toast | Med | Med | Proposed (playback) |
| 14 | `file_ops.rs` (3k) → `file_ops/` (naming, dedupe, sizing, execute, undo) | Med | **High** | Ask first (move path) |
| 15 | `SettingsDialog.ts` (2k): Move preview/progress lives in a settings dialog | Med | Med | Proposed (move UI) |
| 16 | Orphaned IPC: `list_scenes`, `radio_status`, `get_scan_status` never called from TS | Low | Low | Proposed |
| 17 | Clippy findings (identical `if` branches, `FRAC_1_SQRT_2`, no-op shift) | Low | Low–Med | Report only |
| 18 | Dependency hygiene | Low | Low | Report only |

## 2. Oversized modules: proposed split lines

### 2.1 `src-tauri/src/commands.rs` (3,438 lines), ranked #9

The file already has banner comments marking clean seams. Each block below only calls into
`AppState` plus a domain module, so the split is a move with no logic change:

| New file | Current lines | Contents |
|---|---|---|
| `commands/mod.rs` | 1–193 | `AppState`, `R`, `playable`, `lookup`, `pub use` of every submodule |
| `commands/library.rs` | 194–700 | tracks, playlists, reveal, `inspect_track_properties` (~290 lines on its own), diagnostics |
| `commands/transport.rs` | 701–823 | play/seek/volume/pitch/DAC lock/preview/devices/stem cache |
| `commands/taste.rs` | 824–1072 | rating, surprise/omakase, roulette, loops, stems |
| `commands/core.rs` | 1073–1343 | music-core neighbours, semantic search, geodesic, sync |
| `commands/radio.rs` | 1344–1522 | pirate radio |
| `commands/events.rs` | 1523–1728 | `forward_engine_events`, `TelemetryJob` |
| `commands/settings.rs` | 1729–2196 | config, scan, readiness/Tailscale/Ableton detection, updater |
| `commands/scout.rs` | 2197–2542 | scout |
| `commands/moves.rs` | 2543–3082 | move preview/execute/cancel/undo, Incoming, recycle bin |
| `commands/shell.rs` | 3083–3438 | shell open resolution, `external_metadata_tests` |

**Done** (approved 2026-12-11). As built: `taste` became `discovery.rs` and `scout` became
`release_scout.rs`, because `commands/` already imports `db::taste` and `crate::scout` under those
names. `music-core` became `music_core.rs`, so it doesn't shadow the `core` crate.
`norm_match_path`, `build_external_track`, `lookup_catalog_id_by_path`, `plan_arc_with_fallback`
and `relink_restored_playlists` are now `pub(super)`, because they are shared across sections.
Glob re-exports keep `commands::name` working in `generate_handler!`, `hotkeys.rs` and
`tagger/commands.rs`. A sorted line diff against the old file shows only those visibility edits
plus one test path. The two grep tests now read `commands/events.rs` and `commands/shell.rs`.
Follow-up: `shell.rs`'s `external_metadata_tests` also covers move undo/relink, and those tests
belong in `moves.rs`.

### 2.2 `src/views/LibraryView.ts` (3,559 lines), ranked #11

One class with about 120 methods. Real seams, from least to most coupled:

1. **`VirtualList<T>`** (lines 74–217) → `src/views/VirtualList.ts`. It is self-contained and
   already exported. Zero risk.
2. **Column model** (`ColKey`, `ColDef`, `COLS`, `formatOf`, `ProjectedRow`, `toPlaylistItemInput`,
   lines 218–395) → `src/views/libraryColumns.ts`. Pure, so it can be tested with `loadPureModule`
   once `codecLabel`/`fmtTime` come from `format.ts` (done in Phase 2).
3. **Row context menu** (`openRowContextMenu` alone is 370 lines, 3080–3448; plus
   `openRailPlaylistMenu`, `openAddToPlaylistSubmenu`, `positionAndShowMenu`, `bridgeTo`) →
   `LibraryContextMenu.ts`, taking a narrow host interface (selection, playlists, actions).
   It contains Find Tags and Recycle wiring, so it touches the tagger and move entry points.
4. **Drag & drop** (`bindDragEvents` … `commitDragDrop`, 2701–2979, `ActiveDragState`) →
   `LibraryDrag.ts`. Needs access to the rail, the queue rect and playlist mutation, so pass a
   host interface.
5. **Incoming / move flow** (`loadIncoming`, `pickIncomingFolder`, `recycleFiles`,
   `renderIncomingBar`, 1991–2142) → `IncomingBar.ts`. Small, but it is the move path. **Ask first.**
6. **Cascade + smart crates** (964–1211, 2143–2289) → `LibraryCascade.ts`.
7. **Playlist ops** (`applyMutationResult`, `loadPlaylist*`, `promptCreatePlaylist`,
   `commitPermanentSort`, `sortSelectedByTrackOrder`, `nudge…`, `remove…`, 1689–1978 and
   2526–2575). The pure parts already live in `playlistOps.ts`. Move more planning logic there,
   not the DOM.

Order: 1 → 2 → 4 → 6 → 3 → 7 → 5. Tests at regression lines 154–166, 248–251, 359, 443 need to
follow.

### 2.3 `src/main.ts` (1,624 lines), ranked #10

Top-level script with `$()` lookups and module-level `let` state. Seams match its banners:

- `ui/search.ts`: search box, local haystack, semantic hits (323–542).
- `ui/daemonPill.ts`: daemon/indexing/move-progress pill (543–645).
- `ui/transportBar.ts`: waveform scrubber, clip selection, pitch, volume, now-playing
  (646–1228, about 580 lines). This is the **transport** seam. It drives playback through `store`
  and doesn't touch the engine directly, but it is user-facing playback, so ask first.
- `ui/hotkeys.ts`: keyboard map / global F-keys (1229–1366).
- `main.ts` keeps markup, tab wiring and `boot()`.

Each module exports `init(root)`. The main risk is the ordering of module-level side effects,
since several `const x = $("#…")` lookups run at import time.

### 2.4 `src/store.ts` (1,054 lines), ranked #13

- `format.ts`: `fmtTime`, `fmtRate`, `codecLabel`. **Done** (re-exported from `store.ts`).
- `toast.ts`: `toast`, `toastAction`, `triggerLastUndo` (893–1031). Pure DOM, used everywhere.
- `sessionPersistence.ts`: `loadSavedSession`, `initSessionPersistence`, `primeRestoredSession`
  (906–973). `session.ts` already holds the pure part.
- `queue.ts` / transport (`playFrom` … `dispatchMediaKey`, 354–702) is the playback path.
  **Ask first.**
- `movedPathMap` / `recordMovedPaths` / `removeTracksByPath` (145–209): move-flow bookkeeping,
  see #12.

### 2.5 `src-tauri/src/file_ops.rs` (3,062 lines, about 830 of them tests), ranked #14

Seams: `sizing` (free space, `volume_key`, 90–196), `dedupe` (`CatalogDuplicateIndex`, 198–347),
`naming` (`sanitize_segment`, `read_meta`, `render_template`, 448–688), `preview` (689–1165),
`journal` (1166–1221), `execute` (1222–1974), `undo` (1975–2226), `tests`.
**High risk:** this is the move path, `[move-only]` must be rewritten to a directory rule, and the
journal/publish code is the safety-critical part of the app. Recommend leaving it as one file
until there's a reason to change move logic. If it is split, do `naming` and `dedupe` first,
since they are pure and well tested.

### 2.6 Also large (not in the brief)

- `src/api.ts` (2,277 lines): lines 1109–end are `createPreviewBackend()`, a browser-only mock.
  Moving it to `src/api/previewBackend.ts` with a dynamic `import()` would halve the file and
  drop the mock from the Tauri bundle. Low risk, ranked #8.
- `src/views/SettingsDialog.ts` (2,053 lines): `renderLibrary` alone is about 710 lines
  (778–1489) and holds the Move Files preview, grouping and progress UI. That belongs in a
  `MoveDialog.ts`. It is move UI, so ask first. Ranked #15.
- `src-tauri/src/db/playlists.rs` (2,065), `audio/engine.rs` (2,278), `scout.rs` (1,868): not
  audited in depth. The engine is the playback path.

## 3. Dead code

### Rust (`cargo build`, bin profile: 6 warnings; `--tests`: 0)

| Item | Status |
|---|---|
| `telemetry::append_playlist_tracks`, `list_playlist_additions` | test-only → `#[cfg(test)]` (**done**) |
| `shell_menu::parse_cli_open_args` | test-only → `#[cfg(test)]` (**done**) |
| `tagger::flac_meta` `VorbisComments::get` / `set` | test-only → `#[cfg(test)]` (**done**) |
| `file_ops::stage_verify_and_publish`, `preview_move`, `execute_move_with_journal_dir(_progress)`, `undo_move_by_id_with_journal_dir` | test-only → `#[cfg(test)]` (**done**, separate commit) |
| `file_ops::execute_move`, `execute_move_with_progress`, `undo_move_by_id` (masked by `allow(dead_code)`) | unused → removed (**done**) |
| `decoder::path()`, `decoder::slice_bounds()`, `wasapi_out::is_exclusive()`, `telemetry::begin_play` (masked) | unused → removed (**done**) |
| `cpal_out::unpack_int` `#[allow(dead_code)]` | probably stale (it is re-exported by `audio/output.rs`), but `cpal_out` only builds on macOS/Linux. Left alone: it can't be verified on Windows. |
| `RadioCatalogRow`, `CueSlice`, `PreparedDeckTrack::sample_rate` (masked) | fields are written but never read. Left as is (data structs). |

After Phase 2, `cargo build` of the binary reports **0 warnings**.

Note: the non-approved `execute_move*` path (preview + execute in one call) is now test-only.
Production goes through `execute_approved_move_*` exclusively. The tests still use it as a fixture.

### TypeScript

- `covers.atlasBitmap`: no callers (**removed**).
- `api.listScenes`, `api.radioStatus`, `api.getScanStatus`: no callers. Their Rust commands
  `list_scenes`, `radio_status`, `get_scan_status` are still registered. Drop both sides
  together (#16), after checking nothing external (the m4l bridge, music-core) invokes them.
- About 60 `export`ed types and functions are only used inside their own file (mostly `api.ts`
  payload types). That's harmless and keeps them documented, so leave them.
- `tsconfig` already has `noUnusedLocals` / `noUnusedParameters`, so there are no unused locals.
- Config: every `AppConfig` field is read on the Rust or TS side, so there are no stale fields.

## 4. Duplicated logic between TS and Rust

### Path keys (#12, high payoff, medium risk)

| Where | Separator | Case | `\\?\` prefix |
|---|---|---|---|
| `store.ts normalizePathKey` | `/` | always lower | stripped (incl. `UNC`) |
| `tagOps.ts tagPathKey` | `\` | lower only for drive/UNC paths | `\\?\` stripped |
| `moveOps.ts parentDir` | either | lower | not handled |
| `LibraryView` "Open Containing Folder" (inline) | `\` | lower | `file://` stripped |
| `SettingsDialog.groupMovePreview` (inline) | either | lower | not handled |
| Rust `catalog::normalize_key` | via `display_path(to_unc_path)` | lower | normalised |
| Rust `paths::normalize_compare_key` | `/` | ASCII-lower on Windows | via `display_path` |
| Rust `commands::norm_match_path` | `\` on Windows | lower on Windows | via `display_path` |

The TS variants disagree with each other: `/` vs `\` keys, and always-lowercase vs
Windows-only. That's harmless only while each map is filled and read by the same function.
Proposal: one pure `src/pathKey.ts` that mirrors `catalog::normalize_key`, with a shared test
table. Better still, have Rust send a `path_key` alongside each path (track, move pair, Incoming
item) so TS never normalises. This touches move bookkeeping and tagger playing-file detection, so
**ask first**.

### Move sizing

`moveOps.requiredMoveBytes` / `FREE_SPACE_HEADROOM_BYTES` mirror
`file_ops::required_move_bytes` / `FREE_SPACE_HEADROOM_BYTES` by comment. A regression test
cross-checks the Rust source text (line 386). That's acceptable as is. To remove the duplication,
let `preview_move_to_library` take the selected set and return `required_bytes`, or return
per-item `same_volume` plus the constant in the payload.

### Formatting

- Bytes: Rust `fmt_gib`, TS `fmtBytes` ×2 (`PropertiesModal`: `KB` 1 dp / `MB` 2 dp;
  `SettingsDialog`: `KB` 0 dp / `MB` 1 dp). These are visibly different, so unifying them is a
  UI change. Pick one in `format.ts` when someone touches either dialog.
- Durations: `fmtTime` (`h:mm:ss`, `–:––` for null), `tagOps.fmtTrackLength` (`m:ss`, `""`
  for null, documented as matching Rust `fmtDuration`), and an inline `fmt` in `RadioView`.
  Different contracts on purpose. Leave them.
- `esc()` ×11: **unified** in `src/html.ts`.

## 5. Test layout (#7)

`scripts/regression-tests.mjs` (475 lines, 24 tests) mixes two kinds of test:

- **Behavioural**: pure modules via `loadPureModule` (`playlistOps`, `session`, `moveOps`,
  `tagOps`, now `html`, `format`).
- **Wiring / source-grep**: regex over source files.

Recommendation: split it into `scripts/tests/` with `_load.mjs` (`read`, `loadPureModule`)
and per-area files: `playlist.test.mjs`, `session.test.mjs`, `move.test.mjs`,
`tagger.test.mjs`, `galaxy-radio.test.mjs`, `settings-shell.test.mjs`. Run them with
`node --test scripts/tests/`. Keep the grep tests, but name them `*.wiring.test.mjs` so that
anyone splitting a module knows to update them.

This is low risk, but the file has been touched by every v0.5.7 commit. Do it after v0.5.7
merges to avoid conflicts. Not done here.

## 6. Dependency hygiene (#18)

- `package.json`: 2 runtime deps (`@tauri-apps/api`, `three`) and 4 dev deps, all used, with
  `@types/three` matched to `three`. Nothing to cut.
- `Cargo.toml`: every crate has at least one `use`. Notes:
  - `tokio` lists `rt-multi-thread, macros, sync, time`, but `scout.rs` uses
    `tokio::net::lookup_host`, which needs `net`. That feature only arrives transitively, via
    reqwest/tungstenite, so declare it.
  - `windows` features: `Win32_UI_Input_KeyboardAndMouse` has no `use` in the crate. Try removing
    it with a Windows build. `Win32_UI_Shell_Common` is probably needed for the `ITEMIDLIST` used
    by `SHParseDisplayName`.
  - `symphonia` uses `features = ["all"]`, which pulls every codec, including ones the app can't
    play bit-perfectly. Trimming it could cut build time noticeably, but it is a playback-engine
    change. Ask first.
  - `parquet` (`snap` only) is used in exactly one place. Fine, but it is the heaviest compile.

## 7. Clippy (#17, report only)

44 diagnostics, 1 `deny`-level:

- `audio/radio.rs:467`: literal ≈ `FRAC_1_SQRT_2`. Replacing it changes the value in the last
  digits (an engine-output change), so leave it or `#[allow]` it deliberately.
- Identical `if` branches: `audio/radio.rs:1178` (`active_end` is always `chop_len`, so the
  condition is dead), `audio/smtc.rs:43`, `hotkeys.rs:84`. These are behaviour-neutral
  simplifications, but two are in the playback path.
- `audio/radio.rs:896`: `self.lfsr >> 0` is a no-op.
- `config.rs:30`: `impl Default for CatalogMode` can be `#[derive(Default)]`.
- The rest are style (`type_complexity` ×8, `too_many_arguments` ×6, `sort_by_key` ×4…).

## 8. Phase 2: what was done

Each step is a small commit, with `npm run check` green before every one (invariants PASS,
regression tests 24 → 26, `tsc` clean, `cargo test` 89 passed):

1. `test: normalise CRLF in regression-test source reads; reuse loadPureModule`
2. `refactor: share one esc() HTML escaper (src/html.ts)` (adds a test)
3. `refactor: move fmtTime/fmtRate/codecLabel to pure src/format.ts` (importers repointed, adds a test)
4. `chore: remove unused covers.atlasBitmap`
5. `chore(rust): gate test-only helpers behind cfg(test); drop dead accessors`
6. `chore(file_ops): gate test-only move wrappers behind cfg(test); drop unused ones`. This is
   compile-verified dead code only, with no move logic touched. It is a separate commit so it can
   be dropped on its own if you'd rather leave `file_ops.rs` alone until v0.5.7 ships.

Not done, and needs a decision before it starts: #9–#15 (module splits), #12 (path keys), #16
(IPC removals), symphonia feature trim.
