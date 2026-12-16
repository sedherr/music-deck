#!/usr/bin/env node
// RFC-001 M1/M4 — holdout_v1 Provisioning Scaffold & Contamination-Guarded Sealer.
//
// Usage:
//   node eval/harness/provision_holdout.mjs --init-dirs
//     Creates gitignored eval/holdout_v1_data/ dropbox + 200 internal curation query templates.
//   node eval/harness/provision_holdout.mjs --scan [--seal]
//     Scans eval/holdout_v1_data/, rejects contaminated pretraining sets (M1),
//     validates WAV/beat-grid/query counts, and writes eval/manifests/holdout_v1.json
//     (setting status="sealed" ONLY when --seal is passed and all 3 RFC-001 buckets meet minimums).

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const root = process.cwd();
const args = process.argv.slice(2);
const hasFlag = (f) => args.includes(f);
const getFlag = (f, fb = null) => {
  const i = args.indexOf(f);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : fb;
};

const dataDir = path.resolve(root, getFlag("--data-dir", "eval/holdout_v1_data"));
const manifestPath = path.resolve(root, getFlag("--manifest", "eval/manifests/holdout_v1.json"));
const manifestDir = path.dirname(manifestPath);

// M1 forbidden pretraining datasets (strictly demoted to regression smoke, never holdout_v1)
const FORBIDDEN_SOURCES = ["musdb18", "musdb18-hq", "harmonix", "giantsteps", "fma", "musiccaps"];

function sha256File(absPath) {
  return crypto.createHash("sha256").update(fs.readFileSync(absPath)).digest("hex");
}

function relFromManifest(absPath) {
  return path.relative(manifestDir, absPath).replace(/\\/g, "/");
}

function isContaminated(str) {
  const lower = String(str || "").toLowerCase();
  return FORBIDDEN_SOURCES.find((bad) => lower.includes(bad)) ?? null;
}

function build200InternalQueries() {
  const intents = [
    { group: "unheard_gems", keys: ["8A", "9A", "10A", "4A", "11A"], bpm: [118, 128], prompt: "Unheard 0-play tracks matching warm analog house groove" },
    { group: "harmonic_bridge", keys: ["7A", "8A", "8B", "9A"], bpm: [122, 132], prompt: "Smooth Camelot bridge from deep minimal into dub techno" },
    { group: "dry_percussion", keys: ["5A", "6A", "12A", "1A"], bpm: [124, 138], prompt: "Dry punchy kick and crisp percussive breakbeat without vocal clutter" },
    { group: "late_night_ambient", keys: ["2A", "3A", "10B", "11B"], bpm: [70, 105], prompt: "Sparse tape-saturated ambient texture for late-night closing" },
    { group: "sub_bass_weight", keys: ["4A", "5A", "9B", "6B"], bpm: [134, 145], prompt: "Heavy sub-bass UK garage / dubstep pressure with swung hats" },
    { group: "vocal_lead", keys: ["1B", "2B", "7B", "12B"], bpm: [108, 126], prompt: "Intimate soulful vocal phrasing over restrained Rhodes chords" },
    { group: "live_drummer_groove", keys: ["3B", "4B", "5B", "6A"], bpm: [92, 118], prompt: "Unquantized live acoustic drummer pocket with micro-timing swing" },
    { group: "high_energy_peak", keys: ["8A", "11A", "12A", "1A"], bpm: [128, 142], prompt: "Peak-hour hypnotic acid/electro drive with clean low-end separation" },
  ];
  const queries = [];
  for (let i = 0; i < 200; i++) {
    const spec = intents[i % intents.length];
    const variant = Math.floor(i / intents.length) + 1;
    const key = spec.keys[variant % spec.keys.length];
    const bpmLo = spec.bpm[0] + (variant % 5);
    const bpmHi = spec.bpm[1] + (variant % 5);
    queries.push({
      id: `q_int_${String(i + 1).padStart(3, "0")}`,
      split: "internal",
      group: spec.group,
      query_text: `${spec.prompt} (key ${key}, ${bpmLo}-${bpmHi} BPM, variant ${variant})`,
      filters: { camelot_key: key, bpm_min: bpmLo, bpm_max: bpmHi },
      pooled_judgments: {},
    });
  }
  return queries;
}

