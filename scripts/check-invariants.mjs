#!/usr/bin/env node
// Executable architectural invariant checks for music-deck.
// Replaces prose rules in AGENTS.md / handoffs with deterministic build-time checks.

import fs from "node:fs";
import path from "node:path";

const root = process.cwd();
const failures = [];

function walk(dir, exts) {
  const out = [];
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === "node_modules" || entry.name === "target" || entry.name === "dist" || entry.name === ".git") {
      continue;
    }
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...walk(full, exts));
    } else if (exts.some((ext) => entry.name.endsWith(ext))) {
      out.push(full);
    }
  }
  return out;
}

function stripJsComments(code) {
  return code
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/(^|[^:\\])\/\/.*$/gm, "$1");
}

function stripHtmlComments(code) {
  return code.replace(/<!--[\s\S]*?-->/g, "");
}

function stripRustComments(code) {
  return code.replace(/\/\*[\s\S]*?\*\//g, "").replace(/(^|[^:"\\])\/\/.*$/gm, "$1");
}

// Removes every `#[cfg(test)]` item (comments first, so a commented-out attribute counts for
// nothing): through the next `;` for `mod tests;`, else through the brace-balanced block that
// follows. Code after a test-only block stays visible to the checks (it used to be cut off).
function stripRustCommentsAndTests(code) {
  let src = stripRustComments(code);
  const attr = /#\[cfg\(test\)\]/g;
  let out = "";
  let pos = 0;
  for (let m = attr.exec(src); m; m = attr.exec(src)) {
    if (m.index < pos) continue;
    out += src.slice(pos, m.index);
    let i = m.index + m[0].length;
    while (i < src.length && src[i] !== "{" && src[i] !== ";") i++;
    if (src[i] === "{") {
      let depth = 0;
      for (; i < src.length; i++) {
        if (src[i] === "{") depth++;
        else if (src[i] === "}" && --depth === 0) break;
      }
    }
    pos = i + 1;
    attr.lastIndex = pos;
  }
  return out + src.slice(pos);
}

// 1. Single-Owner Hardware DAC Rule: no WebView <audio> or WebAudio APIs in frontend.
const forbiddenAudioPatterns = [
  { name: "<audio> tag", re: /<audio\b/i },
  { name: "new Audio()", re: /\bnew\s+Audio\s*\(/ },
  { name: "AudioContext", re: /\b(?:webkit)?AudioContext\b/ },
  { name: "HTMLAudioElement", re: /\bHTMLAudioElement\b/ },
  { name: 'createElement("audio")', re: /createElement\s*\(\s*["']audio["']\s*\)/i },
];

for (const file of [...walk(path.join(root, "src"), [".ts", ".tsx", ".js"]), path.join(root, "index.html")]) {
  if (!fs.existsSync(file)) continue;
  const raw = fs.readFileSync(file, "utf8");
  const stripped = file.endsWith(".html") ? stripHtmlComments(raw) : stripJsComments(raw);
  const rel = path.relative(root, file);
  for (const { name, re } of forbiddenAudioPatterns) {
    if (re.test(stripped)) {
      failures.push(`[single-dac-owner] Forbidden WebView audio API (${name}) in ${rel}. Route all playback/previews through Rust audio engine.`);
    }
  }
}

// 2. Single-Writer SQLite Rule: catalog.sqlite strictly read-only, telemetry.sqlite WAL + assert_writable.
const catalogPath = path.join(root, "src-tauri", "src", "db", "catalog.rs");
if (fs.existsSync(catalogPath)) {
  const catalogSrc = stripRustCommentsAndTests(fs.readFileSync(catalogPath, "utf8"));
  if (!catalogSrc.includes("SQLITE_OPEN_READ_ONLY")) {
    failures.push("[sqlite-readonly] src-tauri/src/db/catalog.rs must open catalog.sqlite with SQLITE_OPEN_READ_ONLY.");
  }
  if (!catalogSrc.includes('"query_only"')) {
    failures.push('[sqlite-readonly] src-tauri/src/db/catalog.rs must set PRAGMA query_only=true.');
  }
  if (catalogSrc.includes("SQLITE_OPEN_READ_WRITE") || catalogSrc.includes("SQLITE_OPEN_CREATE")) {
    failures.push("[sqlite-readonly] src-tauri/src/db/catalog.rs must never open catalog.sqlite read-write.");
  }
}

const telemetryPath = path.join(root, "src-tauri", "src", "db", "telemetry.rs");
if (fs.existsSync(telemetryPath)) {
  const telemetrySrc = stripRustCommentsAndTests(fs.readFileSync(telemetryPath, "utf8"));
  if (!telemetrySrc.includes("paths::assert_writable")) {
    failures.push("[sqlite-wal] src-tauri/src/db/telemetry.rs must guard writes with paths::assert_writable.");
  }
  if (!telemetrySrc.includes("PRAGMA journal_mode=WAL")) {
    failures.push("[sqlite-wal] src-tauri/src/db/telemetry.rs must enable PRAGMA journal_mode=WAL.");
  }
}

// 3. Read-Only Media Archive Guard: no unguarded fs writes/deletes/renames in Rust backend.
const fsWritePatterns = [
  { name: "File::create", re: /\bFile::create\s*\(/ },
  { name: "fs::write", re: /\bfs::write\s*\(/ },
  { name: "fs::remove_file", re: /\bfs::remove_file\s*\(/ },
  { name: "fs::remove_dir", re: /\bfs::remove_dir(?:_all)?\s*\(/ },
  { name: "fs::rename", re: /\bfs::rename\s*\(/ },
];

for (const file of walk(path.join(root, "src-tauri", "src"), [".rs"])) {
  const rel = path.relative(root, file).replace(/\\/g, "/");
  if (rel.endsWith("invariants_test.rs")) continue;
  // `foo/tests.rs` files are `#[cfg(test)] mod tests;` modules (checked below).
  if (rel.endsWith("/tests.rs")) continue;
  const src = stripRustCommentsAndTests(fs.readFileSync(file, "utf8"));
  if (src.includes("paths::assert_move_destination") && !rel.endsWith("/file_ops.rs")) {
    failures.push(`[move-only] Additive media publication is restricted to file_ops.rs: ${rel}`);
  }
  for (const { name, re } of fsWritePatterns) {
    if (re.test(src) && !src.includes("assert_writable")) {
      failures.push(`[readonly-archive] Unguarded ${name} in ${rel}. Validate target with paths::assert_writable first.`);
    }
  }
}

// 3b. Test-only module files must really be test-only, and in-place tag writes (auto-tagger,
// user decision 2026-12-11) must go through paths::assert_tag_writable and never rename/replace
// files (that would break the NTFS hardlinks into D:\\Music_Canonical).
for (const file of walk(path.join(root, "src-tauri", "src"), [".rs"])) {
  const rel = path.relative(root, file).replace(/\\/g, "/");
  if (!rel.endsWith("/tests.rs")) continue;
  const parent = path.join(path.dirname(file), "mod.rs");
  if (!fs.existsSync(parent) || !/#\[cfg\(test\)\]\s*mod\s+tests\s*;/.test(stripRustComments(fs.readFileSync(parent, "utf8")))) {
    failures.push(`[readonly-archive] ${rel} must be declared as #[cfg(test)] mod tests; in its mod.rs`);
  }
}
const taggerDir = path.join(root, "src-tauri", "src", "tagger");
if (fs.existsSync(taggerDir)) {
  const taggerMod = stripRustCommentsAndTests(fs.readFileSync(path.join(taggerDir, "mod.rs"), "utf8"));
  const writeFn = taggerMod.slice(taggerMod.indexOf("fn write_and_verify"));
  if (!/paths::assert_tag_writable\(/.test(writeFn.slice(0, 600))) {
    failures.push("[tag-in-place] tagger::write_and_verify must start with paths::assert_tag_writable.");
  }
  for (const file of walk(taggerDir, [".rs"])) {
    const rel = path.relative(root, file).replace(/\\/g, "/");
    if (rel.endsWith("/tests.rs")) continue;
    const src = stripRustCommentsAndTests(fs.readFileSync(file, "utf8"));
    if (/\.save_to_path\s*\(|\bfs::rename\s*\(/.test(src.replace(/fs::rename\(&tmp, &path\)/g, "") /* journal JSON commit, not media */)) {
      failures.push(`[tag-in-place] ${rel}: tag writes must edit through the open handle (no save_to_path / rename).`);
    }
  }
}

// 4. No hardcoded music-core URL outside core_client.rs DEFAULT_CORE_URL.
for (const file of [
  ...walk(path.join(root, "src"), [".ts", ".tsx", ".js"]),
  ...walk(path.join(root, "src-tauri", "src"), [".rs"]),
]) {
  const rel = path.relative(root, file).replace(/\\/g, "/");
  if (rel.endsWith("core_client.rs") || rel.endsWith("invariants_test.rs")) continue;
  const raw = fs.readFileSync(file, "utf8");
  const stripped = rel.endsWith(".rs") ? stripRustCommentsAndTests(raw) : stripJsComments(raw);
  if (/127\.0\.0\.1:7700|localhost:7700/.test(stripped)) {
    failures.push(`[core-url] Hardcoded music-core URL in ${rel}. Use core_client::core_base() / MUSIC_CORE_URL.`);
  }
}

// 5. No Windows shell interpreter (`cmd /C`) in Rust backend (P0-1).
for (const file of walk(path.join(root, "src-tauri", "src"), [".rs"])) {
  const rel = path.relative(root, file).replace(/\\/g, "/");
  if (rel.endsWith("invariants_test.rs")) continue;
  const src = stripRustCommentsAndTests(fs.readFileSync(file, "utf8"));
  if (/Command::new\s*\(\s*"cmd(?:\.exe)?"\s*\)/i.test(src)) {
    failures.push(`[no-shell-exec] Forbidden Command::new("cmd") in ${rel}. Use os_shell native Win32 Shell APIs.`);
  }
}

if (failures.length > 0) {
  console.error(`Invariant check failed (${failures.length}):`);
  for (const f of failures) console.error(`  - ${f}`);
  process.exit(1);
}

console.log("check-invariants: PASS (single-dac-owner, sqlite-readonly, sqlite-wal, readonly-archive, tag-in-place, core-url, no-shell-exec)");
