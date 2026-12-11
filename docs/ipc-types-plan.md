# Plan: generated IPC types (audit #22)

Status: **all steps done** (0a, 0b, 1–8; §12–§19). Remaining from §8: the Windows sandbox checklist (smoke plan, layer C). It has passed except Tagger (blocked by MusicBrainz 503s). Radio is accepted as a sandbox limitation; see the smoke plan's Layer C run notes. Revision 2 (2026-12-11), after Gemini's
red-team review (`G:\My Drive\Agent-Hub\handoffs\2026-12-11_music-deck_ipc-types-plan-redteam_RETURN.md`).
I checked every P0/P1 finding against the code before acting on it; §10 lists what changed and why.
The test plan that goes with this is [`smoke-test-plan.md`](smoke-test-plan.md).

## 1. The problem, measured

The UI (TypeScript) and the core (Rust) exchange messages over Tauri IPC. Today both sides
describe every message by hand, and nothing checks that the two descriptions agree.

| What crosses the boundary | Count |
|---|---|
| Registered commands | **97**: 87 in `commands::*`, 10 in `tagger::commands::*` |
| …that return a bare `T` (not `R<T>`) | 8 (`engine_status`, `core_status`, `radio_status`, `get_scan_status`, …) |
| …that return untyped `serde_json::Value` | **8** (`request_stems`, `get_stem_job`, `list_scenes`, `core_sync`, `core_health`, `core_enrich_delta`, `list_radio_crates`, `search_loops`) |
| …that return raw bytes (`ipc::Response`) | 3 (`load_cover_atlas`, `load_waveform_peaks`, `load_radio_peaks`) |
| Rust types with `#[derive(Serialize)]` | 85 |
| Structs that embed `serde_json::Value` | `CoreStatus`, `RoulettePackSummary.provenance`, `Diagnostics` (incl. `log: Vec<Value>`) |
| Hand-written TS types in `src/api.ts` | 87, of which **9 have no Rust struct at all** (`LoopSearchItem`, `RoulettePackLane`, `StemJobResponse`, `RadioCrate(s)`, `CoreHealth`, `CoreSyncStatus`, `CoreEnrichStatus`, `CoreEnrichTriggerResponse`) |
| Event channels | **19** channels, ~32 emit sites in several modules (a whitespace-tolerant scan; `update-progress` and `scout://progress` put the channel name on the next line) (`events.rs`, `hotkeys.rs`, `smtc.rs`, `media_controls.rs`, …); 3 payloads are ad-hoc `json!({...})` |
| Types defined differently per OS | `AudioDeviceInfo` (`wasapi_out.rs` vs `cpal_out.rs`) |
| 64-bit integer fields / float fields | ~138 / 61 |

**Optionality today.** `api.ts` uses `field?: T` 78 times. Only **6** Rust fields actually omit
the key (`skip_serializing_if`, all in `file_ops.rs`). The other 72 `?:` are output fields Rust
always sends, or input fields Rust accepts as missing. The UI usually copes with both, but the
types don't say which is true.

## 2. Goal and non-goals

**Goal:** the TS type of every IPC payload is generated from the Rust type. A Rust change the
UI hasn't caught up with fails `npm run check`, instead of misbehaving at runtime.