if (hasFlag("--init-dirs")) {
  const dirs = [
    path.join(dataDir, "stem_holdout"),
    path.join(dataDir, "harmonic_phase_holdout"),
    path.join(dataDir, "curation_query_suite"),
  ];
  for (const d of dirs) fs.mkdirSync(d, { recursive: true });

  const internalPath = path.join(dataDir, "curation_query_suite", "internal_200.json");
  if (!fs.existsSync(internalPath)) {
    fs.writeFileSync(internalPath, JSON.stringify({ queries: build200InternalQueries() }, null, 2) + "\n", "utf8");
  }
  const externalPath = path.join(dataDir, "curation_query_suite", "external_50_sealed.json");
  if (!fs.existsSync(externalPath)) {
    fs.writeFileSync(
      externalPath,
      JSON.stringify(
        {
          note: "Author 50 sealed externally written producer/listener queries with pooled_judgments { track_id: 0|1|2|3 }.",
          queries: [],
        },
        null,
        2
      ) + "\n",
      "utf8"
    );
  }
  const readmePath = path.join(dataDir, "README.md");
  fs.writeFileSync(
    readmePath,
    `# Private \`holdout_v1_data\` Dropbox (Gitignored — RFC-001 M1/M4)

Drop uncontaminated holdout assets here, then run:
\`\`\`powershell
node eval/harness/provision_holdout.mjs --scan
node eval/harness/provision_holdout.mjs --scan --seal
\`\`\`

## 1. \`stem_holdout/<track_id>/\` (>= 15 private post-cutoff DAW multitracks + MoisesDB held-out split)
Each track folder must contain sample-aligned WAV/FLAC files:
- \`vocals.wav\`
- \`drums.wav\`
- \`bass.wav\`
- \`other.wav\`
- \`mix.wav\` (optional; if omitted, harness sums the 4 dry stems)
- \`meta.json\` (required: \`{ "source": "private_daw_2026" | "moisesdb_heldout", "bpm": 124, "camelot_key": "8A" }\`)

## 2. \`harmonic_phase_holdout/<track_id>/\`
- \`audio.wav\` (or \`.flac\`)
- \`ground_truth.json\`: \`{ "source": "private_daw_midi", "nominal_bpm": 120.0, "camelot_key": "8A", "unquantized_live_drummer": true, "beats_sec": [0.25, 0.75, ...] }\`

## 3. \`curation_query_suite/\`
- \`internal_200.json\` (pre-scaffolded 200 queries — populate \`pooled_judgments\`)
- \`external_50_sealed.json\` (50 sealed externally authored queries)

**Contamination Guard (M1):** Never place \`MUSDB18-HQ\`, \`Harmonix\`, \`GiantSteps\`, \`FMA\`, or \`MusicCaps\` here — the sealer rejects them automatically.
`,
    "utf8"
  );
  console.log(JSON.stringify({ status: "initialized", data_dir: dataDir, internal_queries_seeded: 200 }, null, 2));
  process.exit(0);
}

