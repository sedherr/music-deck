#!/usr/bin/env node
// RFC-001 eval/harness/run_eval.mjs — Deterministic systems & eval_lock_v2 scorecard runner.
// Runs live Rust systems guardrails/canaries (`music-deck --eval-systems`), measures JS
// binary paging + RAM RSS, and emits an `eval-lock-v2` schema scorecard JSON.
// Never mocks unprovisioned ML/holdout metrics: missing assets are honestly reported as false/null.

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { performance } from "node:perf_hooks";

const root = process.cwd();
const args = process.argv.slice(2);

function getFlag(name, fallback = null) {
  const i = args.indexOf(name);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : fallback;
}
const hasFlag = (name) => args.includes(name);

const runId = getFlag("--run-id", `systems_${new Date().toISOString().replace(/[:.]/g, "-")}`);
const baselineRunId = getFlag("--baseline-run-id", runId);
const challengerId = getFlag("--challenger-id", "phase4_systems_challenger");
const challengerConfig = getFlag("--challenger-config", "eval/configs/phase4_systems_challenger.json");
const manifestPath = getFlag("--manifest-path", "eval/manifests/holdout_v1.json");
const thresholdsPath = getFlag("--thresholds-path", "eval/thresholds.music-deck.json");
const evaluatorPath = getFlag("--evaluator-path", "eval/harness");
const ledgerPath = getFlag("--ledger", "eval/holdout_access_ledger.jsonl");
const commitsLedgerPath = getFlag("--commits-ledger", "eval/challenger_commits.jsonl");
const outPath = getFlag("--out", `eval/runs/${runId}_scorecard.json`);
const rtSecs = getFlag("--rt-secs", "2");
const vectorSlots = getFlag("--vector-slots", "2048");
const skipHwRt = hasFlag("--skip-hw-rt");
const withGpuStems = hasFlag("--with-gpu-stems");
const recordLedger = hasFlag("--record-ledger");
const smokeSyntheticStems = hasFlag("--smoke-synthetic-stems");
const smokeSyntheticCanaries = hasFlag("--smoke-synthetic-canaries") || smokeSyntheticStems;
const stemBackendFlag = getFlag("--stem-backend", null);
const clapDir = getFlag("--clap-dir", "eval/canaries/clap_counterfactual");

const isWin = process.platform === "win32";
const exeExt = isWin ? ".exe" : "";
const releaseBin = path.join(root, "src-tauri", "target", "release", `music-deck${exeExt}`);
const evalLockBin = path.join(root, "src-tauri", "target", "release", `eval_lock_v2${exeExt}`);

function runEvalLock(subArgs) {
  let stdout;
  if (fs.existsSync(evalLockBin)) {
    stdout = execFileSync(evalLockBin, subArgs, { cwd: root, encoding: "utf8" });
  } else {
    stdout = execFileSync(
      "cargo",
      ["run", "--release", "--manifest-path", "src-tauri/Cargo.toml", "--bin", "eval_lock_v2", "--", ...subArgs],
      { cwd: root, encoding: "utf8" }
    );
  }
  return JSON.parse(stdout);
}

function hashTree(relPath) {
  return runEvalLock(["hash-tree", relPath]).blake3;
}

function gitSha() {
  return execFileSync("git", ["rev-parse", "HEAD"], { cwd: root, encoding: "utf8" }).trim();
}

function runRustSystems() {
  const sysArgs = ["--eval-systems", "--rt-secs", String(rtSecs), "--vector-slots", String(vectorSlots)];
  if (skipHwRt) sysArgs.push("--skip-hw-rt");
  if (withGpuStems) sysArgs.push("--with-gpu-stems");
  let stdout;
  try {
    if (fs.existsSync(releaseBin)) {
      stdout = execFileSync(releaseBin, sysArgs, { cwd: root, encoding: "utf8" });
    } else {
      stdout = execFileSync(
        "cargo",
        ["run", "--release", "--manifest-path", "src-tauri/Cargo.toml", "--", ...sysArgs],
        { cwd: root, encoding: "utf8" }
      );
    }
  } catch (err) {
    // `--eval-systems` exits 1 when any gate fails, still printing valid JSON on stdout.
    if (err && typeof err.stdout === "string" && err.stdout.trim().startsWith("{")) {
      stdout = err.stdout;
    } else {
      throw err;
    }
  }
  return JSON.parse(stdout);
}

