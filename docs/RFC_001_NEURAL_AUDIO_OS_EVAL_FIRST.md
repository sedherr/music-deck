# RFC-001: `music-deck` v0.7 / v1.0 — Listener-First Neural Local-First Audio OS & Eval-First 90-Day Plan

- **Status:** Draft — Locked via `/grill-me` (Zero implementation code written)
- **Baseline Branch:** `refactor-on-v060` (`eb3f2da`, `v0.6.1`)
- **Merge Gate:** `eval_lock_v2` (native Rust `[[bin]]` in `src-tauri/Cargo.toml`, parity with `G:\My Drive\Agent-Hub\tools\eval-lock-v2\eval_lock_v2.py`)
- **Hard Invariants Enforced:** `X1`, `M1`, `M2`, `M3`, `M4`, `M5`, `ui-craft` Pillars A–E

---

## 0. Product North Star (Listener-First Curation Workstation)

`music-deck` is built for **music lovers who refuse to offload discovery to a black-box streaming algorithm, but want local algorithmic superpowers to supercharge their own personal curation**.

- **Listener-First Priority:** Dense `foobar2000`-grade library speed (`150,000+` tracks @ locked `120fps`), bit-perfect audiophile playback with clean Windows audio device handoff, and a **transparent local Taste & Curation Engine (`< 5 MB`)** that learns privately from your Smart Crates, ratings, skips, and auditions—always showing *why* a track surfaced with 1-click override.
- **Zero Chrome at Rest:** The default library view preserves v0.6.1's exact `28px` table density. Power-user workstation features (4-stem live separation, 4-bar phrase ticks) remain completely hidden until explicitly invoked (`S` key) and dismiss cleanly on `Esc`.
- **Eval-First Discipline:** No model checkpoint, vector index, DSP graph, or UI paging refactor is eligible to merge without passing a fail-closed `eval_lock_v2` scorecard against a recomputed baseline under an immutable `evaluator_tree_sha`.

---

## 1. Ground-Truth Baseline (`refactor-on-v060` @ `eb3f2da`)

Audited directly against the active `refactor-on-v060` worktree:

| Subsystem | Current State (`v0.6.1`) | Bottleneck / Hazard for `v0.7 / v1.0` |
| :--- | :--- | :--- |
| **IPC & Commands** | 10 split Rust submodules under `src-tauri/src/commands/` + `ts-rs` bindings + `check-ipc-contract.mjs` | `list_tracks` serializes the entire `Vec<Track>` as JSON across IPC; `LibraryView.ts` filters/sorts in JS. Fails 150k-row RAM & `tauri_50k_selection_binary_ipc_burst`. |
| **Catalog Modes** | `CatalogMode::Standalone` (local SQLite) vs `CatalogMode::ExternalCore` (`127.0.0.1:7700` HTTP/WS + `D:\Music_Index`) | Semantic/sonic search only exists via `CoreClient` HTTP; `Standalone` lacks in-process hybrid vector + Smart-Crate execution. |
| **Virtual Table** | `VirtualList.ts`: integer `rowH`, pooled `index % n`, compositor-only `translateY`, single `rAF` | Solid foundation; must stay strictly integer-height (no variable-height inline accordions) and receive Rust-paged window slices. |
| **Audio Engine** | Single COM-bound WASAPI actor (`engine.rs` + `wasapi_out.rs`): `SharedFloat` (40ms) & bit-exact `Exclusive` (`pack_int`) | `fill_src` decodes `symphonia` **on the audio thread**; `write_silence` allocates `Vec<u8>` on the audio thread; `open_exclusive` uses `def_period` (typically 480f) instead of pinned 256f; `set_preview_clip` is blocked in `Exclusive` mode. |
| **Taste Engine** | `src-tauri/src/db/taste.rs`: deterministic artist/label/genre buckets from `telemetry.sqlite` | Metadata-only; no sonic/phrase embedding space, no transition scoring, no provenance/override loop. |
| **Test Suite** | `42` Node tests + `152` Cargo tests + `check-invariants.mjs` + `check-ipc-contract.mjs` | No `eval_lock_v2` scorecard, no uncontaminated MIR holdout, no pinned 256f RT deadline harness. |

---

## 2. Fail-Closed Merge Gate: Wiring `eval_lock_v2` (`X1`, `M1`, `M4`)

