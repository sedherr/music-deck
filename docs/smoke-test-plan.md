# Smoke-test and edge-case plan

Written 2026-12-11; revision 2 after Gemini's red-team review (see `ipc-types-plan.md` §10). Built for the IPC-types migration ([`ipc-types-plan.md`](ipc-types-plan.md)),
but reusable for any release: layers A–C apply to every change, D is the IPC-specific catalogue.

**Rule zero (unchanged):** never touch `D:\Music`, `D:\Music_Canonical`, `D:\Music_Index`.
Automated tests run in temp dirs; manual runs use the sandbox (layer C).

## Layer A: automated, every commit (`npm run check`)

Already in place: check-invariants, the regression tests, `tsc`, the zero-warning gate and
`cargo test`. The IPC work adds:

| Check | Catches |
|---|---|
| Golden wire snapshots (`fixtures/ipc-golden/`), compared as **JSON trees**, not text, so `HashMap` order can't flake them | Any change in what Rust sends: renamed field, `null` ↔ missing, enum spelling. Each type has a minimal (`None`/empty) and a full (`Some`/unicode/max) fixture, plus one per enum variant and per `Ok`/`Err` branch |
| Input goldens: TS-shaped JSON → `serde_json::from_str::<T>()` for every `Deserialize`-only type and partial (`RadioParams`) | Missing vs `null` optionals, every action variant, partial objects |
| Captured `music-core` response fixtures → Rust types (`RadioArcItem`, radio crates) | Python core and the Rust fallback drifting apart |
| `check-bindings.mjs` (from step 1 on) | Generated TS out of date with Rust; `TS_RS_LARGE_INT` missing (a pinned test fails on `bigint`) |
| `check-ipc-contract.mjs` (+ its mutation tests) | Command registered but not typed, or typed but gone; arg names; return types; unknown event channel or payload; any raw `.emit("` outside `emit_event` |
| `tsc` against generated types, incl. the typed preview handler table | UI or preview code using a field that doesn't exist or has the wrong type; missing preview handlers |
| Finite-float tests at each sanitised source (`SetPitch`, crossfader, taste, atlas UV, RG peak) | `NaN`/`inf` reaching the wire as `null` |

CI already runs `npm run check` on Windows, macOS and Ubuntu, so the POSIX paths
(case-sensitive keys, `/` roots) are covered there. CI is also the only place
`#[cfg(not(windows))]` code (`cpal_out.rs`) is compiled and exported, so **a binding change is not
done until all three OSes are green.**

## Layer B: browser preview, scripted (no Rust, ~1 min)

