#!/usr/bin/env node
// Regenerates src/bindings/ from the Rust IPC types (docs/ipc-types-plan.md).
// The export config lives in src-tauri/src/ipc_bindings.rs; this only sets the update flag
// portably (npm scripts can't set env vars the same way on Windows and POSIX).
import { spawnSync } from "node:child_process";

const r = spawnSync("cargo", ["test", "--manifest-path", "src-tauri/Cargo.toml", "ipc_bindings::bindings_are_fresh", "--", "--exact"], {
  stdio: "inherit",
  env: { ...process.env, UPDATE_IPC_BINDINGS: "1" },
  shell: process.platform === "win32",
});
process.exit(r.status ?? 1);