We do **not** build a bespoke scorecard validator. Because `src-tauri/Cargo.toml` already depends on `blake3 = "1"`, `serde`, and `serde_json`, we wire `G:\My Drive\Agent-Hub\tools\eval-lock-v2\src\bin\eval_lock_v2.rs` directly as a native `[[bin]]` target with **zero new crate dependencies**:

```toml
[[bin]]
name = "eval_lock_v2"
path = "src/bin/eval_lock_v2.rs"
```

### 2.1 Locked Artifacts & Workflow
- `eval/thresholds.music-deck.json` — copied from `eval-lock-v2/examples/thresholds.music-deck.json` and hashed into `thresholds_blake3`.
- `eval/holdout_access_ledger.jsonl` — append-only BLAKE3 hash-chained holdout read log (`max_reads_budget = 15` per holdout tier; permanent `tier_retired = true` upon exhaustion).
- `eval/challenger_commits.jsonl` — append-only pre-evaluation challenger config commitment log.
- **CI Merge Gate Command (fail-closed exit `0` only; `2` = policy/metric fail, `3` = tamper/integrity fail):**
  ```powershell
  cargo run --manifest-path src-tauri/Cargo.toml --bin eval_lock_v2 -- verify-scorecard `
    --scorecard eval/runs/<run_id>_scorecard.json `
    --baseline-scorecard eval/runs/<baseline_id>_scorecard.json `
    --evaluator-path eval/harness `
    --thresholds-path eval/thresholds.music-deck.json `
    --manifest-path eval/manifests/holdout_v1.json `
    --ledger eval/holdout_access_ledger.jsonl `
    --challenger-config eval/configs/<challenger>.json `
    --commits-ledger eval/challenger_commits.jsonl `
    --require-clean-git
  ```
- Any edit to `eval/harness/`, `eval/thresholds.music-deck.json`, or `eval/manifests/` mutates `evaluator_tree_sha` / `thresholds_blake3` / `dataset_manifest_blake3`, automatically invalidating cached baselines and forcing a fresh baseline recomputation under the identical evaluator digest.

### 2.2 Locked Metrics, Guardrails & Canaries (`thresholds.music-deck.json`)
- **Primary Metrics (must beat recomputed baseline by `min_delta` AND clear `hard_floor`):**
  1. `pooled_producer_ndcg_at_10`: higher, `min_delta = 0.015`, `hard_floor = 0.75`
  2. `human_harmonic_phase_precision_at_10`: higher, `min_delta = 0.015`, `hard_floor = 0.85`
  3. `shipped_streaming_4stem_min_sisdr_db`: higher, `min_delta = 0.25`, `hard_floor = 6.5`
- **Required Guardrails (all 7 must pass):**
  1. `clustered_exact_recall_at_50_gte_0_90`
  2. `hybrid_query_150k_p99_under_15ms`
  3. `pinned_256f_48khz_rt_deadline_misses_zero`
  4. `keypress_to_pcm_audition_p99_under_25ms`
  5. `ui_150k_scroll_commit_p99_under_8_33ms`
  6. `hot_ram_rss_under_1200mb`
  7. `unity_bypass_sha256_bit_exact`
- **Required Canaries (all 4 must pass):**
  1. `clap_counterfactual_instrument_isolation`
  2. `tauri_50k_selection_binary_ipc_burst`
  3. `fader_deflection_0_to_minus0_1db_click_and_comb`
  4. `unquantized_live_drummer_16bar_phase_track`

### 2.3 Zero-Contamination Holdout & Non-Circular Grading (`M1`, `M4`)
- **Pretraining Provenance Audit (`M1`):** Every candidate checkpoint (stem separator, beat/downbeat tracker, key detector, CLAP/MERT audio encoder) must log its pretraining datasets in `challenger_config`. `MUSDB18-HQ` (full-set MDX'21 training), `Harmonix`, `GiantSteps`, and `FMA`/`MusicCaps` are **demoted strictly to regression smoke tests**—never merge gates.
- **Sealed Holdout Tier (`holdout_v1`, `max_reads_budget = 15`):**
  - Verified uncontaminated `MoisesDB` held-out split + **15 private post-cutoff DAW-rendered multitracks** with exact ground-truth dry/wet stems (`V, D, B, Other`), MIDI beat-grids, micro-timing swing offsets, and human-verified key maps.
  - **One-Click Hard-Negative Promotion (`X1`):** Real-world XRuns, beat-grid misses, or bad taste picks promote into an immutable `eval/canaries/` directory without ever mutating `holdout_v1`.
- **Non-Circular Grading (`M4`):**
  - Harmonic/Phase `Precision@10` is graded **exclusively** against human/DAW ground truth—never against `music-deck`'s own BPM/key/downbeat estimators.
  - The **250-query Listener/Producer Curation Suite** (200 internal + 50 sealed externally authored queries) uses **pooled multi-system relevance judgments** treating unjudged tracks as unknown (`bpref` / condensed `nDCG@10`), defeating unjudged-document bias.

---

## 3. Exact Multi-Vector Byte Budget & Hybrid Query Planner (`M2`)

### 3.1 Exact Byte Arithmetic (`150,000` Tracks)
Uncompressed `512d` vectors cannot fit in RAM (`19.97 GB` fp32; `4.99 GB` int8 at 65 vecs/track). We lock a **Two-Tier Hot RAM + Cold NVMe Sidecar** with **Phrase-Loop Deduplication**:

1. **Phrase-Loop Deduplication at Index Time:** Merge repeated 4/8-bar loops per track with cosine similarity `>= 0.96`, capping indexed vectors at **`<= 24` unique phrase-stem vectors/track** (`<= 3.6M` vectors across `150,000` tracks).
2. **Hot Resident RAM (`< 1,200 MB` RSS ceiling):**
   - `RaBitQ` / `PQ64` compact codes: `64 B/vec × 24 vecs/track = 1.536 KB/track` → **`230.4 MB`** for `150k` tracks.
   - Track metadata + Roaring bitmaps + SQLite page cache: `~160 MB`.
   - Audio decode/stem `rtrb` rings + 250 ms phrase-onset cache: `~90 MB`.
   - Tauri + WebView2 runtime overhead: `~280–350 MB`.
   - **Projected Total Hot RSS:** **`~760–830 MB`** (`~370–440 MB` safety margin under `1,200 MB`).
3. **Cold NVMe Sidecar (`< 0.1%` of a 3 TB lossless library):**
   - `256d float16` (`512 B/vec`) × `24 vecs/track` = `12.288 KB/track` → **`1.84 GB` on disk** (memory-mapped / `pread` random access).
   - Top-200 asymmetric rescoring via batched `pread` completes in **`< 0.5 ms`** on NVMe.

### 3.2 Hybrid Smart-Crate + Vector Query Planner
- **Execution Path:**
  1. Compile Smart-Crate predicates (`BPM`, `Camelot Key`, `Unplayed`, `Rating`, `Genre/Label`, `Date`) into an exact `RoaringBitmap` over dense `u32` track IDs (`< 1 ms`).
  2. **Selectivity Branch:**
     - If bitmap cardinality `< 3,000` tracks (`< 2%` of 150k): run **exact SIMD scan** over the masked subset (100% exact recall, `< 2 ms`).
     - Otherwise: run **bitmap-masked IVF + `RaBitQ`/`PQ64` scan** → top-200 candidates → Cold NVMe `256d fp16` exact asymmetric rescore.
- **Mode Parity:** Runs **in-process in Rust** for `CatalogMode::Standalone`, and reads the identical sidecar binary format when `CatalogMode::ExternalCore` is active (falling back gracefully if `127.0.0.1:7700` is offline).
- **Mandatory Gate (`M2`):** `Recall@50 >= 0.90` against exact `float32` brute-force search on **real clustered audio embeddings** (never uniform random vectors) + `hybrid_query_150k_p99_under_15ms`.

---

## 4. Listener-First Local Contrastive Taste & Curation Engine (`< 5 MB`)

Elevates `src-tauri/src/db/taste.rs` from static artist/label counters into a **private, steerable local preference & transition model**:

- **Footprint & Privacy:** `< 5 MB` quantized projection + low-rank bilinear transition head stored locally beside `telemetry.sqlite`. Zero cloud calls, zero external telemetry.
- **Activation & Signals:** Activates automatically once `>= 25` behavioral events accumulate (with 1-click `Pause Learning` and `Reset` in the Taste Inspector). Trains incrementally in background idle slices from:
  - Explicit Smart Crate memberships & playlist additions (positive anchors)
  - Track ratings & Omakase post-reveal ratings
  - Full plays vs. early skips (`< 20s` negative signal, never conflated with deliberate phrase auditioning)
  - Kept phrase/stem auditions & beat-grid nudges
- **Listener-First Curation Workflows:**
  1. **Unheard Gems in Your Lane:** Surface `0-play` library tracks matching your active Smart Crate + sonic profile without repeating overplayed favorites.
  2. **Harmonic & Sonic Bridge Finder:** Rank next-track candidates by joint `ΔCamelot` + tempo compatibility + learned transition affinity.
  3. **Transparent Provenance + 1-Click Override (`ui-craft` Pillar E):** Every taste-ranked row in Curation/Similar views carries a compact 1-line reason (`8A match · dry kick · unheard gem`) with instant `+Crate`, `× Not my vibe`, `Reroll`, and `Lock Sound Lane` controls.

---

## 5. Lock-Free RT Audio Engine, OS Device Handoff & 4-Head Streaming Stems (`M3`, `M5`)

### 5.1 Strict RT / Non-RT Thread Separation (`M5`)
- **Audio Callback Thread (Hard Real-Time):** Owns only the WASAPI handle, pre-allocated static zero buffer (fixing `write_silence` heap allocs), lock-free `rtrb` ring consumers, and sample-accurate gain/crossfade/pack math. **Zero `symphonia` I/O, zero `Mutex` locks, zero heap allocations.**
- **Dedicated Worker Threads:**
  - `decode_worker`: runs `symphonia` decoding + 250 ms pre-decoded phrase-onset cache into `rtrb` rings (`keypress_to_pcm_audition_p99_under_25ms`).
  - `stem_worker`: rolling ring-buffer JIT GPU/ONNX 4s-lookahead streaming separator pushing sample-aligned 4-stem float frames.
- **Pinned RT Torture Gate:** Pinned `256` frames @ `48 kHz` (`5.333 ms` period) in WASAPI Exclusive mode, instrumented with monotonic `QueryPerformanceCounter` deadline checks inside the RT loop itself (never trusting OS shared-mode XRun counters). Must record **`0` deadline misses** over a 10-minute torture run under concurrent 150k-row UI scrolling + GPU stem inference.

### 5.2 Graceful OS Audio & Windows Device-Switching Contract
- **Shared Mode (`dac_locked` OFF — default daily listening):** Never claims exclusive hardware control. Other OS apps (browser, calls, games) and Windows Sound Settings device switching work 100% normally alongside stem mixing and phrase auditioning.
- **Exclusive Mode (`dac_locked` ON — audiophile listening):**
  - **Device-Change Handoff:** Subscribe to Windows `IMMNotificationClient::OnDefaultDeviceChanged` / `AUDCLNT_E_DEVICE_INVALIDATED`. When the user switches headphones ↔ speakers in Windows Settings (unless pinned to a specific named DAC), cleanly release the old handle and re-bind to the new default device within `< 150 ms` without hanging Windows audio.
  - **Seamless Bypass → DSP Switch (Decision 1A):** Keep the Exclusive handle open (zero device reopen glitch). At unity (`0.0 dB` all faders, no audition), output is bit-exact `i32` (`unity_bypass_sha256_bit_exact`). When a stem fader deflects or phrase audition fires, crossfade in-place to `f32` DSP → TPDF-dithered `i32` and flip the DAC badge to amber `DSP Active`, auto-returning to green `Bit-Perfect` at unity.

### 5.3 Streaming Stem Quality & Fader-Deflection Boundary (`M3`)
- **Topology:** True **4-head phase-aligned STFT separator** (`V, D, B, Other` reconstructed from the identical COLA analysis frame, exact sample-delay-matched to `Master`)—eliminating the bleed dump and phase-dispersion comb-filtering of raw time-domain `Master - (V+D+B)`.
- **Engagement Boundary (`0.0 dB → -0.1 dB`):** 15 ms Hann crossfade from bit-exact `Master` to the 4-head sum.
- **Gates:**
  - `shipped_streaming_4stem_min_sisdr_db >= 6.5 dB` (minimum across **all 4** outputs `V, D, B, Other`, plus `SIR` bleed rejection, measured on the exact quantized, chunked, 4s-lookahead streaming model shipped in production).
  - `fader_deflection_0_to_minus0_1db_click_and_comb`: step discontinuity `< -80 dBFS` AND frequency-response comb ripple `< 0.25 dB`.

---

## 6. Binary IPC Paging & `ui-craft` 120fps Zero-Bloat Micro-UI (`M5`)

- **Zero-JSON Binary IPC Paging:**
  - Replace full-catalog JSON `list_tracks` with Rust-owned sort/filter projections + paged binary window fetches (`tauri::ipc::Response`).
  - Bulk selection mutations (e.g., 50k tracks to playlist/tagger) transmit packed `u32` dense row IDs (`200 KB` binary vs. multi-MB JSON), passing `tauri_50k_selection_binary_ipc_burst`.
- **`ui-craft` Desktop Precision (Pillars A–E):**
  - **Pillar A:** `VirtualList.ts` locked to integer `28px` rows, `contain: layout paint style`, compositor-only `translateY`, CJK fallback fonts + integer `line-height: 27px`, `<= 2` static HUD blur layers, `ui_150k_scroll_commit_p99_under_8_33ms`.
  - **Pillar B/C:** `tabular-nums` + `ch`-locked slots on timers/BPM/bit-rate; complete `setPointerCapture` + rollback on `pointercancel`/`lostpointercapture` for stem faders & scrubbers; `150ms` hover-intent audition; strict 3-tier key routing (`F9–F11` capture, single-key yield to inputs, LIFO `Escape` stack).
  - **Zero-Bloat Micro-UI:** Default view unchanged; docked `36px` Stem/Phrase strip hidden behind `S`; Taste Inspector hidden behind `T`; 8-point `ui-craft` Pre-Commit Diff Gate required on every UI PR.

---

## 7. Phased 90-Day Eval-Gated Roadmap (Listener-First Priority)

| Phase | Days | Core Deliverables | Hard `eval_lock_v2` Exit Gates |
| :--- | :--- | :--- | :--- |
| **Phase 1: Eval Lock, RT Audio & Instant Scale** | Days 1–30 | Vendor `eval_lock_v2.rs` `[[bin]]` + `thresholds.music-deck.json` + ledgers; seal `holdout_v1` (MoisesDB + 15 DAW multitracks); decouple `symphonia` decode to `rtrb` worker + static silence buffer + Windows `IMMNotificationClient` handoff + QPC deadline counter; Rust-paged binary IPC for 150k table. | `pinned_256f_48khz_rt_deadline_misses_zero`, `unity_bypass_sha256_bit_exact`, `ui_150k_scroll_commit_p99_under_8_33ms`, `tauri_50k_selection_binary_ipc_burst`, `hot_ram_rss_under_1200mb` |
| **Phase 2: Listener-First Taste Engine & Hybrid Curation** | Days 31–60 | Phrase-loop deduplication (`<= 24` vecs/track) + Hot RAM `RaBitQ`/`PQ64` + Cold NVMe `256d fp16` sidecar; Roaring-bitmap Smart-Crate hybrid planner (`Standalone` + `ExternalCore`); `< 5 MB` Local Contrastive Taste & Transition Head; Curation provenance chips + Taste Inspector drawer + 250ms phrase-onset audition cache. | `pooled_producer_ndcg_at_10` (`>= 0.75`, `+0.015`), `human_harmonic_phase_precision_at_10` (`>= 0.85`, `+0.015`), `clustered_exact_recall_at_50_gte_0_90`, `hybrid_query_150k_p99_under_15ms`, `keypress_to_pcm_audition_p99_under_25ms`, `clap_counterfactual_instrument_isolation`, `unquantized_live_drummer_16bar_phase_track` |
| **Phase 3: Live 4-Head Streaming Stems & Workstation Polish** | Days 61–90 | Quantized 4s-lookahead 4-head phase-aligned COLA STFT separator on JIT GPU worker; 15ms Hann bit-exact bypass → TPDF-dithered DSP crossfade + amber `DSP Active` DAC pill; 36px docked `S` Stem/Phrase micro-strip; full 10-min RT+GPU+UI torture pass. | `shipped_streaming_4stem_min_sisdr_db` (`>= 6.5 dB`, `+0.25 dB`), `fader_deflection_0_to_minus0_1db_click_and_comb` (`< -80 dBFS`, `< 0.25 dB`), full `eval_lock_v2` `merge_eligible: true` |

---

## 8. Open Questions / Ready-to-Execute Gate

- All `M1–M5`, `X1`, and `ui-craft` contracts are locked.
- Interactive 3-state UI mockup (`At Rest`, `Curation & Taste Engine`, `36px Stem/Phrase Strip`) delivered for visual sign-off prior to Phase 1 implementation.
- **Zero implementation code** has been modified on `refactor-on-v060`.
