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
Drop real CLAP embedding triplets extracted from uncontaminated multitracks into `eval/canaries/clap_counterfactual/`:
```json
{
  "id": "track01_drums_isolation",
  "instrument": "drums",
  "query_vec": [0.01, ...],
  "isolated_vec": [0.02, ...],
  "full_mix_vec": [0.01, ...],
  "ablated_vec": [-0.01, ...]
}
```
The `--eval-canaries` harness verifies `cos(isolated, query) > cos(full_mix, query) > cos(ablated, query)` with `margin >= 0.10`.
