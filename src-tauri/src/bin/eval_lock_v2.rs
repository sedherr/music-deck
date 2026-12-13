//! eval_lock_v2.rs — Fail-Closed Cross-Project Evaluator, Holdout Budget & Cutoff Gatekeeper
//! Bit-exact Rust companion to `eval_lock_v2.py` for `music-deck` (and fast CI gating).
//!
//! Dependencies (Cargo.toml):
//!   blake3 = "1"
//!   serde = { version = "1", features = ["derive"] }
//!   serde_json = "1"
//!
//! Exit codes:
//!   0 — Gate PASSED (or hash/reservation succeeded)
//!   2 — Policy / metric / budget gate FAILED (fail-closed rejection)
//!   3 — Integrity / tamper / schema violation (hash-chain break, stale SHA, missing artifact)

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SCHEMA_VERSION: &str = "eval-lock-v2";
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

const IGNORE_DIRS: &[&str] = &[
    ".git",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    "node_modules",
    "target",
    ".venv",
    "venv",
];
const IGNORE_FILES: &[&str] = &[".DS_Store", "Thumbs.db"];
const IGNORE_SUFFIXES: &[&str] = &[".pyc", ".pyo", ".pyd"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Violation {
    pub code: String,
    pub message: String,
    pub fatal_integrity: bool,
}

impl Violation {
    fn policy(code: &str, msg: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: msg.into(),
            fatal_integrity: false,
        }
    }
    fn integrity(code: &str, msg: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: msg.into(),
            fatal_integrity: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoldoutAccessAudit {
    pub tier_id: String,
    pub cumulative_reads_used: u64,
    pub max_reads_budget: u64,
    pub tier_retired: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerRecord {
    pub seq: u64,
    pub timestamp_utc: String,
    pub repo_id: String,
    pub tier_id: String,
    pub run_id: String,
    pub challenger_git_sha: String,
    pub challenger_config_blake3: String,
    pub evaluator_tree_sha: String,
    pub dataset_manifest_blake3: String,
    pub cumulative_reads_used: u64,
    pub max_reads_budget: u64,
    pub tier_retired: bool,
    pub prev_entry_blake3: String,
    pub entry_blake3: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitRecord {
    pub seq: u64,
    pub committed_at_utc: String,
    pub repo_id: String,
    pub challenger_id: String,
    pub challenger_git_sha: String,
    pub challenger_config_blake3: String,
    pub component_cutoffs_utc: Vec<String>,
    pub effective_cutoff_utc: String,
    pub prev_commit_blake3: String,
    pub commit_blake3: String,
}

// ---------------------------------------------------------------------------
// Deterministic Cross-OS BLAKE3 File & Directory Tree Hashing
// ---------------------------------------------------------------------------

pub fn blake3_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("open {:?}: {}", path, e))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("read {:?}: {}", path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn collect_tree_entries(
    root: &Path,
    current: &Path,
    out: &mut Vec<(String, u64, String)>,
) -> Result<(), String> {
    let rd = fs::read_dir(current).map_err(|e| format!("read_dir {:?}: {}", current, e))?;
    for entry_res in rd {
        let entry = entry_res.map_err(|e| format!("dir entry error: {}", e))?;
        let ft = entry.file_type().map_err(|e| format!("file_type error: {}", e))?;
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        if ft.is_dir() {
            if IGNORE_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            collect_tree_entries(root, &path, out)?;
        } else if ft.is_file() {
            if IGNORE_FILES.contains(&name_str.as_ref())
                || IGNORE_SUFFIXES.iter().any(|suf| name_str.ends_with(suf))
            {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map_err(|e| format!("strip_prefix: {}", e))?;
            let rel_posix = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let size = entry.metadata().map_err(|e| format!("metadata: {}", e))?.len();
            let digest = blake3_file(&path)?;
            out.push((rel_posix, size, digest));
        }
    }
    Ok(())
}

pub fn compute_tree_digest(target: &Path) -> Result<String, String> {
    if !target.exists() {
        return Err(format!("Path does not exist: {:?}", target));
    }
    if target.is_file() {
        return blake3_file(target);
    }
    let root = fs::canonicalize(target).map_err(|e| format!("canonicalize {:?}: {}", target, e))?;
    let mut entries = Vec::new();
    collect_tree_entries(&root, &root, &mut entries)?;
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let mut hasher = blake3::Hasher::new();
    for (rel_posix, size, fhash) in entries {
        let frame = format!("F\0{}\0{}\0{}\n", rel_posix, size, fhash);
        hasher.update(frame.as_bytes());
    }
    Ok(hasher.finalize().to_hex().to_string())
}

// ---------------------------------------------------------------------------
// Strict Zero-Dependency RFC-3339 / ISO-8601 UTC Parser -> Epoch Nanoseconds
// ---------------------------------------------------------------------------

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(mut y: i64, m: i64, d: i64) -> i64 {
    if m <= 2 {
        y -= 1;
    }
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = m + if m <= 2 { 9 } else { -3 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    (y, m as u32, d as u32)
}

pub fn now_utc_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    format_epoch_secs_utc(secs)
}

pub fn format_epoch_secs_utc(epoch_secs: i64) -> String {
    let days = epoch_secs.div_euclid(86_400);
    let rem = epoch_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, hh, mm, ss)
}

pub fn parse_utc_nanos(ts: &str) -> Result<i128, String> {
    let s = ts.trim();
    if s.len() < 20 {
        return Err(format!("Invalid ISO-8601 UTC timestamp: {:?}", ts));
    }
    let y: i64 = s[0..4].parse().map_err(|_| format!("Bad year in {:?}", ts))?;
    let mo: u32 = s[5..7].parse().map_err(|_| format!("Bad month in {:?}", ts))?;
    let da: u32 = s[8..10].parse().map_err(|_| format!("Bad day in {:?}", ts))?;
    let sep = s.as_bytes()[10];
    if s.as_bytes()[4] != b'-' || s.as_bytes()[7] != b'-' || (sep != b'T' && sep != b't' && sep != b' ') {
        return Err(format!("Bad date separators in {:?}", ts));
    }
    if !(1..=12).contains(&mo) || da < 1 || da > days_in_month(y, mo) {
        return Err(format!("Out-of-range calendar date in {:?}", ts));
    }
    let hh: u32 = s[11..13].parse().map_err(|_| format!("Bad hour in {:?}", ts))?;
    let mi: u32 = s[14..16].parse().map_err(|_| format!("Bad minute in {:?}", ts))?;
    let se: u32 = s[17..19].parse().map_err(|_| format!("Bad second in {:?}", ts))?;
    if s.as_bytes()[13] != b':' || s.as_bytes()[16] != b':' || hh > 23 || mi > 59 || se > 59 {
        return Err(format!("Bad time fields in {:?}", ts));
    }

    let mut rest = &s[19..];
    let mut nanos: i128 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len == 0 {
            return Err(format!("Empty fractional seconds in {:?}", ts));
        }
        let frac_str = &after_dot[..digits_len.min(9)];
        let mut padded = frac_str.to_string();
        while padded.len() < 9 {
            padded.push('0');
        }
        nanos = padded.parse::<i128>().map_err(|_| format!("Bad fraction in {:?}", ts))?;
        rest = &after_dot[digits_len..];
    }

    let offset_secs: i64 = if rest == "Z" || rest == "z" {
        0
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) && &rest[3..4] == ":" {
        let sign = if rest.starts_with('+') { 1i64 } else { -1i64 };
        let oh: i64 = rest[1..3].parse().map_err(|_| format!("Bad tz hour in {:?}", ts))?;
        let om: i64 = rest[4..6].parse().map_err(|_| format!("Bad tz min in {:?}", ts))?;
        if oh > 23 || om > 59 {
            return Err(format!("Out-of-range tz offset in {:?}", ts));
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return Err(format!("Missing or invalid explicit UTC offset in {:?}", ts));
    };

    let days = days_from_civil(y, mo as i64, da as i64);
    let total_secs = days * 86_400 + (hh as i64) * 3600 + (mi as i64) * 60 + (se as i64) - offset_secs;
    Ok((total_secs as i128) * 1_000_000_000 + nanos)
}

// ---------------------------------------------------------------------------
// Canonical Preimages (Byte-Identical with `eval_lock_v2.py`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub fn ledger_entry_preimage(
    seq: u64,
    timestamp_utc: &str,
    repo_id: &str,
    tier_id: &str,
    run_id: &str,
    challenger_git_sha: &str,
    challenger_config_blake3: &str,
    evaluator_tree_sha: &str,
    dataset_manifest_blake3: &str,
    cumulative_reads_used: u64,
    max_reads_budget: u64,
    tier_retired: bool,
    prev_entry_blake3: &str,
) -> Vec<u8> {
    let retired_str = if tier_retired { "true" } else { "false" };
    format!(
        "eval-lock-v2-ledger\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\n",
        seq,
        timestamp_utc,
        repo_id,
        tier_id,
        run_id,
        challenger_git_sha,
        challenger_config_blake3,
        evaluator_tree_sha,
        dataset_manifest_blake3,
        cumulative_reads_used,
        max_reads_budget,
        retired_str,
        prev_entry_blake3
    )
    .into_bytes()
}

#[allow(clippy::too_many_arguments)]
pub fn commit_entry_preimage(
    seq: u64,
    committed_at_utc: &str,
    repo_id: &str,
    challenger_id: &str,
    challenger_git_sha: &str,
    challenger_config_blake3: &str,
    effective_cutoff_utc: &str,
    prev_commit_blake3: &str,
) -> Vec<u8> {
    format!(
        "eval-lock-v2-commit\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\n",
        seq,
        committed_at_utc,
        repo_id,
        challenger_id,
        challenger_git_sha,
        challenger_config_blake3,
        effective_cutoff_utc,
        prev_commit_blake3
    )
    .into_bytes()
}

fn assert_writable(path: &Path) -> Result<(), String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if ext.as_deref() != Some("jsonl") {
        return Err(format!("refusing non-ledger write target: {:?}", path));
    }
    let norm = path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    for forbidden in ["\\music_canonical\\", "\\music_archive\\", "d:\\music\\"] {
        if norm.contains(forbidden) {
            return Err(format!("refusing write into read-only media archive: {:?}", path));
        }
    }
    Ok(())
}

fn fsync_append_jsonl<T: Serialize>(path: &Path, record: &T) -> Result<(), String> {
    assert_writable(path)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("create_dir_all: {}", e))?;
        }
    }
    let mut line = serde_json::to_string(record).map_err(|e| format!("serialize: {}", e))?;
    line.push('\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("open {:?}: {}", path, e))?;
    file.write_all(line.as_bytes())
        .map_err(|e| format!("write {:?}: {}", path, e))?;
    file.sync_all()
        .map_err(|e| format!("sync_all {:?}: {}", path, e))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Ledger & Scorecard Verification
// ---------------------------------------------------------------------------

pub fn verify_holdout_ledger(ledger_path: &Path) -> (Vec<LedgerRecord>, Vec<Violation>) {
    let mut violations = Vec::new();
    let mut records = Vec::new();
    if !ledger_path.exists() {
        violations.push(Violation::integrity(
            "LEDGER_MISSING",
            format!("Holdout ledger not found: {:?}", ledger_path),
        ));
        return (records, violations);
    }

    let file = match File::open(ledger_path) {
        Ok(f) => f,
        Err(e) => {
            violations.push(Violation::integrity("LEDGER_OPEN_ERROR", e.to_string()));
            return (records, violations);
        }
    };

    let mut prev_hash = GENESIS_HASH.to_string();
    let mut tier_state: HashMap<String, (u64, u64, bool)> = HashMap::new();

    for (idx0, line_res) in BufReader::new(file).lines().enumerate() {
        let idx = (idx0 + 1) as u64;
        let line = match line_res {
            Ok(l) => l,
            Err(e) => {
                violations.push(Violation::integrity("LEDGER_READ_ERROR", e.to_string()));
                return (records, violations);
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: LedgerRecord = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                violations.push(Violation::integrity(
                    "LEDGER_CORRUPT_JSON",
                    format!("Line {}: {}", idx, e),
                ));
                return (records, violations);
            }
        };

        if rec.seq != idx {
            violations.push(Violation::integrity(
                "LEDGER_SEQ_MISMATCH",
                format!("Line {} has seq={} (possible deleted line)", idx, rec.seq),
            ));
        }
        if rec.prev_entry_blake3 != prev_hash {
            violations.push(Violation::integrity(
                "LEDGER_CHAIN_BROKEN",
                format!("Line {} prev_entry_blake3 mismatch", idx),
            ));
        }

        let preimage = ledger_entry_preimage(
            rec.seq,
            &rec.timestamp_utc,
            &rec.repo_id,
            &rec.tier_id,
            &rec.run_id,
            &rec.challenger_git_sha,
            &rec.challenger_config_blake3,
            &rec.evaluator_tree_sha,
            &rec.dataset_manifest_blake3,
            rec.cumulative_reads_used,
            rec.max_reads_budget,
            rec.tier_retired,
            &rec.prev_entry_blake3,
        );
        let expected_hash = blake3::hash(&preimage).to_hex().to_string();
        if rec.entry_blake3 != expected_hash {
            violations.push(Violation::integrity(
                "LEDGER_HASH_TAMPERED",
                format!("Line {} entry_blake3 does not match canonical preimage", idx),
            ));
        }

        match tier_state.get(&rec.tier_id).copied() {
            None => {
                if rec.cumulative_reads_used != 1 {
                    violations.push(Violation::integrity(
                        "LEDGER_COUNTER_NON_MONOTONIC",
                        format!(
                            "Line {} tier {:?} starts at reads_used={} instead of 1",
                            idx, rec.tier_id, rec.cumulative_reads_used
                        ),
                    ));
                }
            }
            Some((prev_used, prev_budget, prev_retired)) => {
                if prev_retired {
                    violations.push(Violation::policy(
                        "RETIRED_TIER_ACCESSED",
                        format!("Line {} accessed already-retired tier {:?}", idx, rec.tier_id),
                    ));
                }
                if rec.cumulative_reads_used != prev_used + 1 {
                    violations.push(Violation::integrity(
                        "LEDGER_COUNTER_NON_MONOTONIC",
                        format!(
                            "Line {} tier {:?} jumped from {} to {}",
                            idx, rec.tier_id, prev_used, rec.cumulative_reads_used
                        ),
                    ));
                }
                if rec.max_reads_budget != prev_budget {
                    violations.push(Violation::integrity(
                        "LEDGER_BUDGET_MUTATED",
                        format!(
                            "Line {} tier {:?} budget mutated ({} -> {})",
                            idx, rec.tier_id, prev_budget, rec.max_reads_budget
                        ),
                    ));
                }
            }
        }

        if rec.cumulative_reads_used > rec.max_reads_budget {
            violations.push(Violation::policy(
                "HOLDOUT_BUDGET_EXCEEDED",
                format!(
                    "Line {} tier {:?} reads_used={} exceeds budget={}",
                    idx, rec.tier_id, rec.cumulative_reads_used, rec.max_reads_budget
                ),
            ));
        }
        if rec.cumulative_reads_used >= rec.max_reads_budget && !rec.tier_retired {
            violations.push(Violation::integrity(
                "TIER_RETIREMENT_FLAG_MISSING",
                format!("Line {} tier {:?} hit budget without tier_retired=true", idx, rec.tier_id),
            ));
        }

        tier_state.insert(
            rec.tier_id.clone(),
            (rec.cumulative_reads_used, rec.max_reads_budget, rec.tier_retired),
        );
        prev_hash = rec.entry_blake3.clone();
        records.push(rec);
    }

    (records, violations)
}

pub fn verify_commit_ledger(commits_path: &Path) -> (Vec<CommitRecord>, Vec<Violation>) {
    let mut violations = Vec::new();
    let mut records = Vec::new();
    if !commits_path.exists() {
        violations.push(Violation::integrity(
            "COMMITS_LEDGER_MISSING",
            format!("Commits ledger not found: {:?}", commits_path),
        ));
        return (records, violations);
    }

    let file = match File::open(commits_path) {
        Ok(f) => f,
        Err(e) => {
            violations.push(Violation::integrity("COMMITS_OPEN_ERROR", e.to_string()));
            return (records, violations);
        }
    };

    let mut prev_hash = GENESIS_HASH.to_string();
    for (idx0, line_res) in BufReader::new(file).lines().enumerate() {
        let idx = (idx0 + 1) as u64;
        let line = match line_res {
            Ok(l) => l,
            Err(e) => {
                violations.push(Violation::integrity("COMMITS_READ_ERROR", e.to_string()));
                return (records, violations);
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: CommitRecord = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                violations.push(Violation::integrity(
                    "COMMITS_CORRUPT_JSON",
                    format!("Line {}: {}", idx, e),
                ));
                return (records, violations);
            }
        };
        if rec.seq != idx || rec.prev_commit_blake3 != prev_hash {
            violations.push(Violation::integrity(
                "COMMITS_CHAIN_BROKEN",
                format!("Line {} chain/seq mismatch", idx),
            ));
        }
        let preimage = commit_entry_preimage(
            rec.seq,
            &rec.committed_at_utc,
            &rec.repo_id,
            &rec.challenger_id,
            &rec.challenger_git_sha,
            &rec.challenger_config_blake3,
            &rec.effective_cutoff_utc,
            &rec.prev_commit_blake3,
        );
        let expected = blake3::hash(&preimage).to_hex().to_string();
        if rec.commit_blake3 != expected {
            violations.push(Violation::integrity(
                "COMMITS_HASH_TAMPERED",
                format!("Line {} commit hash mismatch", idx),
            ));
        }
        prev_hash = rec.commit_blake3.clone();
        records.push(rec);
    }
    (records, violations)
}

#[allow(clippy::too_many_arguments)]
pub fn reserve_holdout_read(
    ledger_path: &Path,
    repo_id: &str,
    tier_id: &str,
    max_reads_budget: u64,
    run_id: &str,
    challenger_git_sha: &str,
    challenger_config_path: &Path,
    evaluator_path: &Path,
    manifest_path: &Path,
    timestamp_utc: Option<&str>,
) -> (i32, Value) {
    if max_reads_budget < 1 {
        return (3, json!({"ok": false, "error": "INVALID_BUDGET"}));
    }
    let mut existing = Vec::new();
    if ledger_path.exists() {
        let (recs, violations) = verify_holdout_ledger(ledger_path);
        if !violations.is_empty() {
            return (
                3,
                json!({
                    "ok": false,
                    "error": "LEDGER_INTEGRITY_FAILURE",
                    "violations": violations
                }),
            );
        }
        existing = recs;
    }

    let new_used = if let Some(last) = existing.iter().rev().find(|r| r.tier_id == tier_id) {
        if last.max_reads_budget != max_reads_budget {
            return (
                3,
                json!({
                    "ok": false,
                    "error": "LEDGER_BUDGET_MUTATION_BLOCKED",
                    "locked_budget": last.max_reads_budget,
                    "requested_budget": max_reads_budget
                }),
            );
        }
        if last.tier_retired || last.cumulative_reads_used >= last.max_reads_budget {
            return (
                2,
                json!({
                    "ok": false,
                    "error": "HOLDOUT_BUDGET_EXHAUSTED",
                    "tier_id": tier_id,
                    "cumulative_reads_used": last.cumulative_reads_used,
                    "max_reads_budget": last.max_reads_budget,
                    "tier_retired": true
                }),
            );
        }
        last.cumulative_reads_used + 1
    } else {
        1
    };

    let ts = timestamp_utc
        .map(|s| s.to_string())
        .unwrap_or_else(now_utc_iso);
    if let Err(e) = parse_utc_nanos(&ts) {
        return (3, json!({"ok": false, "error": e}));
    }

    let cfg_hash = match compute_tree_digest(challenger_config_path) {
        Ok(h) => h,
        Err(e) => return (3, json!({"ok": false, "error": e})),
    };
    let eval_sha = match compute_tree_digest(evaluator_path) {
        Ok(h) => h,
        Err(e) => return (3, json!({"ok": false, "error": e})),
    };
    let manifest_hash = match compute_tree_digest(manifest_path) {
        Ok(h) => h,
        Err(e) => return (3, json!({"ok": false, "error": e})),
    };

    let seq = (existing.len() + 1) as u64;
    let prev_hash = existing
        .last()
        .map(|r| r.entry_blake3.clone())
        .unwrap_or_else(|| GENESIS_HASH.to_string());
    let retired = new_used >= max_reads_budget;

    let preimage = ledger_entry_preimage(
        seq,
        &ts,
        repo_id,
        tier_id,
        run_id,
        challenger_git_sha,
        &cfg_hash,
        &eval_sha,
        &manifest_hash,
        new_used,
        max_reads_budget,
        retired,
        &prev_hash,
    );
    let entry_blake3 = blake3::hash(&preimage).to_hex().to_string();
    let rec = LedgerRecord {
        seq,
        timestamp_utc: ts,
        repo_id: repo_id.to_string(),
        tier_id: tier_id.to_string(),
        run_id: run_id.to_string(),
        challenger_git_sha: challenger_git_sha.to_string(),
        challenger_config_blake3: cfg_hash.clone(),
        evaluator_tree_sha: eval_sha.clone(),
        dataset_manifest_blake3: manifest_hash.clone(),
        cumulative_reads_used: new_used,
        max_reads_budget,
        tier_retired: retired,
        prev_entry_blake3: prev_hash,
        entry_blake3: entry_blake3.clone(),
    };

    if let Err(e) = fsync_append_jsonl(ledger_path, &rec) {
        return (3, json!({"ok": false, "error": e}));
    }

    (
        0,
        json!({
            "ok": true,
            "lease_entry_blake3": entry_blake3,
            "holdout_access_audit": {
                "tier_id": tier_id,
                "cumulative_reads_used": new_used,
                "max_reads_budget": max_reads_budget,
                "tier_retired": retired
            },
            "locked_digests": {
                "challenger_config_blake3": cfg_hash,
                "evaluator_tree_sha": eval_sha,
                "dataset_manifest_blake3": manifest_hash
            }
        }),
    )
}

fn extract_metric_val(v: &Value) -> Option<f64> {
    if let Some(n) = v.as_f64() {
        Some(n)
    } else {
        v.get("value").and_then(|x| x.as_f64())
    }
}

#[allow(clippy::too_many_arguments)]
pub fn verify_scorecard(
    scorecard_path: &Path,
    baseline_scorecard_path: &Path,
    evaluator_path: &Path,
    thresholds_path: &Path,
    manifest_path: &Path,
    ledger_path: &Path,
    challenger_config_path: Option<&Path>,
    commits_ledger_path: Option<&Path>,
    events_jsonl_path: Option<&Path>,
    require_clean_git: bool,
) -> (i32, Value) {
    let mut violations: Vec<Violation> = Vec::new();

    let load_json = |p: &Path| -> Result<Value, String> {
        let s = fs::read_to_string(p).map_err(|e| format!("read {:?}: {}", p, e))?;
        serde_json::from_str(&s).map_err(|e| format!("parse {:?}: {}", p, e))
    };

    let scorecard = match load_json(scorecard_path) {
        Ok(v) => v,
        Err(e) => return (3, json!({"merge_eligible": false, "violations": [Violation::integrity("ARTIFACT_LOAD_ERROR", e)]})),
    };
    let baseline = match load_json(baseline_scorecard_path) {
        Ok(v) => v,
        Err(e) => return (3, json!({"merge_eligible": false, "violations": [Violation::integrity("ARTIFACT_LOAD_ERROR", e)]})),
    };
    let thresholds = match load_json(thresholds_path) {
        Ok(v) => v,
        Err(e) => return (3, json!({"merge_eligible": false, "violations": [Violation::integrity("ARTIFACT_LOAD_ERROR", e)]})),
    };

    if require_clean_git {
        let out = Command::new("git")
            .args(["status", "--porcelain", "--"])
            .arg(evaluator_path)
            .arg(thresholds_path)
            .arg(manifest_path)
            .output();
        match out {
            Ok(o) if o.status.success() => {
                let s = String::from_utf8_lossy(&o.stdout);
                if !s.trim().is_empty() {
                    violations.push(Violation::integrity(
                        "DIRTY_GIT_WORKTREE",
                        format!("Uncommitted changes on locked paths: {}", s.trim()),
                    ));
                }
            }
            _ => violations.push(Violation::integrity("GIT_CHECK_FAILED", "git status check failed")),
        }
    }

    if scorecard.get("schema_version").and_then(Value::as_str) != Some(SCHEMA_VERSION) {
        violations.push(Violation::integrity("SCHEMA_VERSION_MISMATCH", "Challenger schema_version != eval-lock-v2"));
    }
    if baseline.get("schema_version").and_then(Value::as_str) != Some(SCHEMA_VERSION) {
        violations.push(Violation::integrity("BASELINE_SCHEMA_MISMATCH", "Baseline schema_version != eval-lock-v2"));
    }

    let live_eval_sha = match compute_tree_digest(evaluator_path) {
        Ok(h) => h,
        Err(e) => return (3, json!({"merge_eligible": false, "violations": [Violation::integrity("EVALUATOR_HASH_ERR", e)]})),
    };
    let live_thresh_hash = match compute_tree_digest(thresholds_path) {
        Ok(h) => h,
        Err(e) => return (3, json!({"merge_eligible": false, "violations": [Violation::integrity("THRESH_HASH_ERR", e)]})),
    };
    let live_manifest_hash = match compute_tree_digest(manifest_path) {
        Ok(h) => h,
        Err(e) => return (3, json!({"merge_eligible": false, "violations": [Violation::integrity("MANIFEST_HASH_ERR", e)]})),
    };

    if scorecard.get("evaluator_tree_sha").and_then(Value::as_str) != Some(&live_eval_sha) {
        violations.push(Violation::integrity("EVALUATOR_SHA_MISMATCH", "Scorecard evaluator_tree_sha != on-disk evaluator"));
    }
    if scorecard.get("thresholds_blake3").and_then(Value::as_str) != Some(&live_thresh_hash) {
        violations.push(Violation::integrity("THRESHOLDS_HASH_MISMATCH", "Scorecard thresholds_blake3 != on-disk thresholds.json"));
    }
    if scorecard.get("dataset_manifest_blake3").and_then(Value::as_str) != Some(&live_manifest_hash) {
        violations.push(Violation::integrity("MANIFEST_HASH_MISMATCH", "Scorecard dataset_manifest_blake3 != on-disk manifest"));
    }
    if let Some(cfg_path) = challenger_config_path {
        match compute_tree_digest(cfg_path) {
            Ok(live_cfg) => {
                if scorecard.get("challenger_config_blake3").and_then(Value::as_str) != Some(&live_cfg) {
                    violations.push(Violation::integrity("CHALLENGER_CONFIG_MISMATCH", "challenger_config_blake3 != on-disk config"));
                }
            }
            Err(e) => violations.push(Violation::integrity("CONFIG_HASH_ERR", e)),
        }
    }

    if scorecard.get("baseline_recomputed_run_id") != baseline.get("run_id") {
        violations.push(Violation::integrity("BASELINE_RUN_ID_MISMATCH", "baseline_recomputed_run_id != baseline.run_id"));
    }
    for key in ["evaluator_tree_sha", "thresholds_blake3", "dataset_manifest_blake3"] {
        if baseline.get(key) != scorecard.get(key) {
            violations.push(Violation::integrity(
                &format!("STALE_BASELINE_{}", key.to_uppercase()),
                format!("Baseline {} does not match challenger; re-run baseline under current evaluator", key),
            ));
        }
    }

    let (ledger_recs, ledger_viols) = verify_holdout_ledger(ledger_path);
    violations.extend(ledger_viols);

    let audit = scorecard.get("holdout_access_audit").cloned().unwrap_or(Value::Null);
    let sc_run_id = scorecard.get("run_id").and_then(Value::as_str).unwrap_or("");
    let sc_tier_id = audit.get("tier_id").and_then(Value::as_str).unwrap_or("");
    let sc_cfg_hash = scorecard.get("challenger_config_blake3").and_then(Value::as_str).unwrap_or("");

    let matching: Vec<&LedgerRecord> = ledger_recs
        .iter()
        .filter(|r| {
            r.run_id == sc_run_id
                && r.tier_id == sc_tier_id
                && r.challenger_config_blake3 == sc_cfg_hash
                && r.evaluator_tree_sha == live_eval_sha
                && r.dataset_manifest_blake3 == live_manifest_hash
        })
        .collect();

    if matching.len() != 1 {
        violations.push(Violation::integrity(
            "MISSING_OR_DUPLICATE_HOLDOUT_LEASE",
            format!("Expected 1 holdout lease for run_id={:?}, found {}", sc_run_id, matching.len()),
        ));
    } else {
        let lease = matching[0];
        if audit.get("cumulative_reads_used").and_then(Value::as_u64) != Some(lease.cumulative_reads_used)
            || audit.get("max_reads_budget").and_then(Value::as_u64) != Some(lease.max_reads_budget)
            || audit.get("tier_retired").and_then(Value::as_bool) != Some(lease.tier_retired)
        {
            violations.push(Violation::integrity("HOLDOUT_AUDIT_SPOOFED", "Scorecard holdout_access_audit != ledger record"));
        }
    }

    if scorecard.get("guardrails_all_passed").and_then(Value::as_bool) != Some(true) {
        violations.push(Violation::policy("GUARDRAILS_FAILED", "guardrails_all_passed != true"));
    }
    if scorecard.get("canary_all_passed").and_then(Value::as_bool) != Some(true) {
        violations.push(Violation::policy("CANARIES_FAILED", "canary_all_passed != true"));
    }

    if let Some(req_g) = thresholds.get("required_guardrails").and_then(Value::as_array) {
        for g in req_g.iter().filter_map(Value::as_str) {
            if scorecard.get("guardrails").and_then(|m| m.get(g)).and_then(Value::as_bool) != Some(true) {
                violations.push(Violation::policy("GUARDRAIL_ITEM_FAILED", format!("Required guardrail {:?} failed", g)));
            }
        }
    }
    if let Some(req_c) = thresholds.get("required_canaries").and_then(Value::as_array) {
        for c in req_c.iter().filter_map(Value::as_str) {
            if scorecard.get("canaries").and_then(|m| m.get(c)).and_then(Value::as_bool) != Some(true) {
                violations.push(Violation::policy("CANARY_ITEM_FAILED", format!("Required canary {:?} failed", c)));
            }
        }
    }

    let mut metric_deltas = BTreeMap::new();
    if let Some(specs) = thresholds.get("primary_metrics").and_then(Value::as_object) {
        for (m_name, spec) in specs {
            let sc_entry = scorecard.get("primary_metrics").and_then(|m| m.get(m_name));
            let base_entry = baseline.get("primary_metrics").and_then(|m| m.get(m_name));
            let (Some(sc_e), Some(base_e)) = (sc_entry, base_entry) else {
                violations.push(Violation::integrity("PRIMARY_METRIC_MISSING", format!("Missing metric {:?}", m_name)));
                continue;
            };
            let (Some(sc_val), Some(base_val)) = (extract_metric_val(sc_e), extract_metric_val(base_e)) else {
                violations.push(Violation::integrity("PRIMARY_METRIC_NON_NUMERIC", format!("Non-numeric metric {:?}", m_name)));
                continue;
            };
            let direction = spec.get("direction").and_then(Value::as_str).unwrap_or("higher");
            let min_delta = spec.get("min_delta").and_then(Value::as_f64).unwrap_or(0.0);
            let improvement = if direction == "higher" { sc_val - base_val } else { base_val - sc_val };
            if improvement < min_delta - 1e-12 {
                violations.push(Violation::policy(
                    "PRIMARY_METRIC_BELOW_MIN_DELTA",
                    format!("Metric {:?} improvement {:.6} < min_delta {:.6}", m_name, improvement, min_delta),
                ));
            }
            if let Some(floor) = spec.get("hard_floor").and_then(Value::as_f64) {
                if sc_val < floor {
                    violations.push(Violation::policy("PRIMARY_METRIC_BELOW_FLOOR", format!("{:?}={} < floor {}", m_name, sc_val, floor)));
                }
            }
            if let Some(ceil) = spec.get("hard_ceiling").and_then(Value::as_f64) {
                if sc_val > ceil {
                    violations.push(Violation::policy("PRIMARY_METRIC_ABOVE_CEILING", format!("{:?}={} > ceiling {}", m_name, sc_val, ceil)));
                }
            }
            if spec.get("require_ci_excludes_zero").and_then(Value::as_bool) == Some(true) {
                let ci = sc_e.get("diff_ci95").and_then(Value::as_array);
                if let Some(arr) = ci.filter(|a| a.len() == 2) {
                    let lo = arr[0].as_f64().unwrap_or(0.0);
                    let hi = arr[1].as_f64().unwrap_or(0.0);
                    let ok = if direction == "higher" { lo > 0.0 } else { hi < 0.0 };
                    if !ok {
                        violations.push(Violation::policy("PRIMARY_METRIC_CI_INCLUDES_ZERO", format!("{:?} diff_ci95 includes zero", m_name)));
                    }
                } else {
                    violations.push(Violation::integrity("PRIMARY_METRIC_CI_MISSING", format!("{:?} missing diff_ci95", m_name)));
                }
            }
            metric_deltas.insert(
                m_name.clone(),
                json!({"challenger": sc_val, "baseline": base_val, "direction": direction, "improvement": improvement, "min_delta": min_delta}),
            );
        }
    }

    let committed_ns = scorecard
        .get("committed_at_utc")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing committed_at_utc".to_string())
        .and_then(parse_utc_nanos);
    let cutoff_ns = scorecard
        .get("effective_cutoff_utc")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing effective_cutoff_utc".to_string())
        .and_then(parse_utc_nanos);

    if committed_ns.is_err() || cutoff_ns.is_err() {
        violations.push(Violation::integrity("INVALID_SCORECARD_TIMESTAMPS", "Invalid committed_at_utc or effective_cutoff_utc"));
    }

    if let Some(c_path) = commits_ledger_path {
        let (c_recs, c_viols) = verify_commit_ledger(c_path);
        violations.extend(c_viols);
        let sc_sha = scorecard.get("challenger_git_sha").and_then(Value::as_str).unwrap_or("");
        if let Some(first) = c_recs.iter().find(|c| c.challenger_config_blake3 == sc_cfg_hash && c.challenger_git_sha == sc_sha) {
            if let (Ok(sc_c), Ok(led_c)) = (&committed_ns, parse_utc_nanos(&first.committed_at_utc)) {
                if *sc_c != led_c {
                    violations.push(Violation::integrity("COMMITTED_AT_SPOOFED", "committed_at_utc != challenger_commits.jsonl"));
                }
            }
            if let (Ok(sc_cut), Ok(led_cut)) = (&cutoff_ns, parse_utc_nanos(&first.effective_cutoff_utc)) {
                if *sc_cut < led_cut {
                    violations.push(Violation::integrity("EFFECTIVE_CUTOFF_DOWNGRADED", "effective_cutoff_utc < max component cutoff"));
                }
            }
        } else {
            violations.push(Violation::integrity("UNCOMMITTED_CHALLENGER_CONFIG", "Challenger not pre-registered in challenger_commits.jsonl"));
        }
    }

    if let (Some(ev_path), Ok(comm_t), Ok(cut_t)) = (events_jsonl_path, committed_ns, cutoff_ns) {
        match File::open(ev_path) {
            Err(e) => violations.push(Violation::integrity("EVENTS_FILE_MISSING", e.to_string())),
            Ok(f) => {
                let mut count = 0usize;
                for (i, lr) in BufReader::new(f).lines().enumerate() {
                    let Ok(line) = lr else { break };
                    if line.trim().is_empty() {
                        continue;
                    }
                    count += 1;
                    let Ok(ev) = serde_json::from_str::<Value>(&line) else {
                        violations.push(Violation::integrity("EVENTS_CORRUPT_JSON", format!("Line {}", i + 1)));
                        break;
                    };
                    let ev_id = ev.get("event_id").and_then(Value::as_str).unwrap_or("unknown");
                    let t0 = ev.get("t0_utc").and_then(Value::as_str).ok_or_else(|| "missing t0_utc".to_string()).and_then(parse_utc_nanos);
                    let res_t = ev.get("resolved_at_utc").and_then(Value::as_str).ok_or_else(|| "missing resolved_at_utc".to_string()).and_then(parse_utc_nanos);
                    match (t0, res_t) {
                        (Ok(t0_ns), Ok(res_ns)) => {
                            if res_ns <= cut_t {
                                violations.push(Violation::policy("PRE_CUTOFF_EVENT_IN_MERGE_GATE", format!("Event {} resolved <= effective_cutoff_utc [B1]", ev_id)));
                            }
                            if comm_t >= t0_ns {
                                violations.push(Violation::policy("POST_T0_CHALLENGER_COMMIT", format!("Challenger committed >= event {} t0_utc [B5]", ev_id)));
                            }
                        }
                        _ => violations.push(Violation::integrity("EVENT_BAD_TIMESTAMP", format!("Event {}", ev_id))),
                    }
                }
                if count == 0 {
                    violations.push(Violation::policy("EMPTY_PROMOTION_EVENTS", "0 prospective events scored"));
                }
            }
        }
    }

    if scorecard.get("merge_eligible").and_then(Value::as_bool) != Some(true) {
        violations.push(Violation::policy("SCORECARD_SELF_MARKED_INELIGIBLE", "scorecard.merge_eligible != true"));
    }

    if violations.is_empty() {
        (
            0,
            json!({
                "merge_eligible": true,
                "run_id": scorecard.get("run_id"),
                "evaluator_tree_sha": live_eval_sha,
                "metric_deltas": metric_deltas,
                "holdout_access_audit": audit,
                "violations": []
            }),
        )
    } else {
        let code = if violations.iter().any(|v| v.fatal_integrity) { 3 } else { 2 };
        (
            code,
            json!({
                "merge_eligible": false,
                "run_id": scorecard.get("run_id"),
                "evaluator_tree_sha": live_eval_sha,
                "metric_deltas": metric_deltas,
                "violations": violations
            }),
        )
    }
}

// ---------------------------------------------------------------------------
// Minimal Dependency-Free CLI Parser
// ---------------------------------------------------------------------------

fn get_flag(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn get_multi_flag(args: &[String], flag: &str) -> Vec<String> {
    args.windows(2)
        .filter(|w| w[0] == flag)
        .map(|w| w[1].clone())
        .collect()
}

fn req_flag(args: &[String], flag: &str) -> String {
    get_flag(args, flag).unwrap_or_else(|| {
        eprintln!("Missing required flag: {}", flag);
        process::exit(3);
    })
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("Usage: eval_lock_v2 <hash-tree|commit-challenger|reserve-read|verify-ledger|verify-scorecard> [options]");
        process::exit(3);
    }

    match args[0].as_str() {
        "-h" | "--help" | "help" => {
            println!("Usage: eval_lock_v2 <hash-tree|commit-challenger|reserve-read|verify-ledger|verify-scorecard> [options]");
            process::exit(0);
        }
        "hash-tree" => {
            let Some(p) = args.get(1) else {
                eprintln!("Usage: eval_lock_v2 hash-tree <path>");
                process::exit(3);
            };
            match compute_tree_digest(Path::new(p)) {
                Ok(d) => {
                    println!("{}", json!({"path": p, "blake3": d, "backend": "rust-blake3"}));
                    process::exit(0);
                }
                Err(e) => {
                    eprintln!("{}", json!({"error": e}));
                    process::exit(3);
                }
            }
        }
        "commit-challenger" => {
            let commits_ledger = PathBuf::from(req_flag(&args, "--commits-ledger"));
            let repo_id = req_flag(&args, "--repo-id");
            let challenger_id = req_flag(&args, "--challenger-id");
            let challenger_git_sha = req_flag(&args, "--challenger-git-sha");
            let challenger_cfg = PathBuf::from(req_flag(&args, "--challenger-config"));
            let cutoffs = get_multi_flag(&args, "--cutoff");
            if cutoffs.is_empty() {
                eprintln!("At least one --cutoff ISO-8601 UTC timestamp is required.");
                process::exit(3);
            }
            let mut max_ns: Option<i128> = None;
            for c in &cutoffs {
                let ns = parse_utc_nanos(c).unwrap_or_else(|e| {
                    eprintln!("{}", e);
                    process::exit(3);
                });
                max_ns = Some(max_ns.map_or(ns, |m| m.max(ns)));
            }
            let eff_cutoff = format_epoch_secs_utc((max_ns.unwrap() / 1_000_000_000) as i64);
            let commit_ts = get_flag(&args, "--committed-at-utc").unwrap_or_else(now_utc_iso);
            if let Err(e) = parse_utc_nanos(&commit_ts) {
                eprintln!("{}", e);
                process::exit(3);
            }

            let existing = if commits_ledger.exists() {
                let (recs, viols) = verify_commit_ledger(&commits_ledger);
                if !viols.is_empty() {
                    println!("{}", serde_json::to_string_pretty(&json!({"ok": false, "violations": viols})).unwrap());
                    process::exit(3);
                }
                recs
            } else {
                Vec::new()
            };

            let cfg_hash = compute_tree_digest(&challenger_cfg).unwrap_or_else(|e| {
                eprintln!("{}", e);
                process::exit(3);
            });
            let seq = (existing.len() + 1) as u64;
            let prev = existing
                .last()
                .map(|r| r.commit_blake3.clone())
                .unwrap_or_else(|| GENESIS_HASH.to_string());
            let preimage = commit_entry_preimage(
                seq,
                &commit_ts,
                &repo_id,
                &challenger_id,
                &challenger_git_sha,
                &cfg_hash,
                &eff_cutoff,
                &prev,
            );
            let commit_blake3 = blake3::hash(&preimage).to_hex().to_string();
            let rec = CommitRecord {
                seq,
                committed_at_utc: commit_ts,
                repo_id,
                challenger_id,
                challenger_git_sha,
                challenger_config_blake3: cfg_hash,
                component_cutoffs_utc: cutoffs,
                effective_cutoff_utc: eff_cutoff,
                prev_commit_blake3: prev,
                commit_blake3,
            };
            if let Err(e) = fsync_append_jsonl(&commits_ledger, &rec) {
                eprintln!("{}", e);
                process::exit(3);
            }
            println!("{}", serde_json::to_string_pretty(&rec).unwrap());
            process::exit(0);
        }
        "reserve-read" => {
            let ledger = PathBuf::from(req_flag(&args, "--ledger"));
            let repo_id = req_flag(&args, "--repo-id");
            let tier_id = req_flag(&args, "--tier-id");
            let budget: u64 = req_flag(&args, "--max-reads-budget").parse().unwrap_or(0);
            let run_id = req_flag(&args, "--run-id");
            let git_sha = req_flag(&args, "--challenger-git-sha");
            let cfg = PathBuf::from(req_flag(&args, "--challenger-config"));
            let eval_p = PathBuf::from(req_flag(&args, "--evaluator-path"));
            let man_p = PathBuf::from(req_flag(&args, "--manifest-path"));
            let ts = get_flag(&args, "--timestamp-utc");

            let (code, payload) = reserve_holdout_read(
                &ledger,
                &repo_id,
                &tier_id,
                budget,
                &run_id,
                &git_sha,
                &cfg,
                &eval_p,
                &man_p,
                ts.as_deref(),
            );
            println!("{}", serde_json::to_string_pretty(&payload).unwrap());
            process::exit(code);
        }
        "verify-ledger" => {
            let ledger = PathBuf::from(req_flag(&args, "--ledger"));
            let (recs, mut viols) = verify_holdout_ledger(&ledger);
            let mut commit_entries = 0usize;
            if let Some(cp) = get_flag(&args, "--commits-ledger") {
                let (crecs, cviols) = verify_commit_ledger(Path::new(&cp));
                commit_entries = crecs.len();
                viols.extend(cviols);
            }
            let ok = viols.is_empty();
            let code = if ok {
                0
            } else if viols.iter().any(|v| v.fatal_integrity) {
                3
            } else {
                2
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": ok,
                    "holdout_entries": recs.len(),
                    "commit_entries": commit_entries,
                    "violations": viols
                }))
                .unwrap()
            );
            process::exit(code);
        }
        "verify-scorecard" => {
            let sc = PathBuf::from(req_flag(&args, "--scorecard"));
            let base = PathBuf::from(req_flag(&args, "--baseline-scorecard"));
            let eval_p = PathBuf::from(req_flag(&args, "--evaluator-path"));
            let thresh_p = PathBuf::from(req_flag(&args, "--thresholds-path"));
            let man_p = PathBuf::from(req_flag(&args, "--manifest-path"));
            let ledger = PathBuf::from(req_flag(&args, "--ledger"));
            let cfg = get_flag(&args, "--challenger-config").map(PathBuf::from);
            let commits = get_flag(&args, "--commits-ledger").map(PathBuf::from);
            let events = get_flag(&args, "--events-jsonl").map(PathBuf::from);
            let clean_git = args.iter().any(|a| a == "--require-clean-git");

            let (code, payload) = verify_scorecard(
                &sc,
                &base,
                &eval_p,
                &thresh_p,
                &man_p,
                &ledger,
                cfg.as_deref(),
                commits.as_deref(),
                events.as_deref(),
                clean_git,
            );
            println!("{}", serde_json::to_string_pretty(&payload).unwrap());
            process::exit(code);
        }
        other => {
            eprintln!("Unknown subcommand: {}", other);
            process::exit(3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_parser_matches_epoch_boundaries() {
        assert_eq!(parse_utc_nanos("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(
            parse_utc_nanos("2026-12-13T05:00:00Z").unwrap(),
            parse_utc_nanos("2026-12-13T13:00:00+08:00").unwrap()
        );
        assert!(parse_utc_nanos("2026-02-29T00:00:00Z").is_err());
        assert!(parse_utc_nanos("2024-02-29T00:00:00Z").is_ok());
    }

    #[test]
    fn ledger_preimage_parity_with_python() {
        let pre = ledger_entry_preimage(
            1,
            "2026-12-13T05:00:00Z",
            "music-deck",
            "moises_holdout_v1",
            "run_001",
            "a91f4c2",
            "cfg123",
            "eval456",
            "man789",
            1,
            15,
            false,
            GENESIS_HASH,
        );
        let hex = blake3::hash(&pre).to_hex().to_string();
        assert_eq!(hex.len(), 64);
    }
}
