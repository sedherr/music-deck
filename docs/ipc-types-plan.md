# Plan: generated IPC types (audit #22)

Status: **plan only, nothing implemented yet.** Written 2026-12-11 on `claude/dreamy-morse-9841d4`.
The test plan that goes with it is in [`smoke-test-plan.md`](smoke-test-plan.md).

## 1. The problem, measured

The UI (TypeScript) and the core (Rust) exchange messages over Tauri IPC. Today both sides
describe every message by hand. Nothing checks that the two descriptions agree.

| What crosses the boundary | Count |
|---|---|
| Registered commands (`#[tauri::command]`, all in `generate_handler!`) | **97** (Gemini estimated 74) |
| Rust types with `#[derive(Serialize)]` | 85 |
| Hand-written TS interfaces/types in `src/api.ts` | 87 (file is 1,117 lines) |
| Event channels (`app.emit`) | 18 names, 32 emit sites; 4 payloads are ad-hoc `json!({...})` |
| Commands returning untyped `serde_json::Value` | 7 (`request_stems`, `get_stem_job`, `list_scenes`, `core_sync`, `core_health`, `core_enrich_delta`, `list_radio_crates`) |
| Commands returning raw bytes (`ipc::Response`) | 3 (`load_cover_atlas`, `load_waveform_peaks`, `load_radio_peaks`) |
| 64-bit integer fields (`i64`/`u64`/`usize`) | ~138 |
| Float fields (`f32`/`f64`) | 61 |
| Serde shape attributes | `tag = "op"`, `tag = "action"`, `untagged`, 2× `flatten`, 20× `default` / `skip_serializing_if` |

`api.ts` uses `field?: T` 78 times and `field: T | null` 192 times. Those two are not
interchangeable at runtime (`x === null` is false for a missing field), and today nothing ties
either choice to what Rust actually sends.

## 2. Goal and non-goals

**Goal:** the TS type of every IPC payload is generated from the Rust type. A Rust change that
the UI hasn't caught up with fails `npm run check`, instead of misbehaving at runtime.

**Non-goals for this piece of work:**
- No behaviour change and **no wire change**. The JSON on the wire must stay byte-identical,
  except for drift bugs this work uncovers, and each of those is fixed in its own commit with its
  own test.
