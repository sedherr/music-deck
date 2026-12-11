#!/usr/bin/env node
// Fails on any rustc warning in music-deck's own code, for the binary *and* the test build.
// `cargo test` only compiles with cfg(test), so dead code that only tests reach (and warnings in
// non-test-only cfg blocks) used to be invisible on PRs. CI runs this on Windows, macOS and Linux
// via `npm run check`, which covers the platform-gated audio/shell code too.

import { spawnSync } from "node:child_process";

const res = spawnSync(
  "cargo",
  ["check", "--manifest-path", "src-tauri/Cargo.toml", "--bins", "--tests", "--message-format", "short"],
  { encoding: "utf8", stdio: ["ignore", "inherit", "pipe"] },
);
if (res.error) {
  console.error(`check-rust-warnings: could not run cargo: ${res.error.message}`);
  process.exit(1);
}
const stderr = res.stderr ?? "";
if (res.status !== 0) {
  process.stderr.write(stderr);
  console.error(`check-rust-warnings: cargo check failed (exit ${res.status})`);
  process.exit(res.status ?? 1);
}
// `--message-format short` prints one `path:line:col: warning: ...` line per diagnostic; warnings
// from dependencies are capped by cargo and never reach this output.
const warnings = [...new Set(stderr.split(/\r?\n/).filter((l) => /^\S.*:\d+:\d+: warning\b/.test(l)))];
if (warnings.length) {
  console.error(`check-rust-warnings: ${warnings.length} warning(s) in music-deck:`);
  for (const w of warnings) console.error(`  - ${w}`);
  process.exit(1);
}
console.log("check-rust-warnings: PASS (cargo check --bins --tests, 0 warnings)");
