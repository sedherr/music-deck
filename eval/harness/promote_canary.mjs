#!/usr/bin/env node
// RFC-001 X1 — Immutable hard-negative canary promotion CLI.
// Appends a SHA-256 hash-chained record into eval/canaries/registry.jsonl without ever
// touching eval/manifests/holdout_v1.json or eval/holdout_access_ledger.jsonl.

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const root = process.cwd();
const args = process.argv.slice(2);
const getFlag = (name, fallback = null) => {
  const i = args.indexOf(name);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : fallback;
};

const VALID_CATEGORIES = new Set(["xrun", "beat_grid_miss", "taste_miss", "clap_bleed"]);
const category = getFlag("--category");
const id = getFlag("--id");
const summary = getFlag("--summary");
const artifact = getFlag("--artifact", null);
const registryPath = path.resolve(root, getFlag("--registry", "eval/canaries/registry.jsonl"));

if (!category || !VALID_CATEGORIES.has(category) || !id || !summary) {
  console.error(
    "Usage: node eval/harness/promote_canary.mjs --category xrun|beat_grid_miss|taste_miss|clap_bleed --id <slug> --summary <text> [--artifact <file>]"
  );
  process.exit(2);
}

fs.mkdirSync(path.dirname(registryPath), { recursive: true });
let prevHash = "0".repeat(64);
let seq = 1;
if (fs.existsSync(registryPath)) {
  const lines = fs
    .readFileSync(registryPath, "utf8")
    .split(/\r?\n/)
    .filter((l) => l.trim().length > 0);
  seq = lines.length + 1;
  if (lines.length > 0) {
    const last = JSON.parse(lines[lines.length - 1]);
    if (last.entry_sha256) prevHash = last.entry_sha256;
  }
}

let artifactSha256 = null;
if (artifact) {
  const absArt = path.resolve(root, artifact);
  if (!fs.existsSync(absArt)) {
    console.error(`Artifact not found: ${absArt}`);
    process.exit(2);
  }
  artifactSha256 = crypto.createHash("sha256").update(fs.readFileSync(absArt)).digest("hex");
}

const body = {
  seq,
  timestamp_utc: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"),
  category,
  id,
  summary,
  artifact: artifact ? path.relative(root, path.resolve(root, artifact)).replace(/\\/g, "/") : null,
  artifact_sha256: artifactSha256,
  prev_entry_sha256: prevHash,
};
const entrySha256 = crypto.createHash("sha256").update(JSON.stringify(body)).digest("hex");
const record = { ...body, entry_sha256: entrySha256 };

fs.appendFileSync(registryPath, JSON.stringify(record) + "\n", "utf8");
console.log(JSON.stringify(record, null, 2));