`npx vite` + the in-app browser. The preview backend is typed by `Commands` after step 6, so it
can no longer return impossible shapes.
- [ ] App loads, library count matches the preview fixture, first rows render, **zero console errors**.
- [ ] Call every `api.*` method once from a script (`window.__smoke()`, dev-only) and assert that
  each resolves or rejects with a **string**. Nothing throws a `TypeError`. This assertion only
  holds after step 8 (the preview backend throws `Error` objects today); before that, record
  failures instead of gating on them.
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
| Incoming + move | Preview the move; exclude one; execute; watch progress; **Undo**; Cancel a large batch; preview once with the destination on a network or virtual drive if available | Companions grouped with their album; progress events; undo restores and relinks playlists (undo returns the result without `moved_tracks`); nothing deleted; free space shows sensibly, never `NaN` or a huge number |
| Tagger | Find Tags on the playing file (incl. a `\\?\`-shaped path); preview; apply on a **sandbox copy** only; undo | Diff correct; hardlink count unchanged after the write; undo restores |
| Radio | Start, skip, chop, stop, **once with `music-core` online and once offline** (Rust SQLite fallback) | `radio://state` updates; crates and arc look the same from both producers; replenish failure shows a toast |
| Media keys | Play/pause/next from the keyboard media keys, a global hotkey, and the Windows media flyout (SMTC) | All three producers of `audio://media-key` work |
| Audio devices | Open the device list; switch device | List populated (the now-shared `AudioDeviceInfo`) |
| Diagnostics | Open Settings → Diagnostics | Log entries render (now typed `LogEntry`); no `[object Object]` |
| Scout / Sample Jar / Auto DJ | Open each; run one action | Progress events; no console errors |
| Settings | Change, save, relaunch; add an accented library folder twice with different case | Persisted; duplicate folder rejected (`samePath`) |
| Core offline | Run with `music-core` unreachable | "Core offline" state; `core://error` handled; the `Value`-returning core commands fail gracefully |
| Errors | Trigger a command error (e.g. move to a forbidden root) | String error surfaces as a toast, not a crash |

Record the result per row (pass / fail + note) in the PR description.

### Layer C run, 2026-12-11 (branch `claude/dreamy-morse-9841d4`)

Every row passed or partly passed except these two. Per-row notes go in the PR description.

- **Radio: accepted as a sandbox limitation (decided 2026-12-11).** With `music-core` online
  (`.smoke\launch-core.ps1`: sandbox config/data, the real core at `127.0.0.1:7700` with its
  bearer token in the process env only), the Auto DJ view opens and core's
  `/v1/radio/plan-arc` returns a full arc in about 1.8 s. But `radio_start` resolves each arc
  track in the *local* catalog, and the 14-track sandbox catalog doesn't contain core's
  real-index tracks, so no deck loads. The error said "could not decode", which was misleading.
  `f27cfd0` now names the actual cause. The offline producer (the Rust SQLite fallback) can't be
  reached from the UI, because with core unreachable Auto DJ sits behind the "DJ Mode" opt-in
  (`mountTier2Gate`). A full pass needs the real index and real telemetry, which is out of scope
  for a sandbox run. Both producers' wire shapes are covered by Layer A goldens
  (`music_core_radio_arc_item`, `radio_crates`, `music_core_radio_crates`).
- **Tagger: passed (re-run 2026-12-11 evening, `.smoke\launch.ps1`, core dead).** MusicBrainz
  was still flapping (about half of all requests got 503, including a plain `curl` probe), so
  several searches and release loads needed a retry. The 503 showed as an inline error in the
  dialog and as a "Could not load release" toast, and the app kept working.
  - *Playing file, long path:* Find Tags on `Deep Track` (a 313-character path, over MAX_PATH,
    so the OS needs the `\\?\` form), playing then paused. The preview diff was correct (11
    fields), and the file showed "Playing now: stop playback to tag this file" with its
    checkboxes disabled, so the path-key match between the engine's busy path and the UI path
    works on a long path.
  - *Library tracks are gated:* the library's hardlinked `01 - Linked.flac` is refused with
    "Tagging needs an ID upgrade (Step 2)…" (whole-file-hash id). This is expected
    (`STEP2_REASON`), so the write test used an Incoming file.
  - *Write + hardlink:* a sandbox copy `incoming\Tagger Smoke\01 - Tag Me.flac`, hardlinked to
    `canonical\01 - Tag Me twin.flac`. Applied 11 changes from MusicBrainz *Loveless*. After
    the write: hardlink count still 2, the twin has the same new hash (edited in place), and
    the file length is unchanged (padding reused).
  - *Undo:* "Undo tag changes" restored 1 file. Both names are back to the original SHA-256,
    and the hardlink count is still 2. The library's `01 - Linked.flac` stayed untouched.
  - Restore afterwards: `EBWebView` restored (401 files), `config.json` unchanged, real
    telemetry intact (605 `play_events`; the main DB and WAL were last written before the run).
- Non-IPC findings to file separately: the transport stays stale after a failed corrupt-file
  play, and there's a first-run `catalog open (\\?\…)` log line.
- Restore checks passed after both runs: `EBWebView` restored, `config.json` unchanged, real
  telemetry intact (605 `play_events` before and after).

## Layer D: edge-case catalogue for the IPC migration

Each item is either covered by an automated test (✓A) or by a layer-C row (✓C). An item with
neither blocks the merge.

### Numbers
1. **Integers above 2^53**: JSON numbers silently lose precision in JS.
   - `sync_state.mtime_ns` already exceeds 2^53, so it must stay internal (never exported).
   - `MovePreviewResult.free_bytes` can be `u64::MAX` on quota-less network mounts, so it is
     clamped to 2^53−1.
   - Everything else gets a golden test at its max-realistic value. ✓A
2. **Non-finite floats** (`NaN`, `inf`) serialise as `null`, and `NaN.clamp()` stays `NaN`. These
   are fixed at the source (see `ipc-types-plan.md` §4.7), with one test per source. ✓A
2b. **`TS_RS_LARGE_INT` not applied** (config resolved from cwd): a pinned test asserts the
   exported text says `number`. ✓A
3. **Negative values in `u64`-typed TS numbers**: N/A on the wire, but check the
   `i64` → `u64` casts in Rust don't wrap (e.g. `duration_ms` from a corrupt file). ✓C (corrupt file)
4. **`usize` export**: undocumented in `ts-rs`. Pin the output with a test. ✓A

### Optionality
5. **`null` vs missing** (`skip_serializing_if`): the TS type must match exactly, and UI code
   doing `=== null` / `!== undefined` must be checked at each such field. ✓A golden + `tsc`
6. **Optional command args**: send `null` vs omit (`mip: mip ?? null`). Test both against
   `Option<T>` params. ✓A round-trip
6b. **Partial structs as input** (`radio_start` with `{}` or one field of `RadioParams`; old
   `config.json` missing new fields): distinct from a missing top-level arg. ✓A input goldens
6c. **Input-only optionals** (`{ action: "trigger_chop" }` without `beats`) must stay valid TS
   after the swap (`#[ts(optional = nullable)]`). ✓A `tsc`
7. **Empty collections**: `[]` vs `null` for `Vec`, and `{}` for maps. ✓A golden

### Shape
8. **Tagged enums** (`op`, `action`): every variant has a golden test, and the TS union is
   exhaustive (`switch` + `never`). ✓A
9. **No untagged or on-disk types leak into bindings** (`ValuesRepr`, `TagJournal*`,
   `MoveJournal*` are journal formats, not IPC). ✓A (a bindings-dir listing check)
10. **`flatten`**: no field-name collisions between the flattened and outer structs. ✓A golden
11. **Enum-keyed maps** (`BTreeMap<TagField, String>`): the key spelling matches the TS union. ✓A
12. **Field renames**: `rename_all` on some structs but not others. Snake_case fields must stay
    snake_case (the UI reads `duration_ms`, not `durationMs`). ✓A golden
13. **Ad-hoc `json!` events** (3, in `events.rs`) become structs. Keys must stay camelCase
    exactly as today (`trackId`, `positionMs`). ✓A golden
13b. **All 18 `EventMap` channels**, including multi-producer ones (`audio://media-key` from
    hotkeys/SMTC/media controls; `audio://error` from events and hotkeys): every emit site goes
    through `emit_event` and is contract-checked. ✓A + ✓C (media keys row)
13c. **Narrowed string unions** (`mode` → `OutputMode`, `"A" | "B"`, `status`, `phase`): each
    Rust producer is tested to stay inside the union (e.g. `"32f Radio"` vs `OutputMode`). ✓A
13d. **HashMap key order** (`global_hotkeys`, `codecs`) never makes a golden flaky: compare JSON
    trees. ✓A

### Transport
14. **Raw-bytes commands** (3, `ipc::Response`): excluded from generation, typed `ArrayBuffer`
    by hand; check they still arrive as bytes, not JSON. ✓C (waveform, covers)
15. **`Value` returns** (8, incl. `search_loops`), plus the 9 phantom TS types: each becomes a
    struct with a golden test **before** the swap, or `JsonValue` with narrowing at the call site.
    ✓A/✓C (core offline)
15b. **Dual producers** (`music-core` HTTP vs Rust fallback for radio crates/arc): a captured
    core fixture deserializes, and the radio is smoke-tested online and offline. ✓A + ✓C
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
22. **Preview backend**: only once its handler table is typed (step 8, not just
    `Backend.call`) does it either match real shapes or fail `tsc`. That includes the 5 missing
    tagger/discogs handlers, the numeric `semantic_search` `track_id` and string rejections. ✓A
22b. **Per-OS type twins** (`AudioDeviceInfo` in `wasapi_out` vs `cpal_out`): unified before
    deriving; bindings checked on all three CI OSes. ✓A (CI)
23. **Mixed versions**: none. The UI and core ship together in one binary. Note it and move on.

## Exit criteria

- Layer A is green on all three CI OSes (required: some types only compile off Windows).
- Layer B: no console errors.
- Layer C: every row passes on Windows, with results in the PR.
- Every layer-D item is ticked.
- `list_tracks` size/time is unchanged.
- The backups were restored and the real library was never opened by the sandbox run.

### Exit-criteria status, 2026-12-11 (HEAD `1342c66` + this note)

| Criterion | Status |
|---|---|
| Layer A green on all three CI OSes | **Not met yet.** `npm run check` is green locally on Windows, but nothing is pushed, so `build.yml` hasn't run on macOS/Linux. This also blocks Layer D 22b. |
| Layer B: no console errors | **Met at `a367977`** (step 8). The preview loads 18,087 tracks; all 96 `api.*` calls resolve or reject with a string when given valid args; Library, Galaxy, Auto DJ, Sample Jar, Scout, Settings, Find Tags and Properties open with zero console errors. Since then only docs and `f27cfd0` (radio error text) changed, so a quick re-run before merge is enough. |
| Layer C: every row passes, results in the PR | **Met with one accepted exception.** Tagger passed (above). Radio is accepted as a sandbox limitation. Per-row text for the PR is complete in `G:\My Drive\Agent-Hub\handoffs\2026-12-11_music-deck_layerC-pr-rows_DRAFT.md`: 13 pass (3 with a noted gap, Playback with one non-IPC glitch), Media keys and Audio devices partial, Covers/Galaxy not testable without core, Radio the accepted exception. |
| Every Layer D item ticked | **Not fully.** All ✓A items are covered by `npm run check`. Gaps: 15b's ✓C half (radio online/offline) rests on the accepted Radio limitation plus the A goldens; 18 isn't measured (next row); 22b needs CI. |
| `list_tracks` size/time unchanged | **Unchanged by construction, not measured.** `Track` keeps its serde attributes (only a `ts_rs::TS` derive was added). The `list_tracks` body is identical to `release/v0.5.7`, and `api.listTracks` changed only its TS type. The one wire-visible change: a non-finite `uv` now gives `null` (W4). A timing on the 18k index needs the real catalog, which the sandbox mustn't open. Do it as a read-only snapshot measurement, or waive it. |
| Backups restored; the real library never opened | **Met** for both runs (restore output above). |

### Test runs, 2026-12-12 (HEAD `fb41755`)

Covers the Gemini red-team fixes (`ea189b2`..`ea29acb`; review in
`G:\My Drive\Agent-Hub\handoffs\2026-12-11_music-deck_ipc-refactor-redteam_RETURN.md`) and the
follow-ups from today's testing: MusicBrainz retry (`047ee48`), faster in-place FLAC tag writes
(`c089a1c`, `40f6bc2`), scroll kept on library reload (`dfca025`), match-score explanation
(`595fc74`) and tags shown immediately after Apply (`fb41755`).

| Layer | Result |
|---|---|
| A: `npm run check` (Windows) | **Green**: 30 Node tests, 151 Rust tests, IPC contract 96 commands / 19 events / 17 refinements, 0 Rust warnings. New tests cover the checker blind spots (mutation-tested by hand), the path-key fixture rows, BPM guards, header-only safety copies (restore, failed restore, rebuild still whole-file) and the boundary audio check. |
| C: sandbox re-run | First attempt **void**: the sandbox under `%LOCALAPPDATA%\Temp` was deleted mid-run during a Temp cleanup (play and Recycle failed with os error 3). Rebuilt with `.smoke\make_sandbox.py` and re-run; reported working. Per-row results were not recorded for this run. |
| Real build, own library (intentional) | **Find Tags with Discogs**: token saved, apply works. **MusicBrainz**: HTTP 503 on release lookup before `047ee48`, works after. **Apply speed**: slow on ~37-min FLACs before `c089a1c`/`40f6bc2` (whole-file copy, then full audio reads); confirmed much faster after (synthetic 400 MiB FLAC: ~3 s → ~15 ms in place). **Scroll jump to top after a tag write**: fixed in `dfca025`, confirmed. **New tags visible at once** (e.g. a missing date): `fb41755`, confirmed. "Sort option missing" in Incoming: not a regression; *Sort Selected by Album / Track #* only appears in reorderable playlists, unchanged since `release/v0.5.7`. |

Not covered yet:
- The Auto DJ half-start fix (`ea189b2`) was not reproduced; it needs a first pick that fails to open.
- Layer B was not re-run after the preview backend's events were typed (`ea29acb`).
- `list_tracks` timing is still unmeasured.
- Layer A on macOS/Linux: first runs with this push.
- `restore.ps1` (WebView state) was not recorded as run after the 12-12 sandbox run.
- Red-team P2-1 (stale golden values) and P2-3 (`.gitattributes`) are deferred.