**Non-goals:**
- No change to command names, arg names or how commands are called.
- No structured errors (audit #23); errors stay `String`.
- **No wire change** for normal values. The JSON stays semantically identical (§6). The only
  exceptions are explicit drift and robustness fixes (step 4), each in its own commit with its
  own test.

## 3. Tool choice

**`ts-rs` 12.x (types only) + our own checked command and event contract.** Gemini agreed with
this, and it stays the choice:
- It keeps the `Backend` seam that the preview backend and tests depend on.
- It adds no runtime code.
- It avoids depending on `tauri-specta`, which is still on `2.0.0-rc.*`.

**What would flip it:** `tauri-specta` ships a stable 2.0 with a pluggable transport (so our
`Backend` seam survives), or `check-ipc-contract.mjs` grows past ~200 lines of workarounds.
Re-check at each step that touches the contract.

## 4. Decisions settled in the spike (step 1)

Each decision gets a Rust test that pins the generated TS text, so a crate upgrade can't
silently change it.

1. **64-bit integers → `number`**, never `bigint` (`JSON.parse` never produces a bigint).
   - **Where the setting lives (P0 fix):** Cargo reads `.cargo/config.toml` relative to the
     *working directory*, not `--manifest-path`, so a file under `src-tauri/.cargo/` is ignored
     by `npm run check`. Set `TS_RS_LARGE_INT=number` in **two** places:
     - a **repo-root** `.cargo/config.toml` `[env]`, for ad-hoc `cargo` runs
     - **explicitly** in the child-process `env` of `scripts/check-bindings.mjs` and `npm run gen:bindings`
   - The pinned test asserts that `Track.duration_ms` exports as `number`. If the setting is
     ever missing, the check fails loudly instead of quietly emitting `bigint`.
   - The spike also confirms that a changed value forces re-expansion; if it doesn't, document
     `cargo clean -p music-deck`.
   - `usize` follows the same setting (pinned).
   - Values that can really pass 2^53: the internal-only `sync_state.mtime_ns` must never be
     exported. `MovePreviewResult.free_bytes` can report `u64::MAX` on quota-less network/FUSE
     mounts, so it gets clamped to `2^53−1` (step 4).
2. **Optionality: output and input are handled differently (P0 fix).** `ts-rs` emits `field?:`
   only when the field has **both** `default` and `skip_serializing_if`. So:
   - **Output types:** `Option<T>` becomes `T | null`, and only the 6 skip fields in `file_ops.rs`
     become `field?: T`. That's the truth. Step 3 will surface the TS `?:` that are wrong.
   - **Input-only types** (`Deserialize` only): `RadioDeckAction` (`TriggerChop.beats`,
     `DislikeCut.track_id`), `PlaylistItemInput`, `PlaylistMutationOp::Append`,
     `InspectTrackInput`, `ApprovedMovePair` get `#[ts(optional = nullable)]` on their `Option`
     fields (`#[ts(optional)]` on `#[serde(default)]` non-Option fields like
     `ApprovedMovePair.is_companion`). This keeps `{ action: "trigger_chop" }` valid. The spike
     confirms the exact attribute spelling in 12.x.
   - **A type that is both output and partial input:** `RadioParams` is sent whole in
     `RadioStatePayload.params`, but `radio_start` accepts a partial object (`#[serde(default)]`).
     Its generated type stays all-required. The command contract types the arg as
     `{ params: Partial<RadioParams> | null }`, backed by a Rust test that deserializes `{}` and a
     one-field object.
3. **Tagged enums** (`PlaylistMutationOp` `tag="op"`, `RadioDeckAction` `tag="action"`): these
   must become discriminated unions with matching variant names. Pinned.
4. **Untagged and on-disk types stay out.** There are no `untagged` types on the IPC surface.
   (`ValuesRepr` is a private tag-journal helper; the first plan was wrong about it.) **Do not
   export** `TagJournal*` / `MoveJournal*` or any other on-disk format.
5. **`flatten`** (`MoveExecuteResponse`, the shell-open response): these must become
   intersection types. Pinned. Note that `execute_move_to_library` returns `MoveExecuteResponse`
   while `undo_move_to_library` returns bare `MoveExecuteResult`. `api.ts` conflates the two
   today, which is drift item #1 for step 3.
6. **Maps:**
   - `HashMap<String, usize>` → `Record<string, number>`.
   - `BTreeMap<TagField, String>` → `Partial<Record<TagField, string>>`, with the key spelling pinned.
7. **Non-finite floats.** These are fixed at the source in step 4, not typed as `number | null`.
   `serde_json` writes `NaN`/`±inf` as `null`, and `f32::NAN.clamp(..)` is still `NaN`. Known
   sources:
   - `EngineCmd::SetPitch` and the radio `SetPitch`/`SetCrossfader` (they clamp without an `is_finite` check)
   - taste accumulation (`TasteSeed.score`, `avg_completion`)
   - `Track.atlas_uv` / `rg_track_peak` (a corrupt `cover_atlas_uv` or `true_peak_dbtp`)
   - `RadioArcItem` floats arriving unvalidated from `music-core`

   JSON can't carry `NaN` *into* Rust, but it can carry `±inf`: `1e40` overflows an `f32`
   (pinned by the `radio_deck_action` golden). `clamp(inf)` is safe, so the `NaN` sources are
   internal maths and stored data. The fix is a finite check at each source, with a test per source.
8. **String fields the TS narrows to unions.** Rust keeps them as `String`, but the TS types
   them as unions:
   - `EngineStatus.mode` → `OutputMode`
   - `RadioStatePayload.active_deck` and the `RadioDeckAction.deck` fields → `"A" | "B"`
   - `MovePreviewItem.status`, `ScanProgress.phase`, `AiReadiness.accelerator`, `ReleaseCandidate.source`

   In step 2 these get `#[ts(type = "…")]`. That keeps today's TS type, so `tsc` stays green.
   Each one comes with a Rust test that every value the code can produce is in the union. (For
   example, `events.rs` checks for `"32f Radio"`, which `OutputMode` lacks today, so that is
   drift.) Turning them into Rust enums is a later, separate change.
9. **Layout:**
   - One file per type under `src/bindings/`, plus a generated `index.ts` barrel; `api.ts`
     re-exports from it.
   - The generated files are **committed**, so `tsc` and the preview work without cargo, and
     review diffs show type changes.
10. **`serde_json::Value`:** enable the `ts-rs` feature `serde-json-impl` (needed for step 2 to
    compile). The goal is still to shrink `Value` on the IPC surface:
    - `Diagnostics.log` becomes `Vec<LogEntry { at, source, message }>` (step 0a).
    - `provenance` and the `catalog`/`telemetry` blobs stay `JsonValue`, and the TS side narrows
      them where it reads them.

## 5. Command and event contract (what `ts-rs` doesn't cover)

### 5.1 `src/commands.ts`

A hand-maintained but **checked** map, `Commands`, with one entry per command:
`{ args: {...camelCase keys...}; ret: T }`.
- `Backend.call` becomes `call<K extends keyof Commands>(cmd: K, args: Commands[K]["args"]): Promise<Commands[K]["ret"]>`.
- `R<()>` → `void`, `Response` → `ArrayBuffer`, and a bare `T` → `T`.

### 5.2 `EventMap`

`EventMap` is checked the same way: every `.emit("channel", payload)` / `emit_to` site
anywhere under `src-tauri/src/` must name a channel in `EventMap`, and the payload's Rust type
must match. Multi-producer channels like `audio://media-key` (hotkeys, SMTC, media controls) and
`audio://error` count too. To make this checkable, emits go through one helper,
`emit_event(app, Channel::X, &payload)`, and the checker enforces that no raw `.emit("` remains.

### 5.3 `scripts/check-ipc-contract.mjs`

This runs in `npm run check`. Every pattern must tolerate line breaks: `update-progress` and
`scout://progress` are emitted as `.emit(\n "channel", …)`, which a `.emit("` grep misses. It's built to resist the patterns Gemini found in today's code:
- Collect handlers from `generate_handler!`, whatever module path they live in (`commands::*`
  and `tagger::commands::*`). Then find each fn by name across `src-tauri/src/`.
- Allow any attributes between `#[tauri::command]` and the `fn` (e.g. `#[allow(clippy::…)]`).
  **Fail closed** on `#[tauri::command(...)]` with arguments (`rename_all`, `async`), since that
  changes the casing rules.
- Drop extractor params by type (`State<…>` with or without a lifetime, `AppHandle`, `Window`,
  `WebviewWindow`, `tauri::ipc::Request`, `Channel<…>`). Convert the rest to camelCase and
  compare them to the `args` keys.
- Normalise return types:
  - strip `R<…>` / `Result<…, String>`; bare `T` passes through
  - strip path qualifiers (`crate::…::`, `super::`, `file_ops::`)
  - map `Vec<T>`→`T[]`, `Option<T>`→`T | null`, `()`→`void`, `Response`→`ArrayBuffer`
- A short, explicit **refinement table** lists the places where TS is deliberately narrower:
  - `mip: Option<u8>` ↔ `0|1|2|null`
  - `params: Option<RadioParams>` ↔ `Partial<RadioParams>|null`
  - `stars: Option<f64>` ↔ `Stars|null`

  Anything else that differs fails.
- `Value` returns are allowed only via an allowlist, and step 5 empties it.
- **Parse the TS side with the TypeScript compiler API** (`ts.createSourceFile`, already a
  devDependency), not regexes.
- **Mutation-tested:** rename a param, drop a command, add an unlisted command, change a return
  type, add a raw `.emit("`, add an unlisted channel. Each one must fail.

### 5.4 Preview backend (honest version)

Typing `Backend.call` does **not** type-check `previewBackend.ts`, whose handler table is
`Record<string, (a: any) => unknown>` with an `as T` cast. Step 8 handles it separately:
- Type the table as `{ [K in keyof Commands]: (args: Commands[K]["args"]) => Commands[K]["ret"] | Promise<…> }`
  and remove the cast. `tsc` then demands all 97 handlers.
- Add the 5 missing handlers: `tagger_release`, `tagger_preview`, `discogs_token_set|clear|test`.
- Fix the shape bugs this exposes:
  - `semantic_search` returns a numeric `track_id`
  - `EngineStatus`, `get_app_config` and `preview_move_to_library` return incomplete objects
- Reject with strings, not `Error` objects, to match Tauri.

## 6. Golden wire snapshots (the safety net, step 0b)

- **Compare as JSON trees, not text.** Parse both sides into `serde_json::Value` (its map is
  `BTreeMap`-backed; keep `preserve_order` off). `HashMap` fields (`AppConfig.global_hotkeys`,
  `TrackPropertiesSummary.codecs`) iterate in random order, so string compares would flake.
- **At least two fixtures per type:** minimal (every `Option` `None`, empty vecs) and full (every
  `Option` `Some`, unicode, max-realistic numbers). Also one per enum variant, and both the `Ok`
  and `Err` shapes for multi-branch builders like `get_diagnostics`.
- **Inputs too:** for every `Deserialize`-only arg type and partial (`RadioParams`), TS-shaped
  JSON fixtures must deserialize. These cover missing optionals, `null` optionals and every
  action variant. Arg *casing* comes from the `#[tauri::command]` macro, not serde, so §5.3
  checks it rather than these tests.
- **Dual producers:** `list_radio_crates` and `RadioArcItem` can come from `music-core` HTTP *or*
  the Rust SQLite fallback. A Rust-only golden can't prove the two agree, so:
  - commit a captured real `music-core` response as a fixture, and test that it deserializes
    into the Rust type
  - smoke layer C runs the radio both online and offline
- **Raw-bytes commands** are outside JSON: they get no golden, and they're smoke-tested.
- **Sliced** into four commits (Catalog/Playlists/Config · Audio/Radio/Events ·
  Moves/Tagger/Scout/Jar · Settings/Diagnostics/Shell/Core), so each one is reviewable. Slice 4
  was added after slice 3: a scan of every command return type found 10 types outside the
  first three groups (`AiReadiness`, `CoreStatus`, `Diagnostics`, `ResolvedShellBatch`,
  `RevealResult`, `SearchHit`, `ShellMenuStatus`, `TailscaleStatus`, `TrackPropertiesReport`,
  `UpdateInfo`), plus the `core://*`, `indexer://progress`, `library://updated` and
  `shell://inbox-updated` event payloads.
- **Coverage is enforced, not remembered:** from step 2 on, a test fails when a type with
  `#[derive(TS)]` has no golden case.

## 7. Rollout: one commit (or slice) each, `npm run check` green at every step

| Step | What | Risk | Wire change? |
|---|---|---|---|
| **0a. Prep** | One shared `AudioDeviceInfo` in `audio/output.rs`, imported by `wasapi_out`/`cpal_out` (otherwise deriving on Windows only passes locally and fails macOS/Linux CI). `LogEntry` struct for `AppState.log`. | Low | No (a golden test proves the `LogEntry` JSON) |
| **0b. Golden snapshots** | §6, in 3 slices. | None | No |
| **1. Spike + freshness gate** | Add `ts-rs` (+`serde-json-impl`), the root `.cargo/config.toml` and the explicit env. Pin §4.1–4.8 on a handful of types. **Add `check-bindings.mjs` + `npm run gen:bindings` now**, so generated files can never go stale between commits. **Stop and report** if any §4 decision doesn't hold. | Low | No |
| **2. Derive** | `#[derive(TS)] #[ts(export)]` on every type reachable from a command or event, in the same 3 slices. The 3 `json!` events become named structs. **Review gate:** the `src-tauri/` diff contains only derives, `#[ts(...)]` attributes and those 3 structs, and the goldens are unchanged. | Low | No (proven) |
| **3. Drift report** | Compile-time checks for each pair, **in both directions**: `Assignable<Gen, Api>` and `Assignable<Api, Gen>`, not strict `Equal` (that floods with false positives on `interface` vs `type` and `Record` vs mapped types). Every failure is written up here as TS wrong, Rust wrong, or cosmetic. Phantom types are listed, not asserted. **Stop and ask** before fixing anything that changes Rust output. | None | No |
| 4. Fix drift | One commit per item, each with a test. Includes the §4.7 finite-float fixes, the §4.1 `free_bytes` clamp, the `OutputMode`/`"32f Radio"` gap and the move result types. | **Med** | Only for abnormal values or confirmed Rust bugs, called out per commit |
| **5. Type the untyped** (before the swap) | Real structs for the 8 `Value` commands where the shape is ours (`search_loops`, `get_stem_job`, …), so the 9 phantom TS types get Rust twins. What is proxied as-is from `music-core` stays `JsonValue`, and the call site narrows it. Each gets a golden. | Low–Med | No |
| 6. Swap | `api.ts` re-exports the generated types and deletes the duplicates (about −600 lines). | Low | No |
| 7. Contract | `src/commands.ts`, typed `Backend.call`, `emit_event` + `Channel`, `check-ipc-contract.mjs` + mutation tests. | Low | No |
| 8. Preview backend | §5.4: typed handler table, the 5 missing stubs, shape fixes, string rejections. | Low (test code) | n/a |

No step changes the move, tagger or playback-engine *logic*. They only gain derives, named event
structs, finite checks (step 4, each asked about first) and `emit_event`.

## 8. What done looks like

- Every IPC payload type in TS is generated. `api.ts` keeps only the `Backend` seam, the `api`
  façade and UI-only types.
- `npm run check` fails on any of these, on all three CI OSes:
  - stale bindings
  - an unregistered, mistyped or extra command
  - changed arg names
  - an unknown event channel or payload
  - a raw `.emit("`
  - a payload shape change not reflected in the goldens
- The JSON on the wire is unchanged except for the itemised step-4 fixes.
- `previewBackend.ts` is fully typed against `Commands`.
- The sandbox checklist (smoke plan, layer C) passes on Windows, with the radio tested both
  online and offline.

## 9. Effort

About 2–3 focused sessions. The revised plan adds prep, input goldens, the event contract and
preview typing. Steps 0–2 are mechanical; steps 3–5 need judgement, with roughly 20–40 drift
items expected (Gemini found ~30 in five types). Start on a fresh branch from master after
v0.5.7 merges.

## 10. Changes in revision 2 (red-team findings)

| Finding | Verified | Change |
|---|---|---|
| P0: `src-tauri/.cargo` ignored from the repo root | Yes (no `.cargo` exists yet; Cargo resolves config from cwd) | §4.1: root config + explicit env + a pinned test that fails on `bigint` |
| P0: input optionals export as required | Yes (`RadioParams` `#[serde(default)]`, `RadioDeckAction` `Deserialize`-only, `api.ts` `Partial<RadioParams>`) | §4.2: output/input split, `#[ts(optional = nullable)]`, a contract refinement for partial `RadioParams` |
| P1: 8th `Value` command, 9 phantom types, `Value` fields | Yes (`search_loops` → `R<Value>`; all 9 interfaces present; `log: Vec<Value>`) | §1 counts; §4.10; step 0a `LogEntry`; **step 5 (type the untyped) now comes before the swap** |
| P1: `AudioDeviceInfo` per-OS twins | Yes (`wasapi_out.rs` + `cpal_out.rs`) | Step 0a unifies it first |
| P1: preview backend not actually type-checked | Yes (`Record<string,…>` + `as T`, 6× `throw new Error`, 5 missing stubs, numeric `track_id`) | §5.4 + step 8 |
| P1: non-finite floats | Yes (`SetPitch` clamps a possible `NaN`; JSON can't carry `NaN` in, so the sources are internal and stored data) | §4.7, fixed at the source in step 4 |
| Q2: `HashMap` order, both branches, dual producers | Accepted | §6 |
| Q5: contract-checker blind spots | Accepted (2 modules, bare returns, path types, interleaved attributes, extractor variants, refinements) | §5.3 |
| Q1: events unchecked | Accepted | §5.2 `EventMap` check + `emit_event` |
| Q7: ordering and size | Accepted | Freshness gate moved to step 1; slices; two-way assignability; separate preview step |
| P2: `ValuesRepr` isn't IPC | Yes | §4.4 rewritten; journals never exported |
| Minor: 3 `json!` events, not 4 | Yes | Fixed |

## 11. Drift found while writing the goldens (input for step 3/4)

| # | Found in | Drift | Effect today |
|---|---|---|---|
| D1 | slice 2, `music_core_radio_arc_item` golden | `music-core` `_make_item` sends `artist`, `album`, `lufs_integrated` via `row.get(...)`, so they can be `null`. Rust `RadioArcItem` has them as `String`/`f32`. | One such item makes `plan_arc_with_fallback` drop the **whole** core arc (`.ok()`), and the radio silently uses the Rust planner. Fix: make them `Option`/defaulted in Rust (or non-null in core), and log when a core arc is rejected. |
| D2 | slice 2, `radio_deck_action` golden | `deck` is a `String`; `"C"` is accepted. | Depends on the engine's handling; to check in step 3 (§4.8). |
| D3 | slice 2, `radio_params` golden | `f32` fields widen on the wire (`0.7` → `0.699999988079071`). | Cosmetic; the UI must not compare these for equality with literals. |
| D4 | slice 3, `move_preview_result` golden | `free_bytes: Option<u64>` can be `u64::MAX` on quota-less mounts and goes out as `18446744073709551615`. | JS rounds it to `18446744073709552000`; free-space display/warnings on such mounts are meaningless. Clamp to 2^53−1 (§4.1). |

## 12. What the step-1 spike settled (ts-rs 12.0.1, read from its source)

| Question | Answer | Consequence |
|---|---|---|
| Where does the bigint setting live? (§4.1 P0) | ts-rs 12 takes a **runtime** `Config`; `TS_RS_*` env vars are read only by the tests that `#[ts(export)]` generates (`Config::from_env`). | No `.cargo/config.toml` and no env var. `src-tauri/src/ipc_bindings.rs` builds `Config::new().with_large_int("number")` in code, and **no type uses `#[ts(export)]`** (it would write `bigint` files into `./bindings` on every `cargo test`). The P0 risk is gone rather than mitigated. |
| `usize`? | Always `number`. | Nothing to configure. |
| Input optionals (§4.2) | `#[ts(optional = nullable)]` → `field?: T \| null`. Output `Option` → `T \| null`. `skip_serializing_if` + `default` → `field?: T`. | As planned; pinned. |
| Tagged enums (§4.3) | Discriminated unions with the serde spellings (`"op": "permanent_sort"`). | As planned; pinned. |
| `flatten` (§4.5) | **Inlines** the flattened fields (one flat object, no intersection). | Simpler than planned; pinned. |
| Maps (§4.6) | `HashMap<String, usize>` → `{ [key in string]: number }`; `BTreeMap<TagField, String>` → `{ [key in TagField]?: string }`. | As planned; pinned. |
| `#[ts(type = "…")]` (§4.8) | Works; emits the literal TS. | Pinned on a probe type; real uses wait for step 3. |
| Freshness | `bindings_are_fresh` (in `cargo test`, so in `npm run check`) exports to a temp dir and reports missing, stale and changed files. `npm run gen:bindings` regenerates. | Mutation-tested: a Rust rename, a stray file and a deleted file each fail it. Replaces the planned `check-bindings.mjs`. |
| Do generated files compile? | Yes, under the repo's `tsc` settings (`moduleResolution: bundler`); they use extensionless `import type`. | Committed in `src/bindings/`; not imported by app code until step 6. |

## 13. Step 2 results

- 74 generated binding files (`src/bindings/`, incl. `serde_json/JsonValue.ts`), in four
  slice commits (`ecc243d`, `da2a305`, `c8b9683`, `dbb5e5c`).
- **Review gate held in every slice:** outside `ipc_bindings.rs` / `ipc_golden.rs`, each diff was
  derive lists only, plus the three named playback event structs (slice 2) and these input
  attributes:
  - `#[ts(optional = nullable)]` on `ApprovedMovePair.expected_size_bytes` and all three
    `InspectTrackInput` fields (plus the step-1 ones)
  - `#[ts(as = "Option<bool>", optional)]` on `ApprovedMovePair.is_companion`: ts-rs allows
    `optional` only on `Option`, so a serde-defaulted `bool` input is exported as an optional
    `Option<bool>`
- **The wire is unchanged:** all 38 golden tests pass untouched after every slice, including
  after the `json!` → struct conversion of the playback events.
- **Coverage gates now in `npm run check`:**
  - `bindings_are_fresh` (step 1)
  - `every_binding_has_a_golden`: every generated type has a golden, or is listed in
    `ipc_golden::NESTED_COVERAGE` with the parent golden that serialises it (mutation-tested)
  - a one-off scan found no command argument/return type or emitted struct without a binding.
    Step 7's contract checker makes this permanent.
- Not yet decided (step 3): string fields the TS narrows (`mode`, `deck`, `active_deck`,
  `status`, `phase`, …) are exported as plain `string` for now.

## 14. Step 3: drift report

`node scripts/ipc-drift-report.mjs` (add `--json` for machine output) compares the generated types with
`src/api.ts` using the TypeScript checker. It runs on demand and is not part of `npm run check`.
It checks two things:

- every same-named pair (plus two renames: `FieldChange`~`TagFieldChange` and
  `AudioPositionEvent`~`PositionEvent`)
- every `backend.call<T>("cmd")` site against that command's Rust return type

Each comparison runs **in both directions**, field by field and, for tagged unions, variant by
variant. Before the run, a planted phantom field and a planted `never` field were both reported.

**Result: 70 type pairs and 96 call sites give 67 findings. None of them is a dangerous kind.**
The dangerous kinds would be:
- an output field that Rust may omit or send as `null`, but that TS treats as always present
- an input the UI may send that Rust rejects
- a tagged-union variant missing on either side

`Track`, the largest type, matches exactly. Every Rust command has an `api.ts` call site.

### 14.1 Classification

| Class | Count | Items | Verdict |
|---|---|---|---|
| **A. TS narrows a Rust `String`** | 12 | `EngineStatus.mode`, `TrackStartedEvent.outputMode` (`OutputMode`); `MovePreviewItem.status`; `ScanProgress.phase`; `ReleaseCandidate/ReleaseDetail.source`; `AiReadiness.accelerator`; `RadioStatePayload.active_deck`; `RadioDeckAction.deck` in 4 variants | **TS is right; the Rust type is loose.** I checked every producer: each emits only the values in the TS union. Fix the *binding* with `#[ts(type = "…")]`, which leaves the wire unchanged. |
| **B. TS marks an always-sent output field optional** | 35 | `AppConfig` ×8, the `execute_move_to_library` call site ×5, `MovePreviewResult` ×4, `MoveExecuteResult` ×3, `RadioStatePayload.chop_*` ×3, `TrackStartedEvent` ×3, `StagedRouletteItem` ×2, and singles | Cosmetic: TS is more defensive than it needs to be. After the swap the `?? default` fallbacks become dead code but still compile. `AppConfig` is also an *input* (`save_app_config`) and its container-level `#[serde(default)]` makes every field optional there, so the step-7 contract types that argument as `Partial<AppConfig>`, the same pattern as `RadioParams`. |
| **C. An input Rust accepts more loosely than TS sends** | 4 | `ApprovedMovePair.is_companion` / `expected_size_bytes` (omittable), `Append.skip_existing` and `TriggerChop.beats` (`null` accepted) | Benign: TS sends a subset of what Rust accepts. |
| **D. Phantom fields** | 2 | `MoveExecuteResult.moved_tracks`, `.relinked_playlist_entries` | TS is wrong in a harmless way. `api.ts` uses one type for both `execute_move_to_library` (Rust: `MoveExecuteResponse`, which has these fields through `flatten`) and `undo_move_to_library` (Rust: `MoveExecuteResult`, which doesn't). The UI reads them only after execute (`SettingsDialog.ts:1416`). Fixed by the step-6 swap: execute returns `MoveExecuteResponse`. |
| **E. Untyped JSON** | 14 | 8 `Value` commands, plus `Diagnostics.anomalies/taste_gaps/catalog/telemetry`, `CoreStatus.last_sync` and `RoulettePackSummary.provenance` | Step 5. The phantom TS types behind them number **11** (the plan said 9): `LoopSearchItem`, `StemJobResponse`, `CoreHealth`, `CoreEnrichTriggerResponse`, `CoreSyncStatus`, `CoreEnrichStatus`, `RadioCrates`, `RadioCrate`, `RadioCrateType`, `RoulettePackLane`, `RouletteLaneName`. |

`Backend`, `EventMap`, `Unlisten`, `Stars` and `OutputMode` exist only in TS and are not IPC types. In the
other direction, `LogEntry`, `MatchedTrack` and `MoveExecuteResponse` were generated but have no
hand-written twin, because TS inlines them or (for `MoveExecuteResponse`) uses the wrong type (D above).

### 14.2 Corrections to earlier assumptions

- **The "`OutputMode` / `"32f Radio"` gap" (§7, step 4) is not real.** `Engine::mode_label` returns only
  `Shared`, `Bit-Perfect`, `DSP Pitch` and `32f DJ`, which are exactly the TS union. Nothing produces
  `"32f Radio"`. `commands/events.rs` compares against it in a dead branch, and the
  `audio_track_started_event` golden uses it only as a sample string.
- **D2 is confirmed and benign.** Every deck action treats anything other than `"B"` as deck A, so
  `"C"` controls A. The UI only ever sends `"A"`/`"B"`.
- §4.2 expected step 3 to find wrong TS `?:` marks. It found 35, all in the harmless direction (class B).
- D1, D3, D4 and the non-finite floats concern *values*, so a type comparison can't see them. They
  stay on the step-4 list unchanged.

### 14.3 Step 4 items that do not change the wire (can go ahead)

1. `#[ts(type = "…")]` for the 12 class-A fields, so the bindings carry the unions. A Rust test
   checks each producer's possible values against the same list. Shared definitions: `OutputMode`,
   `MoveStatus`, `ScanPhase`, `TagSource`, `Accelerator`, `DeckId`.
2. Delete the dead `"32f Radio"` comparison in `commands/events.rs`, and switch the golden's sample
   to `"32f DJ"`.

### 14.4 Step 4 items that **change the wire or the accepted input (need approval, one commit each)**

| # | Change | What changes on the wire |
|---|---|---|
| W1 (D1) | `RadioArcItem.artist`, `album` → `Option<String>`, `lufs_integrated` → `Option<f32>` (or defaulted). Log when a core arc is rejected. | Core arcs with nulls stop being silently dropped. `RadioStatePayload.queue[].artist/album` can then be `null`. |
| W2 (D2) | Reject a `deck` other than `"A"`/`"B"` (a `DeckId` enum). | `"C"` becomes an error instead of meaning A. No change for the real UI. |
| W3 (D4) | Clamp `free_bytes` to 2^53−1. | Only on quota-less mounts. |
| W4 (§4.7) | Finite checks at the `NaN` sources (pitch/crossfader commands, taste accumulation, `atlas_uv`, `rg_track_peak`, `RadioArcItem` floats). | Only for abnormal values (`null` → a clamped or default number). |

D3 (`f32` widening) stays as a documented caveat, with no fix.

## 15. Step 4 results (all approved items done)

One commit each, all with `npm run check` green (145 Rust tests). Drift report: 67 → **55** findings.
What remains is class B (harmless over-defensive TS optionals), C (lenient inputs), D (fixed by
the step-6 swap) and E (step 5).

| Item | Commit | Wire change (pinned by goldens) |
|---|---|---|
| S1: 7 string fields narrowed with `#[ts(type)]` + `narrowed_strings_match_their_producers` | `5b96d2d` | None. The test scans the non-test Rust producers. Five planted out-of-set values were all caught. |
| S2: dead `"32f Radio"` branch removed | `1fbbd32` | None |
| W1 (D1): core arc items accept `null` artist/album/loudness (→ `""` / `-14.0`); `parse_core_arc`; the fallback is now logged | `33fcd7f` | Input only: the three `nullable_*` cases parse. The output shape is unchanged. |
| W2 (D2): `DeckId` enum for the 5 deck actions and `active_deck`; `api.ts` `toggle_hold` narrowed | `5604a88` | `"C"` is rejected. **Also found:** before the radio first runs, `radio_status` sent `active_deck: ""`; it now sends `"A"`. |
| W3 (D4): `free_bytes` clamped to `Number.MAX_SAFE_INTEGER` on the wire | `8551296` | `u64::MAX` → `9007199254740991` |
| W4 (§4.7): finite guards | `b0c193e` | Only for abnormal values. |

**W4, guard by guard:**
- `RadioParams::sanitized` at `radio_start` / `radio_update_params`
- engine pitch, radio pitch and crossfader keep their current value
- core arc `pitch_pct` / `lufs_integrated`
- `v_f64` (every catalog float), `rg_track_peak`, `atlas_uv`
- taste priors, ratings and completion sums

There is one test per source in `ipc_golden::non_finite_floats`; reverting any guard fails its
test. The engine pitch/crossfader guards have no engine-level test, only the shared `finite_or`.

Side changes:
- `ts-rs` gains the `no-serde-warnings` feature, because it warned on `deserialize_with` /
  `serialize_with`, which don't affect the generated types.
- `v_i64` (built on `v_f64`) now reads a non-finite stored number as absent instead of
  saturating it.

## 16. Step 5 results

I read each of the 8 `Value` commands against its producer, rather than assuming the shape was ours.

| Command | Producer | Decision |
|---|---|---|
| `list_radio_crates` | Rust catalog fallback **and** the `music-core` proxy | **Typed** (`4bb736b`): `RadioCrates` / `RadioCrate` / `RadioCohortCrate`. music-core's extra fields pass through a `#[ts(skip)]` flatten map, so both wire shapes stay identical. A music-core response that doesn't parse is now logged and falls back to the catalog. Goldens: `radio_crates` (fallback) and `music_core_radio_crates` (shaped like `radio.py`; must round-trip unchanged). |
| `core_health`, `core_sync`, `core_enrich_delta`, `request_stems`, `get_stem_job`, `search_loops` | Pure proxies of `music-core` | **Stay `JsonValue`.** Rust never reads these shapes, so a Rust struct would only add a second copy that can drift. |
| `list_scenes` | `SELECT * FROM scenes` (columns come from music-core's schema) | **Stays `JsonValue`.** **Not called anywhere in the UI** (`api.listScenes` has no callers). It's a candidate to cut, which would be a separate change. |

The hand-written TS types for the six proxies were checked against the `music-core` source
(`server/routes_v1.py`, `server/app.py`, `server/loops.py`):
- `CoreHealth`, `CoreSyncStatus` and `CoreEnrichStatus` match.
- `CoreEnrichTriggerResponse` matches.
- `StemJobResponse` matches, including the 4 statuses.
- `LoopSearchItem` and the `{status, count, loops}` envelope match.

**No drift found.** In step 6 these stay in `api.ts` as the music-core contract types, and the
6 call sites keep their `call<T>` narrowing.

Out of scope here, and left untyped on purpose:
- `Diagnostics.anomalies/taste_gaps/catalog/telemetry`: free-form diagnostic key/value data that the
  UI only displays.
- `CoreStatus.last_sync`: music-core's sync status, passed through.
- `RoulettePackSummary.provenance`: read from a pack's JSON file, which ableton-sample-roulette
  writes. `RoulettePackLane` / `RouletteLaneName` stay TS-side narrowings.

Drift report: 55 → **54**. The remaining untyped findings are exactly the decisions above.

## 17. Step 6 results (`f4f7787`)

- **`api.ts` imports 73 generated types** and is down from 1118 lines to about 510.
- **Still hand-written, on purpose:**
  - **TS-only helpers:** `Stars`, `EventMap`, `Backend`, `Unlisten`, `RadioCrateType`,
    `RouletteLaneName`, `RoulettePackLane`.
  - **`OutputMode`** is now `EngineStatus["mode"]`.
  - **The music-core contract types** (§16).
  - **`Diagnostics` and `RoulettePackSummary`:** generated, but with their pass-through
    `JsonValue` fields narrowed via `Omit<…> & {…}`.
- **`tsc` fallout,** none of it a runtime bug in the real app:
  - `execute_move_to_library` is now typed as `MoveExecuteResponse` (step-3 finding D).
  - `saveAppConfig(Partial<AppConfig>)` matches Rust's container `#[serde(default)]` (§14.1 B).
  - `RadioView` accepts `unheard_count: null`.
  - `previewBackend` gained the fields Rust always sends.
  - `ResolvedShellOpen` became its own binding.
- **Proof the gate works:** renaming one Rust field and regenerating gives 25 `tsc` errors in
  the UI. Forgetting to regenerate fails `bindings_are_fresh`.
- **Smoke test:** the preview app loads Library, Auto DJ, Sample Jar and Settings with no console
  errors, and `vite build` succeeds. The real Tauri app was not run: this step changes no runtime
  code outside `previewBackend`.
- **Drift report:** now follows re-exports and `Omit`/`&` types. 12 findings remain, all the
  deliberate untyped-JSON decisions in §16.

## 18. Step 7 results

- **`src/commands.ts`** holds `Commands` (all 96 commands: camelCase args and return type) and
  `EventMap` (all 19 channels). `api.ts` re-exports both.
- **Typed calls.** The signature is `Backend.call<K extends keyof Commands>(cmd: K, ...args: CallArgs<K>)`.
  - `args` may be left out only when every key is optional.
  - All 96 hand-written `call<T>` generics are gone: the return type now comes from `Commands`.
  - `tsc` passed with no call-site changes, so every existing call already matched Rust.
- **Events (`src-tauri/src/ipc_events.rs`).** One typed `Channel<T>` constant per channel. All 32
  emit sites now go through `app.emit_event(CHANNEL, &payload)`, so rustc checks each payload.
  - This is a trait method (`EmitEvent`) rather than the free function in §5.2, because the
    sites emit from `AppHandle`, `&AppHandle` and closures alike.
  - No file outside `ipc_events.rs` imports `tauri::Emitter` any more, so a raw `.emit(` won't
    compile without re-adding it, and the checker rejects one anyway.
- **`scripts/check-ipc-contract.mjs`**, in `npm run check` and `npm run build`:
  - It parses every `generate_handler!` entry's signature, wherever its fn lives.
  - It fails closed on `#[tauri::command(...)]` and on duplicate or missing fns.
  - It drops extractor params and maps Rust types to a canonical TS string.
  - It compares that against `commands.ts`, which it reads with the TypeScript compiler API.
  - It checks channels and payloads against `EventMap`, and rejects raw emits.
  - `--draft` prints a `Commands` map derived from Rust, for adding new commands.
- **The refinement table** has 15 entries, and an unused or stale entry fails the check. It
  differs from §5.3 in four ways:
  - `radio_update_params.params` is gone: Rust takes a full `RadioParams` and the UI sends one.
  - `save_app_config.config` (`Partial<AppConfig>`) and `request_stems.body` are added.
  - The 7 music-core/`Value` returns are listed (they were the allowlist).
  - So are 3 event refinements: `media-key`'s three literals, and `core://event` and
    `core://sync` as `unknown`.
- **Mutation-tested, 18 cases, all caught by the gate they target:**
  - Rust side:
    - renamed param
    - dropped, unlisted and renamed commands
    - changed return type
    - two-line raw `.emit(`
    - unlisted channel
    - changed channel payload (both the checker and rustc catch it)
    - `#[tauri::command(rename_all)]`
  - TS side:
    - wrong arg key
    - unknown command name
    - missing required args
    - wrong arg type
    - `Commands` arg type drift
    - optional arg on a required param
    - `EventMap` payload drift (two cases)
- **Drift report** now reads call-site return types from the typed calls. It still shows the same
  12 deliberate findings.
- **Not run:** the real Tauri app. The Rust change only swaps how each emit is spelled, with the
  same channel names and the same serialized payloads (rustc-checked).

## 19. Step 8 results

- **Typed handler table.** `previewBackend.ts` types its table as
  `{ [K in keyof Commands]: (args: Commands[K]["args"]) => Commands[K]["ret"] | Promise<…> }`,
  and `call` has the same signature as `Backend.call`. The `as T` cast is gone; the only cast left
  is narrowing `handlers[cmd]` to the handler for that `K`, which TS can't correlate by itself.
- **The 5 missing handlers** are added:
  - `tagger_release` rejects (release lookups need the network).
  - `tagger_preview` echoes the release with no matched files.
  - The `discogs_token_*` handlers keep an in-memory token: `set` rejects an empty one, and `test` rejects with Rust's own "No Discogs token saved" or a desktop-only message.
- **Shape bugs `tsc` found** (4; `EngineStatus` and `preview_move_to_library` were already completed in step 6):
  - `semantic_search` returned numeric `track_id`s; it now returns real track ids (strings).
  - `save_app_config` echoed the *partial* config back as the whole config. The preview now keeps
    one `AppConfig` that `save` merges into and `get` returns, the way Rust does.
  - `load_cover_atlas` could return `undefined` by its type, though not at runtime.
  - `rate_track` could store `undefined` as a rating; it now clears to `null`.
- **String rejections.** All 6 `throw new Error(...)` became `throw "<message>"`, matching how
  Tauri rejects `R<T>` errors. That includes the unknown-command path.
- **Mutation-tested** (each one gives a `tsc` error): a missing handler, a wrong return type, a
  wrong arg key and an extra command not in `Commands`.