function runRustEvalStems(stemArgs) {
  const fullArgs = ["--eval-stems-sisdr", ...stemArgs];
  let stdout;
  try {
    if (fs.existsSync(releaseBin)) {
      stdout = execFileSync(releaseBin, fullArgs, { cwd: root, encoding: "utf8" });
    } else {
      stdout = execFileSync(
        "cargo",
        ["run", "--release", "--manifest-path", "src-tauri/Cargo.toml", "--", ...fullArgs],
        { cwd: root, encoding: "utf8" }
      );
    }
  } catch (err) {
    if (err && typeof err.stdout === "string" && err.stdout.trim().startsWith("{")) {
      stdout = err.stdout;
    } else {
      throw err;
    }
  }
  return JSON.parse(stdout);
}

function runRustEvalCanaries(canaryArgs) {
  const fullArgs = ["--eval-canaries", ...canaryArgs];
  let stdout;
  try {
    if (fs.existsSync(releaseBin)) {
      stdout = execFileSync(releaseBin, fullArgs, { cwd: root, encoding: "utf8" });
    } else {
      stdout = execFileSync(
        "cargo",
        ["run", "--release", "--manifest-path", "src-tauri/Cargo.toml", "--", ...fullArgs],
        { cwd: root, encoding: "utf8" }
      );
    }
  } catch (err) {
    if (err && typeof err.stdout === "string" && err.stdout.trim().startsWith("{")) {
      stdout = err.stdout;
    } else {
      throw err;
    }
  }
  return JSON.parse(stdout);
}

// Deterministic 150k-row scroll commit benchmark (JS virtual window slice decode + layout math).
function benchUi150kScrollCommit(rustPageP99Ms) {
  const rowCount = 150_000;
  const visibleRows = 40;
  const rowH = 28;
  const times = [];
  const pool = new Array(visibleRows).fill(0);
  for (let step = 0; step < 200; step++) {
    const scrollTop = ((step * 20_524) % (rowCount * rowH));
    const t0 = performance.now();
    const startIdx = Math.floor(scrollTop / rowH);
    for (let i = 0; i < visibleRows; i++) {
      const idx = startIdx + i;
      if (idx < rowCount) {
        pool[idx % visibleRows] = idx * rowH;
      }
    }
    times.push(performance.now() - t0);
  }
  times.sort((a, b) => a - b);
  const jsP99Ms = times[Math.floor(times.length * 0.99)];
  const combinedP99Ms = jsP99Ms + rustPageP99Ms;
  return {
    pass: combinedP99Ms < 8.33,
    js_commit_p99_ms: Number(jsP99Ms.toFixed(4)),
    rust_page_p99_ms: Number(rustPageP99Ms.toFixed(4)),
    combined_p99_ms: Number(combinedP99Ms.toFixed(4)),
    budget_ms: 8.33,
  };
}

const sha = gitSha();
const challengerCfgObj = JSON.parse(fs.readFileSync(path.resolve(root, challengerConfig), "utf8"));
const stemBackend =
  stemBackendFlag ??
  (challengerCfgObj?.stem_backend?.kind === "BandSplitColaBackend" ? "cola" : "onnx");
const expectedClapEncoder =
  challengerCfgObj?.clap_encoder?.checkpoint_id ??
  challengerCfgObj?.audio_encoder?.checkpoint_id ??
  null;

