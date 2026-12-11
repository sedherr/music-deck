# Smoke-test and edge-case plan

Written 2026-12-11. Built for the IPC-types migration ([`ipc-types-plan.md`](ipc-types-plan.md)),
but reusable for any release: layers A–C apply to every change, D is the IPC-specific catalogue.

**Rule zero (unchanged):** never touch `D:\Music`, `D:\Music_Canonical`, `D:\Music_Index`.
Automated tests run in temp dirs; manual runs use the sandbox (layer C).

## Layer A: automated, every commit (`npm run check`)

Already in place: check-invariants, the regression tests, `tsc`, the zero-warning gate and
`cargo test`. The IPC work adds:

| Check | Catches |
|---|---|
| Golden wire snapshots (`fixtures/ipc-golden/`) | Any byte change in what Rust sends: renamed or reordered field, `null` ↔ missing, enum spelling |
| Argument round-trip tests: TS-shaped JSON → `serde_json::from_str::<Args>()` | Arg renames, camelCase ↔ snake_case, `null` vs missing optional args |
| `check-bindings.mjs` | Generated TS out of date with Rust |
| `check-ipc-contract.mjs` (+ its mutation tests) | Command registered but not typed, or typed but gone; arg names; return type names |
| `tsc` against generated types | UI code using a field that doesn't exist or has the wrong type |

CI already runs `npm run check` on Windows, macOS and Ubuntu, so the POSIX paths
(case-sensitive keys, `/` roots) are covered there.

## Layer B: browser preview, scripted (no Rust, ~1 min)

`npx vite` + the in-app browser. The preview backend is typed by `Commands` after step 6, so it
can no longer return impossible shapes.
- [ ] App loads, library count matches the preview fixture, first rows render, **zero console errors**.
- [ ] Call every `api.*` method once from a script (`window.__smoke()`, dev-only) and assert that
  each resolves or rejects with a string. Nothing throws a `TypeError`.
- [ ] Each view opens once (Library, Galaxy, Auto DJ, Sample Jar, Scout, Settings, Tagger,
  Properties, Onboarding) with no console errors.

## Layer C: the real app, sandboxed (Windows, ~30 min, before merge)

