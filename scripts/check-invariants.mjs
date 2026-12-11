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

// Normalised to LF so multi-line patterns behave the same on `core.autocrlf=true` checkouts.
const readText = (file) => fs.readFileSync(file, "utf8").replace(/\r\n/g, "\n");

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
  const raw = readText(file);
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
  const catalogSrc = stripRustCommentsAndTests(readText(catalogPath));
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
  const telemetrySrc = stripRustCommentsAndTests(readText(telemetryPath));
  if (!telemetrySrc.includes("paths::assert_writable")) {
    failures.push("[sqlite-wal] src-tauri/src/db/telemetry.rs must guard writes with paths::assert_writable.");
  }
  if (!telemetrySrc.includes("PRAGMA journal_mode=WAL")) {
    failures.push("[sqlite-wal] src-tauri/src/db/telemetry.rs must enable PRAGMA journal_mode=WAL.");
  }
}

// 3. Read-Only Media Archive Guard: every Rust fs write/delete/rename/copy/link (and every
// OpenOptions write flag) must be guarded *in its own function*: that function calls
// paths::assert_writable / assert_tag_writable / assert_move_destination, or calls a same-file
// helper that does, or it is a private helper whose every call site is in such a function.
// (The old file-level `includes("assert_writable")` let any new unguarded write pass once a
// file had one guard anywhere; red-team 2026-12-11.)
const fsWritePatterns = [
  { name: "File::create", re: /\bFile::create\s*\(/g },
  { name: "fs::write", re: /\bfs::write\s*\(/g },
  { name: "fs::remove_file", re: /\bfs::remove_file\s*\(/g },
  { name: "fs::remove_dir", re: /\bfs::remove_dir(?:_all)?\s*\(/g },
  { name: "fs::rename", re: /\bfs::rename\s*\(/g },
  { name: "fs::copy", re: /\bfs::copy\s*\(/g },
  { name: "fs::hard_link", re: /\bfs::hard_link\s*\(/g },
  { name: "OpenOptions write flag", re: /\.(?:write|append|create|create_new|truncate)\s*\(\s*true\s*\)/g },
];
const GUARD_RE = /\bassert_(?:writable|tag_writable|move_destination)\s*\(/;

/** Every `fn` with a body: name, whether it is `pub`, and its brace-balanced body span. */
function rustFns(src) {
  const out = [];
  const re = /^[ \t]*((?:pub(?:\([^)]*\))?\s+)?(?:(?:async|const|unsafe)\s+)*)fn\s+(\w+)[^{;]*\{/gm;
  for (let m = re.exec(src); m; m = re.exec(src)) {
    const open = m.index + m[0].length - 1;
    let depth = 0;
    let i = open;
    for (; i < src.length; i++) {
      if (src[i] === "{") depth++;
      else if (src[i] === "}" && --depth === 0) break;
    }
    out.push({ name: m[2], isPub: /\bpub\b/.test(m[1]), start: open, end: i, body: src.slice(open, i + 1) });
  }
  return out;
}

/** Innermost fn whose body contains `idx`. */
const fnAt = (fns, idx) =>
  fns.filter((f) => f.start <= idx && idx <= f.end).sort((a, b) => b.start - a.start)[0] ?? null;
const callRe = (name, flags = "") => new RegExp(`\\b${name}\\s*\\(`, flags);

// Crate-root modules that main.rs declares test-only (`#[cfg(test)] mod name;`). Their files are
// compiled into test builds only, so the write guard doesn't apply. Derived from main.rs, not a
// name list, so a file can't be exempted without really being test-only.
const testOnlyRootFiles = new Set(
  [...stripRustComments(readText(path.join(root, "src-tauri", "src", "main.rs"))).matchAll(/#\[cfg\(test\)\]\s*mod\s+(\w+)\s*;/g)].map(
    (m) => `src-tauri/src/${m[1]}.rs`,
  ),
);

for (const file of walk(path.join(root, "src-tauri", "src"), [".rs"])) {
  const rel = path.relative(root, file).replace(/\\/g, "/");
  if (testOnlyRootFiles.has(rel)) continue;
  // `foo/tests.rs` files are `#[cfg(test)] mod tests;` modules (checked below).
  if (rel.endsWith("/tests.rs")) continue;
  const src = stripRustCommentsAndTests(readText(file));
  if (src.includes("paths::assert_move_destination") && !rel.endsWith("/file_ops.rs")) {
    failures.push(`[move-only] Additive media publication is restricted to file_ops.rs: ${rel}`);
  }
  const fns = rustFns(src);
  const selfGuarded = fns.filter((f) => GUARD_RE.test(f.body)).map((f) => f.name);
  // Guarded directly, or through a same-file helper that guards (e.g. prepare_journal_dir).
  const guarded = (f) => selfGuarded.includes(f.name) || selfGuarded.some((n) => callRe(n).test(f.body));
  // A private helper is covered when every same-file call site sits in a guarded fn.
  const callersGuarded = (f) => {
    if (f.isPub) return false;
    const callers = [...src.matchAll(callRe(f.name, "g"))].map((m) => fnAt(fns, m.index)).filter((c) => c && c !== f);
    return callers.length > 0 && callers.every(guarded);
  };
  for (const { name, re } of fsWritePatterns) {
    for (const m of src.matchAll(re)) {
      const f = fnAt(fns, m.index);
      if (f && (guarded(f) || callersGuarded(f))) continue;
      failures.push(
        `[readonly-archive] Unguarded ${name} in ${rel} (fn ${f?.name ?? "<top level>"}). Validate the target with ` +
          "paths::assert_writable / assert_tag_writable / assert_move_destination in that fn or in every caller.",
      );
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
  if (!fs.existsSync(parent) || !/#\[cfg\(test\)\]\s*mod\s+tests\s*;/.test(stripRustComments(readText(parent)))) {
    failures.push(`[readonly-archive] ${rel} must be declared as #[cfg(test)] mod tests; in its mod.rs`);
  }
}
const taggerDir = path.join(root, "src-tauri", "src", "tagger");
if (fs.existsSync(taggerDir)) {
  const taggerMod = stripRustCommentsAndTests(readText(path.join(taggerDir, "mod.rs")));
  const writeFn = taggerMod.slice(taggerMod.indexOf("fn write_and_verify"));
  if (!/paths::assert_tag_writable\(/.test(writeFn.slice(0, 600))) {
    failures.push("[tag-in-place] tagger::write_and_verify must start with paths::assert_tag_writable.");
  }
  for (const file of walk(taggerDir, [".rs"])) {
    const rel = path.relative(root, file).replace(/\\/g, "/");
    if (rel.endsWith("/tests.rs")) continue;
    const src = stripRustCommentsAndTests(readText(file));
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
  const raw = readText(file);
  const stripped = rel.endsWith(".rs") ? stripRustCommentsAndTests(raw) : stripJsComments(raw);
  if (/127\.0\.0\.1:7700|localhost:7700/.test(stripped)) {
    failures.push(`[core-url] Hardcoded music-core URL in ${rel}. Use core_client::core_base() / MUSIC_CORE_URL.`);
  }
}

// 5. No Windows shell interpreter (`cmd /C`) in Rust backend (P0-1).
for (const file of walk(path.join(root, "src-tauri", "src"), [".rs"])) {
  const rel = path.relative(root, file).replace(/\\/g, "/");
  if (rel.endsWith("invariants_test.rs")) continue;
  const src = stripRustCommentsAndTests(readText(file));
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