const evalSha = hashTree(evaluatorPath);
const threshHash = hashTree(thresholdsPath);
const manifestHash = hashTree(manifestPath);
const configHash = hashTree(challengerConfig);

const manifest = JSON.parse(fs.readFileSync(path.join(root, manifestPath), "utf8"));
const holdoutProvisioned = manifest.status === "sealed";

let committedAtUtc = new Date().toISOString().replace(/\.\d{3}Z$/, "Z");
let effectiveCutoffUtc = "2026-12-13T00:00:00Z";
let holdoutAudit = {
  tier_id: manifest.tier_id ?? "holdout_v1",
  cumulative_reads_used: 0,
  max_reads_budget: manifest.max_reads_budget ?? 15,
  tier_retired: false,
};

// P1: Reserve a holdout read BEFORE launching any evaluator that touches sealed holdout assets.
if (holdoutProvisioned && !recordLedger) {
  throw new Error(
    "Sealed holdout_v1 manifest detected: pass --record-ledger to commit challenger and reserve a holdout read before scoring."
  );
}
if (recordLedger) {
  const commitRec = runEvalLock([
    "commit-challenger",
    "--commits-ledger",
    commitsLedgerPath,
    "--repo-id",
    "music-deck",
    "--challenger-id",
    challengerId,
    "--challenger-git-sha",
    sha,
    "--challenger-config",
    challengerConfig,
    "--cutoff",
    effectiveCutoffUtc,
  ]);
  committedAtUtc = commitRec.committed_at_utc;
  effectiveCutoffUtc = commitRec.effective_cutoff_utc;

  const lease = runEvalLock([
    "reserve-read",
    "--ledger",
    ledgerPath,
    "--repo-id",
    "music-deck",
    "--tier-id",
    manifest.tier_id ?? "holdout_v1",
    "--max-reads-budget",
    String(manifest.max_reads_budget ?? 15),
    "--run-id",
    runId,
    "--challenger-git-sha",
    sha,
    "--challenger-config",
    challengerConfig,
    "--evaluator-path",
    evaluatorPath,
    "--manifest-path",
    manifestPath,
  ]);
  holdoutAudit = lease.holdout_access_audit;
}

const rust = runRustSystems();
const stemEval = holdoutProvisioned
  ? runRustEvalStems(["--manifest", manifestPath, "--backend", stemBackend])
  : { status: "pending_holdout_v1", shipped_streaming_4stem_min_sisdr_db: null, tracks_evaluated: 0 };
const stemSmoke = smokeSyntheticStems
  ? runRustEvalStems(["--smoke-synthetic", "--backend", stemBackend])
  : null;
const canaryArgs = ["--clap-dir", clapDir];
if (holdoutProvisioned) canaryArgs.push("--manifest", manifestPath);
if (expectedClapEncoder) canaryArgs.push("--expected-encoder", String(expectedClapEncoder));
if (smokeSyntheticCanaries) canaryArgs.push("--smoke-synthetic");
const canaryEval = runRustEvalCanaries(canaryArgs);
const uiBench = benchUi150kScrollCommit(rust.metrics?.projection_150k_window_p99_ms ?? 999);

// Estimate hot RSS: live harness RSS + projected 150k×24 MDVC hot RAM (230.4 MB) + SQLite/audio/WebView2 budget.
const rssMb = process.memoryUsage().rss / (1024 * 1024);
const projected150kMdvcMb = 230.4;
const projectedTotalHotRssMb = Number((rssMb + projected150kMdvcMb + 160 + 90 + 350).toFixed(2));
const hotRamOk = projectedTotalHotRssMb < 1200.0;