Use the recipe in `G:\My Drive\Agent-Hub\handoffs\2026-12-11_music-deck_v0.5.7-handoff.md`
("Sandbox smoke-test recipe"):
- Close Music Deck first.
- Back up `config.json`, `telemetry.sqlite` (with the SQLite backup API) and `EBWebView`.
- Create the sandbox under `%LOCALAPPDATA%\Temp\music-deck-smoke\` with dummy WAV/FLAC/MP3 files.
- Launch with `MUSIC_DECK_CONFIG_DIR`/`MUSIC_DECK_DATA_DIR` set for that process only.
- Restore `EBWebView` afterwards.

Build the sandbox library to contain the edge cases on purpose:
- an accented folder (`Étoile/`), plus an uppercase twin path (`ÉTOILE/x.flac` referenced in a playlist)
- an album with `cover.jpg` + a `.cue` (companions)
- a CUE-split album (one FLAC, several tracks)
- a 0-byte or corrupt file, and a file with no tags
- a very long path (> 260 chars, exercises `\\?\`)
- an emoji/CJK filename
- a hardlinked copy (tag writes must keep the link)

Checklist, one line per command group. Every IPC command gets exercised at least once:

| Area | Do | Expect |
|---|---|---|
| Startup | Cold launch; launch again (single instance); launch with a file argument | Library loads, no error toast; second launch forwards; file opens as an `ext:` track |
| Library | Scroll, sort every column, filter, search, facet switch | Rows render; durations, rates and codecs look right; no `NaN`, `undefined` or `[object Object]` |
| Playback | Play, pause, seek, next/prev, play a CUE sub-track, play the corrupt file | Position events tick; track-started/ended fire; corrupt file → `audio://error` toast, app keeps going |
| Spectrum/waveform | Watch the visualiser; open a track's waveform | Animates; the peaks `ArrayBuffer` renders (raw-bytes command) |
| Covers/Galaxy | Open Galaxy; hover; zoom | Atlas mips load; points render |
| Playlists | Create, add, reorder, remove, rename; edit the same playlist from two windows/tabs | Revision conflict handled; `playlists://updated` refreshes the sidebar |
| Session restore | Play a track, quit, relaunch | Last track restored, stopped and highlighted; Play resumes it |
| Incoming + move | Preview the move; exclude one; execute; watch progress; **Undo**; Cancel a large batch | Companions grouped with their album; progress events; undo restores and relinks playlists; nothing deleted |
| Tagger | Find Tags on the playing file (incl. a `\\?\`-shaped path); preview; apply on a **sandbox copy** only; undo | Diff correct; hardlink count unchanged after the write; undo restores |
| Radio | Start, skip, chop, stop | `radio://state` updates; replenish failure shows a toast |
| Scout / Sample Jar / Auto DJ | Open each; run one action | Progress events; no console errors |
| Settings | Change, save, relaunch; add an accented library folder twice with different case | Persisted; duplicate folder rejected (`samePath`) |
| Core offline | Run with `music-core` unreachable | "Core offline" state; `core://error` handled; the `Value`-returning core commands fail gracefully |
| Errors | Trigger a command error (e.g. move to a forbidden root) | String error surfaces as a toast, not a crash |

Record the result per row (pass / fail + note) in the PR description.

## Layer D: edge-case catalogue for the IPC migration

Each item is either covered by an automated test (✓A) or by a layer-C row (✓C). An item with
neither blocks the merge.

### Numbers
1. **Integers above 2^53**: JSON numbers silently lose precision in JS. Audit every `i64`/`u64`
   for hashes, nanosecond times and sample positions on long files. Fix by sending a string or
   proving the range. ✓A (golden test with a max-realistic value)
2. **Non-finite floats** (`NaN`, `inf`) serialise as `null`. Find the float fields that can be
   non-finite (BPM, loudness, spectrum, similarity, ratings). Each one is either clamped in Rust
   or typed `number | null`. ✓A
3. **Negative values in `u64`-typed TS numbers**: N/A on the wire, but check the
   `i64` → `u64` casts in Rust don't wrap (e.g. `duration_ms` from a corrupt file). ✓C (corrupt file)
4. **`usize` export**: undocumented in `ts-rs`. Pin the output with a test. ✓A

### Optionality
5. **`null` vs missing** (`skip_serializing_if`): the TS type must match exactly, and UI code
   doing `=== null` / `!== undefined` must be checked at each such field. ✓A golden + `tsc`
6. **Optional command args**: send `null` vs omit (`mip: mip ?? null`). Test both against
   `Option<T>` params. ✓A round-trip
7. **Empty collections**: `[]` vs `null` for `Vec`, and `{}` for maps. ✓A golden

### Shape
8. **Tagged enums** (`op`, `action`): every variant has a golden test, and the TS union is
   exhaustive (`switch` + `never`). ✓A
9. **Untagged enum** (`ValuesRepr`): both representations round-trip. ✓A
10. **`flatten`**: no field-name collisions between the flattened and outer structs. ✓A golden
11. **Enum-keyed maps** (`BTreeMap<TagField, String>`): the key spelling matches the TS union. ✓A
12. **Field renames**: `rename_all` on some structs but not others. Snake_case fields must stay
    snake_case (the UI reads `duration_ms`, not `durationMs`). ✓A golden
13. **Ad-hoc `json!` events** (4) become structs. Keys must stay camelCase exactly as today
    (`trackId`, `positionMs`). ✓A golden

### Transport
14. **Raw-bytes commands** (3, `ipc::Response`): excluded from generation, typed `ArrayBuffer`
    by hand; check they still arrive as bytes, not JSON. ✓C (waveform, covers)
15. **`Value` returns** (7): each becomes a struct with a golden test, or `unknown` with
    validation at the call site. ✓A/✓C (core offline)
16. **Errors** stay `String`. A command that panics vs one that returns `Err`: the UI shows a toast
    in both cases. ✓C
17. **Event before listener**: early `core://status`/`audio://status` emits before the UI
    subscribes. Behaviour is unchanged, but confirm it still recovers on reload. ✓C
18. **Payload size/time**: `list_tracks` JSON size and parse time on the 18k library must stay
    the same (±1%). Measure before step 2 and after step 5. ✓C (dev build, timing logged)

### Strings and paths
19. **Unicode, emoji, CJK, very long and `\\?\` paths** through every path-carrying payload. ✓C
    sandbox library + `path-keys.json`
20. **Path keys never sent back as locators**: UI sends raw paths only. ✓A (existing tests)

### Compatibility
21. **Persisted data**: saved sessions (`ext:` ids, frozen), `localStorage`/WebView state and
    `config.json` must still load after the swap. Relaunch with pre-migration state. ✓C
22. **Preview backend**: after the `Commands` typing, it either matches real shapes or fails
    `tsc`. ✓A
23. **Mixed versions**: none. The UI and core ship together in one binary. Note it and move on.

## Exit criteria

- Layer A is green on all three CI OSes.
- Layer B: no console errors.
- Layer C: every row passes on Windows, with results in the PR.
- Every layer-D item is ticked.
- `list_tracks` size/time is unchanged.
- The backups were restored and the real library was never opened by the sandbox run.