if (hasFlag("--scan")) {
  const seal = hasFlag("--seal");
  const errors = [];

  // 1. Scan stem_holdout (P1: require explicit provenance + non-empty audio + both MoisesDB & >=15 private DAW)
  const stemTracks = [];
  let dawTrackCount = 0;
  let moisesTrackCount = 0;
  const stemDir = path.join(dataDir, "stem_holdout");
  if (fs.existsSync(stemDir)) {
    for (const entry of fs.readdirSync(stemDir, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const tDir = path.join(stemDir, entry.name);
      const findAudio = (stem) => {
        for (const ext of [".wav", ".flac"]) {
          const p = path.join(tDir, `${stem}${ext}`);
          if (fs.existsSync(p) && fs.statSync(p).size > 44) return p;
        }
        return null;
      };
      const vocals = findAudio("vocals");
      const drums = findAudio("drums");
      const bass = findAudio("bass");
      const other = findAudio("other");
      const mix = findAudio("mix");
      const metaPath = path.join(tDir, "meta.json");
      if (!fs.existsSync(metaPath)) {
        errors.push(`stem_holdout/${entry.name} missing required meta.json provenance`);
        continue;
      }
      const meta = JSON.parse(fs.readFileSync(metaPath, "utf8"));
      const source = String(meta.source || "").trim();
      const origin = String(meta.origin || "").trim();
      const bad = isContaminated(entry.name) || isContaminated(source) || isContaminated(origin);
      if (bad) {
        errors.push(`M1 contamination rejected in stem_holdout/${entry.name}: matches '${bad}'`);
        continue;
      }
      if (source !== "private_daw_2026" && source !== "public_post_cutoff_2026" && source !== "moisesdb_heldout") {
        errors.push(`stem_holdout/${entry.name} invalid meta.source '${source}' (must be 'private_daw_2026', 'public_post_cutoff_2026', or 'moisesdb_heldout')`);
        continue;
      }
      if (!vocals || !drums || !bass || !other) {
        errors.push(`stem_holdout/${entry.name} missing non-empty vocals/drums/bass/other audio files`);
        continue;
      }
      if (source === "private_daw_2026" || source === "public_post_cutoff_2026") dawTrackCount++;
      if (source === "moisesdb_heldout") moisesTrackCount++;
      stemTracks.push({
        id: entry.name,
        source,
        vocals: relFromManifest(vocals),
        drums: relFromManifest(drums),
        bass: relFromManifest(bass),
        other: relFromManifest(other),
        ...(mix ? { mix: relFromManifest(mix) } : {}),
        sha256: {
          vocals: sha256File(vocals),
          drums: sha256File(drums),
          bass: sha256File(bass),
          other: sha256File(other),
          ...(mix ? { mix: sha256File(mix) } : {}),
        },
      });
    }
  }

  // 2. Scan harmonic_phase_holdout (require non-empty audio + >=64 beats on unquantized live drummer)
  const phaseTracks = [];
  let liveDrummer16BarCount = 0;
  const phaseDir = path.join(dataDir, "harmonic_phase_holdout");
  if (fs.existsSync(phaseDir)) {
    for (const entry of fs.readdirSync(phaseDir, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const tDir = path.join(phaseDir, entry.name);
      const gtPath = path.join(tDir, "ground_truth.json");
      const audio = [".wav", ".flac"]
        .map((e) => path.join(tDir, `audio${e}`))
        .find((p) => fs.existsSync(p) && fs.statSync(p).size > 44);
      if (!audio || !fs.existsSync(gtPath)) {
        errors.push(`harmonic_phase_holdout/${entry.name} requires non-empty audio.(wav|flac) and ground_truth.json`);
        continue;
      }
      const gt = JSON.parse(fs.readFileSync(gtPath, "utf8"));
      const bad = isContaminated(entry.name) || isContaminated(gt.source);
      if (bad) {
        errors.push(`M1 contamination rejected in harmonic_phase_holdout/${entry.name}: matches '${bad}'`);
        continue;
      }
      const beats = Array.isArray(gt.beats_sec) ? gt.beats_sec.filter((x) => typeof x === "number" && Number.isFinite(x)) : [];
      if (beats.length === 0) {
        errors.push(`harmonic_phase_holdout/${entry.name} has empty beats_sec`);
        continue;
      }
      const isLive = Boolean(gt.unquantized_live_drummer);
      if (isLive && beats.length >= 64) liveDrummer16BarCount++;
      phaseTracks.push({
        id: entry.name,
        source: gt.source ?? "private_daw_midi",
        audio: relFromManifest(audio),
        audio_sha256: sha256File(audio),
        nominal_bpm: gt.nominal_bpm ?? 120.0,
        camelot_key: gt.camelot_key ?? null,
        unquantized_live_drummer: isLive,
        beats_sec: beats,
      });
    }
  }

  // 3. Scan curation_query_suite (P2: validate distinct IDs per split + 0..3 relevance scale; keep payloads private)
  const suiteDir = path.join(dataDir, "curation_query_suite");
  const seenIds = new Set();
  let internalValid = 0;
  let externalValid = 0;
  let judgedValid = 0;
  const suiteFiles = {};
  for (const [split, fname] of [
    ["internal", "internal_200.json"],
    ["external", "external_50_sealed.json"],
  ]) {
    const p = path.join(suiteDir, fname);
    if (!fs.existsSync(p)) continue;
    suiteFiles[split] = { path: relFromManifest(p), sha256: sha256File(p) };
    const obj = JSON.parse(fs.readFileSync(p, "utf8"));
    for (const q of obj.queries ?? []) {
      const qid = typeof q?.id === "string" ? q.id.trim() : "";
      const qtext = typeof q?.query_text === "string" ? q.query_text.trim() : "";
      if (!qid || !qtext || seenIds.has(qid)) {
        errors.push(`curation_query_suite/${fname}: invalid or duplicate query id '${qid}'`);
        continue;
      }
      seenIds.add(qid);
      if (split === "internal") internalValid++;
      else externalValid++;
      const j = q.pooled_judgments;
      if (j && typeof j === "object" && Object.keys(j).length > 0) {
        const allValidScores = Object.values(j).every((v) => Number.isInteger(v) && v >= 0 && v <= 3);
        if (allValidScores) judgedValid++;
        else errors.push(`curation_query_suite/${fname}/${qid}: relevance scores must be integers in 0..3`);
      }
    }
  }

  const readyToSeal =
    errors.length === 0 &&
    dawTrackCount >= 15 &&
    moisesTrackCount >= 1 &&
    liveDrummer16BarCount >= 1 &&
    internalValid >= 200 &&
    externalValid >= 50 &&
    judgedValid >= 250;

  if (seal && !readyToSeal) {
    console.error(
      JSON.stringify(
        {
          status: "cannot_seal",
          reason: "RFC-001 holdout_v1 minimums not met",
          counts: {
            stem_tracks_private_daw: `${dawTrackCount}/15`,
            stem_tracks_moisesdb_heldout: `${moisesTrackCount}/1`,
            harmonic_phase_16bar_live_drummer: `${liveDrummer16BarCount}/1`,
            curation_queries_internal: `${internalValid}/200`,
            curation_queries_external: `${externalValid}/50`,
            curation_queries_judged: `${judgedValid}/250`,
          },
          errors,
        },
        null,
        2
      )
    );
    process.exit(2);
  }

  const manifest = {
    manifest_version: "holdout-v1",
    status: seal && readyToSeal ? "sealed" : "unprovisioned_awaiting_slice_5b",
    tier_id: "holdout_v1",
    max_reads_budget: 15,
    required_assets: {
      stem_holdout: {
        description: "Uncontaminated MoisesDB held-out split + 15 private post-cutoff DAW-rendered multitracks (V, D, B, Other)",
        status: dawTrackCount >= 15 && moisesTrackCount >= 1 ? "provisioned" : "pending",
        tracks: stemTracks,
      },
      harmonic_phase_holdout: {
        description: "DAW MIDI beat-grids, micro-timing swing offsets, unquantized 16-bar live drummer tracks, and human-verified Camelot key maps",
        status: liveDrummer16BarCount >= 1 ? "provisioned" : "pending",
        tracks: phaseTracks,
      },
      curation_query_suite: {
        description: "250-query Listener/Producer Curation Suite (200 internal + 50 sealed external) with pooled multi-system relevance judgments (payloads kept private in gitignored dropbox)",
        status: internalValid >= 200 && externalValid >= 50 && judgedValid >= 250 ? "provisioned" : "pending",
        suite_files: seal && readyToSeal ? suiteFiles : {},
      },
    },
  };

  if (seal && readyToSeal) {
    fs.writeFileSync(manifestPath, JSON.stringify(manifest, null, 2) + "\n", "utf8");
  }

  console.log(
    JSON.stringify(
      {
        status: seal && readyToSeal ? "sealed" : "scan_only_not_sealed",
        ready_to_seal: readyToSeal,
        counts: {
          stem_tracks_private_daw: dawTrackCount,
          stem_tracks_moisesdb_heldout: moisesTrackCount,
          harmonic_phase_16bar_live_drummer: liveDrummer16BarCount,
          curation_queries_internal: internalValid,
          curation_queries_external: externalValid,
          curation_queries_judged: judgedValid,
        },
        errors,
      },
      null,
      2
    )
  );
  process.exit(0);
}

console.error("Usage: node eval/harness/provision_holdout.mjs (--init-dirs | --scan [--seal])");
process.exit(2);