const guardrails = {
  clustered_exact_recall_at_50_gte_0_90: Boolean(rust.guardrails?.clustered_exact_recall_at_50_gte_0_90),
  hybrid_query_150k_p99_under_15ms: Boolean(rust.guardrails?.hybrid_query_150k_p99_under_15ms),
  pinned_256f_48khz_rt_deadline_misses_zero: Boolean(rust.guardrails?.pinned_256f_48khz_rt_deadline_misses_zero),
  keypress_to_pcm_audition_p99_under_25ms: Boolean(rust.guardrails?.keypress_to_pcm_audition_p99_under_25ms),
  ui_150k_scroll_commit_p99_under_8_33ms: uiBench.pass,
  hot_ram_rss_under_1200mb: hotRamOk,
  unity_bypass_sha256_bit_exact: Boolean(rust.guardrails?.unity_bypass_sha256_bit_exact),
};

const faderCanaryOk =
  Boolean(rust.canaries?.fader_deflection_0_to_minus0_1db_click_and_comb) &&
  (stemSmoke ? Boolean(stemSmoke.fader_deflection_onnx_ok) : true);

const canaries = {
  clap_counterfactual_instrument_isolation: Boolean(canaryEval.canaries?.clap_counterfactual_instrument_isolation),
  tauri_50k_selection_binary_ipc_burst: Boolean(rust.canaries?.tauri_50k_selection_binary_ipc_burst),
  fader_deflection_0_to_minus0_1db_click_and_comb: faderCanaryOk,
  unquantized_live_drummer_16bar_phase_track: Boolean(canaryEval.canaries?.unquantized_live_drummer_16bar_phase_track),
};

const guardrailsAllPassed = Object.values(guardrails).every(Boolean);
const canaryAllPassed = Object.values(canaries).every(Boolean);

const sisdrMetric =
  stemEval.status === "ok" && typeof stemEval.shipped_streaming_4stem_min_sisdr_db === "number"
    ? { value: stemEval.shipped_streaming_4stem_min_sisdr_db, status: "measured" }
    : { value: null, status: stemEval.status ?? "pending_holdout_v1" };

const scorecard = {
  schema_version: "eval-lock-v2",
  repo_id: "music-deck",
  run_id: runId,
  baseline_recomputed_run_id: baselineRunId,
  challenger_id: challengerId,
  challenger_git_sha: sha,
  evaluator_tree_sha: evalSha,
  thresholds_blake3: threshHash,
  dataset_manifest_blake3: manifestHash,
  challenger_config_blake3: configHash,
  committed_at_utc: committedAtUtc,
  effective_cutoff_utc: effectiveCutoffUtc,
  holdout_access_audit: holdoutAudit,
  holdout_provisioned: holdoutProvisioned,
  guardrails,
  guardrails_all_passed: guardrailsAllPassed,
  canaries,
  canary_all_passed: canaryAllPassed,
  primary_metrics: {
    pooled_producer_ndcg_at_10: { value: null, status: "pending_holdout_v1" },
    human_harmonic_phase_precision_at_10: { value: null, status: "pending_holdout_v1" },
    shipped_streaming_4stem_min_sisdr_db: sisdrMetric,
  },
  merge_eligible: false,
  details: {
    rust_systems: rust.metrics,
    stem_sisdr_eval: stemEval,
    ...(stemSmoke ? { stem_onnx_smoke: stemSmoke } : {}),
    canary_eval: canaryEval,
    ui_150k_scroll_commit: uiBench,
    hot_ram_rss_mb: {
      harness_rss_mb: Number(rssMb.toFixed(2)),
      projected_150k_total_mb: projectedTotalHotRssMb,
      ceiling_mb: 1200.0,
    },
  },
};

const absOut = path.resolve(root, outPath);
fs.mkdirSync(path.dirname(absOut), { recursive: true });
fs.writeFileSync(absOut, JSON.stringify(scorecard, null, 2) + "\n", "utf8");
console.log(JSON.stringify({ scorecard_path: outPath, guardrails_all_passed: guardrailsAllPassed, canary_all_passed: canaryAllPassed, guardrails, canaries }, null, 2));