- No change to how commands are called (`invoke`), to command names, or to argument names.
- Structured errors (audit #23) stay a separate piece of work. Errors stay `String`.

## 3. Tool choice

| Option | For | Against |
|---|---|---|
| **`ts-rs` 12.x** (recommended) | Stable 12.x line, wide use, honours the serde attributes we use (`rename_all`, `tag`, `untagged`, `flatten`, `default`, `skip_serializing_if`). Types only: it touches nothing at runtime. MSRV 1.88 (we're on 1.100). | Types only. Command names, argument names and which type each command returns are not generated, so §5 adds a check for those. |
| `tauri-specta` + `specta` | Also generates typed command wrappers and events. | Still `2.0.0-rc.*` (rc.30 at the time of writing), and has been on RC releases for a long time. Breaking changes between RCs are normal. The generated wrappers call `invoke` directly, which would bypass our `Backend` seam and with it the browser preview backend. |
| Keep it hand-written, add tests | No new dependency. | Doesn't scale to 97 commands. That's the problem we already have. |

**Recommendation: `ts-rs`, plus a small command-contract check of our own (§5).** Reasons:
- It's the smaller and more stable dependency.
- It keeps the `Backend` seam, which the preview backend and tests rely on.
- It gets about 90% of the value: payload shapes are where drift actually happens.

If `tauri-specta` reaches a stable 2.0 later, moving to it is easy, because the types will
already be generated.

## 4. Decisions to lock down in the spike (step 0)

Each of these gets a Rust test that pins the generated TS text, so a crate upgrade can't
silently change it.

1. **64-bit integers become `number`, not `bigint`.** `ts-rs` defaults to `bigint`, but
   `JSON.parse` never produces a bigint, so that type would be wrong. Set
   `TS_RS_LARGE_INT = "number"` in `src-tauri/.cargo/config.toml` `[env]`. Then audit for any value
   that can exceed 2^53 (hashes, sample counts on very long files, nanosecond timestamps). The
   audit must find either none, or each one gets switched to a string on purpose.
   - Also check how `ts-rs` exports `usize`, which the docs don't say.
2. **`Option<T>` becomes `T | null`.** It becomes `field?: T` only when the field has
   `skip_serializing_if = "Option::is_none"` + `default`. Check that `ts-rs` emits exactly that.
   The 6 skip-if fields are the risky ones.
3. **Tagged enums** (`PlaylistMutationOp` `tag="op"`, the `tag="action"` enum): check that the
   output is a discriminated union whose variant names match `api.ts`.
4. **`#[serde(untagged)] ValuesRepr`** (tagger): check that it becomes `string[] | string` (or
   whatever it really serialises as).
5. **`flatten`** (`MoveExecuteResponse`, the shell-open response): check that the result is an
   intersection type with the right fields.
6. **Maps:**
   - `HashMap<String, usize>` should become `Record<string, number>`.
   - `BTreeMap<TagField, String>` serialises with enum keys, so it should become
     `Partial<Record<TagField, string>>`. Check that the key really serialises as the snake_case
     string.
7. **Floats can arrive as `null`.** `serde_json` writes non-finite floats (`NaN`, `±inf`) as
   `null`, so a TS `number` may get `null`. In the spike, list every float field that can be
   non-finite (spectrum bands, BPM, loudness, ratings, similarity scores) and decide for each:
   either clamp it in Rust, or type it `number | null`.
8. **Output layout:** one file per type under `src/bindings/` (`ts-rs` default), plus a generated
   `src/bindings/index.ts` barrel. `api.ts` re-exports from the barrel, so importers don't change.
9. **Generated files are committed.** Then `tsc` and the browser preview work without cargo, and
   the review diff shows every type change. A freshness check (§6) keeps them in sync.

## 5. Command contract (what `ts-rs` doesn't cover)

A hand-maintained but **checked** map in `src/commands.ts`:

```ts
export interface Commands {
  list_tracks:     { args: {};                                   ret: Track[] };
  mutate_playlist: { args: { id: string; expectedRevision: number; requestId: string; op: PlaylistMutationOp };
                     ret: PlaylistMutationResult };
  load_cover_atlas:{ args: { atlasId: number; mip: 0 | 1 | 2 | null }; ret: ArrayBuffer };
  // ... all 97
}
```

`Backend.call` becomes `call<K extends keyof Commands>(cmd: K, args: Commands[K]["args"]): Promise<Commands[K]["ret"]>`.
That also type-checks the **preview backend**, which today can return shapes the real core never
would.

A new check, `scripts/check-ipc-contract.mjs` (added to `npm run check`), parses the Rust source
and fails when any of these is true:
- A command in `generate_handler!` is missing from `Commands`, or `Commands` lists a command that
  isn't registered.
- A command's parameters, minus `State`/`AppHandle`/`Window`, converted to camelCase (Tauri's
  default), differ from the `args` keys.
- A command's return type `R<T>` / `Result<T, String>` names a type that isn't the `ret` type,
  compared by name after stripping `Vec<>`/`Option<>` (`Vec<T>` ↔ `T[]`, `Option<T>` ↔ `T | null`).
  `Value` returns are allowed only if listed in an explicit allowlist, which this work shrinks.

This is a lexical check, the same kind as `check-invariants.mjs`. It's not a compiler, so it
gets **mutation-tested** the same way: rename a parameter, drop a command, change a return type,
and confirm the check fails each time.

## 6. Keeping bindings fresh

`scripts/check-bindings.mjs` runs in `npm run check`, before `tsc`:
1. Export the bindings into a temp dir (`TS_RS_EXPORT_DIR=<tmp>` with `cargo test export_bindings`).
2. Diff the temp dir against `src/bindings/`, normalising CRLF.
3. Fail on any difference, with the fix command: `npm run gen:bindings`.

## 7. Rollout: one commit each, `npm run check` green at every step

| Step | What | Risk | Wire change? |
|---|---|---|---|
| **0. Golden wire snapshots** (do first) | For every IPC payload type, a Rust test serialises a representative fixture value (including `None`, empty vecs, unicode, enum variants, and `NaN` where possible) and compares the result to a committed `src-tauri/fixtures/ipc-golden/*.json`. Same for the 4 `json!` events. **This is the safety net for everything below.** | None | No |
| 1. Spike | Add `ts-rs` and the large-int setting. Derive `TS` on `Track` and the one type each of: tagged enum, untagged, flatten, map, `skip_serializing_if`. Settle §4.1–4.7 with pinned tests. Stop here and report if anything surprises. | Low | No |
| 2. Derive everywhere | `#[derive(TS)] #[ts(export)]` on every type reachable from a command signature or an emit. Turn the 4 `json!` event payloads into named structs. The golden tests from step 0 prove the JSON is unchanged. | Low | **No** (proven) |
| 3. Drift report | Without swapping anything yet, add compile-time assertions `type _ = Expect<Equal<Gen.Track, Api.Track>>` for every pair. Each failure is real drift. Write each one up in this doc and classify it: TS wrong, Rust wrong, or cosmetic. | None | No |
| 4. Fix drift | One commit per real bug, each with a regression test. Cosmetic differences (`?:` vs `\| null` where the UI already copes with both) get fixed on the TS side. | **Med:** the only step that may change behaviour | Only if Rust was wrong, and called out per commit |
| 5. Swap | `api.ts` re-exports generated types and the hand-written duplicates are deleted. Expect about −600 lines. | Low | No |
| 6. Command contract | `src/commands.ts` + typed `Backend.call` + `check-ipc-contract.mjs` + its mutation tests. | Low | No |
| 7. Untyped returns | Give the 7 `Value` commands real structs where the shape is known. Anything proxied from `music-core` as-is becomes `JsonValue` (`unknown` on the TS side), and the call site validates it. | Low–Med | No (golden test per command) |
| 8. Freshness gate | `check-bindings.mjs` + `npm run gen:bindings`. Document the workflow in the README. | None | No |

Stop-and-ask points:
- After step 1, if any §4 decision can't be made cleanly.
- After step 3, with the drift list, before fixing anything that changes what Rust sends.

No step touches the move, tagger or playback-engine *logic*. They only gain derives and named
event structs.

## 8. What done looks like

- Every IPC payload type in TS is generated. `api.ts` keeps only the `Backend` seam, the `api`
  façade and UI-only types.
- `npm run check` fails on any of these:
  - a stale binding
  - an unregistered or mistyped command
  - changed arg names
  - a payload shape change that the golden snapshots didn't expect
- The JSON on the wire is unchanged. The golden tests prove it, and smoke-test layer B in
  `smoke-test-plan.md` confirms it.
- Each drift bug found has its own commit and test.
- The sandbox smoke checklist (`smoke-test-plan.md` layer C) passes on Windows before merge.

## 9. Effort and order

About 1–2 focused sessions. Steps 0–2 are mechanical. Step 3 is where the judgement is: expect
roughly 10–30 drift items, because `api.ts` has never been checked. Do it after v0.5.7 merges,
on a fresh branch from master.
