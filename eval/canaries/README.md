# `eval/canaries/` — Immutable Hard-Negative & Counterfactual Canary Store (`X1`)

Per RFC-001 §2.3 (`X1`), real-world failures (WASAPI XRuns, beat-grid misses on live drummers, bad taste recommendations, or counterfactual CLAP instrument bleed) are promoted here without mutating `eval/manifests/holdout_v1.json` or spending `eval/holdout_access_ledger.jsonl` budget.

## Promote a Hard Negative
```powershell
node eval/harness/promote_canary.mjs `
  --category xrun|beat_grid_miss|taste_miss|clap_bleed `
  --id "2026-12-14_live_jazz_swing_miss" `
  --summary "Beat tracker drifted +42ms on bar 11 rubato fill" `
  --artifact path/to/evidence.json
```

## CLAP Counterfactual Triplets (`eval/canaries/clap_counterfactual/*.json`)
Extract real CLAP embedding triplets from uncontaminated multitracks using `eval/harness/extract_clap_canaries.py`:
```powershell
..\music-core\.venv\Scripts\python.exe eval/harness/extract_clap_canaries.py
```
Each JSON file must include `encoder_checkpoint_id` matching the challenger config's `audio_encoder.checkpoint_id`:
```json
{
  "id": "track01_drums_isolation",
  "instrument": "drums",
  "encoder_checkpoint_id": "laion/larger_clap_music_and_speech",
  "query_vec": [0.01, ...],
  "isolated_vec": [0.02, ...],
  "full_mix_vec": [0.01, ...],
  "ablated_vec": [-0.01, ...]
}
```
The `--eval-canaries` harness verifies `cos(isolated, query) > cos(full_mix, query) > cos(ablated, query)` with `margin >= 0.10`.
