// Regression tests for bugs 2-6 in music-deck.
// Run with: node --test scripts/regression-tests.mjs

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";

const root = process.cwd();
const read = (rel) => fs.readFileSync(path.join(root, rel), "utf8");

test("Bug 2: Galaxy hover-autoplay has reliable audition default, Alt sync, hit radius >= 18px, and non-silent error handling", () => {
  const gv = read("src/views/GalaxyView.ts");
  const renderer = read("src/galaxy/renderer.ts");
  const engine = read("src-tauri/src/audio/engine.rs");

  // 1. Audition state persisted via uiPrefs and enabled by default so hover-autoplay works immediately.
  assert.match(gv, /uiPrefs\.load\(\)\.galaxyAudition/, "GalaxyView should initialize auditionLatched from uiPrefs.galaxyAudition");
  assert.match(gv, /e\.altKey/, "GalaxyView pointermove must sync e.altKey so Alt works even if WebView2 swallows keyup/blur");
  // 2. previewTrack .catch must clear previewingId and surface non-DAC errors via toast (no silent swallow).
  const previewCatch = gv.slice(gv.indexOf("api.previewTrack("), gv.indexOf("private stopPreviewNow"));
  assert.match(previewCatch, /this\.previewingId\s*=\s*null/, "previewTrack catch must clear stale previewingId so retries work");
  assert.match(previewCatch, /toast\([^)]*"error"/, "previewTrack catch must toast actionable error when non-DAC failure occurs");
  // 3. Generous hit radius in pickStar (>= 18px).
  const radMatch = renderer.match(/let\s+bestScore\s*=\s*(\d+)\s*\*\s*\1/);
  assert.ok(radMatch && Number(radMatch[1]) >= 18, `Expected pickStar hit radius >= 18px, got ${radMatch?.[1]}`);
  // 4. Rust engine mixes preview audio during DJ Mode (radio_bus.is_some()) instead of silently dropping it.
  const radioRender = engine.slice(
    engine.indexOf("if self.radio_bus.is_some() && matches!(kind, OutKind::SharedFloat)"),
    engine.indexOf("let produced = if self.tail_cycles > 0"),
  );
  assert.match(radioRender, /next_preview_frame/, "DJ Mode render path must mix Galaxy preview voice instead of dropping it");
});

test("Bug 3: Galaxy tracks lastPannedId and smoothly auto-pans on setActive(true) when track changed off-tab", () => {
  const gv = read("src/views/GalaxyView.ts");
  assert.match(gv, /\blastPannedId\b/, "GalaxyView must track lastPannedId");
  const setActiveBlock = gv.slice(gv.indexOf("setActive(on: boolean)"), gv.indexOf("setSearchMatches("));
  assert.match(
    setActiveBlock,
    /panToPlayingIfNeeded|focusTrack\(/,
    "setActive(true) must pan to store.nowPlayingId if it changed while off-tab",
  );
});

test("Bug 4: Galaxy star breathing/scintillation frequencies are slowed ~4x for calm breathing", () => {
  const renderer = read("src/galaxy/renderer.ts");
  const slowM = renderer.match(/float\s+slow\s*=\s*sin\(uTime\s*\*\s*\(([0-9.]+)/);
  const fast1M = renderer.match(/float\s+fast1\s*=\s*sin\(uTime\s*\*\s*\(([0-9.]+)/);
  const fast2M = renderer.match(/float\s+fast2\s*=\s*cos\(uTime\s*\*\s*\(([0-9.]+)/);
  assert.ok(slowM && fast1M && fast2M, "Expected slow, fast1, fast2 shader wave declarations");
  assert.ok(Number(slowM[1]) <= 0.30, `slow freq base should be <= 0.30, got ${slowM[1]}`);
  assert.ok(Number(fast1M[1]) <= 0.70, `fast1 freq base should be <= 0.70, got ${fast1M[1]}`);
  assert.ok(Number(fast2M[1]) <= 0.55, `fast2 freq base should be <= 0.55, got ${fast2M[1]}`);
});

test("Bug 5: Sample Jar status text has clean human progress copy with no raw Job <id> hex prefix", () => {
  const sj = read("src/views/SampleJarView.ts");
  assert.doesNotMatch(sj, /Job\s+\$\{jobId/, "SampleJarView must not display raw Job <id> hex prefix in status text");
  assert.doesNotMatch(sj, /jobId\.slice\(/, "SampleJarView must not display sliced raw jobId in status text");
});

test("Bug 6: Broad sweep — no silent catches on SampleJar/Radio interactive actions and clean radio/telemetry transitions", () => {
  const sj = read("src/views/SampleJarView.ts");
  const rv = read("src/views/RadioView.ts");
  const engine = read("src-tauri/src/audio/engine.rs");
  const cmds = read("src-tauri/src/commands.rs");

  // SampleJarView: updateStagedLane & auto-play preview must not silently swallow errors
  assert.doesNotMatch(sj, /updateStagedLane\([^)]*\)\.catch\(\(\)\s*=>\s*\{\}\)/, "updateStagedLane must not silently swallow errors");
  assert.doesNotMatch(
    sj,
    /playLocalPackAudio\([^)]*\)\s*\.catch\(\(\)\s*=>\s*\{\}\)/s,
    "SampleJarView playLocalPackAudio must surface errors via toast",
  );

  // RadioView: radioStop and radioDeckControl calls must attach error handlers
  const unguardedRadioCalls = rv.match(/void\s+api\.(?:radioStop|radioDeckControl)\([^;]*\);/g) ?? [];
  for (const call of unguardedRadioCalls) {
    assert.match(call, /\.catch\(/, `Unguarded RadioView IPC call without .catch: ${call}`);
  }

  // Rust engine: stop_radio invalidates radio_gen so stale in-flight loads/replenishes drop cleanly
  const stopRadio = engine.slice(engine.indexOf("fn stop_radio(&mut self)"), engine.indexOf("fn handle_radio_action"));
  assert.match(stopRadio, /radio_gen\s*=\s*self\.radio_gen\.wrapping_add\(1\)/, "stop_radio must bump radio_gen");
  assert.match(stopRadio, /radio_replenishing\s*=\s*false/, "stop_radio must reset radio_replenishing");

  // Rust commands: RadioNeedReplenish failure must not strand radio_replenishing=true forever
  const replenishBlock = cmds.slice(cmds.indexOf("EngineEvent::RadioNeedReplenish"), cmds.indexOf("EngineEvent::MediaKey"));
  assert.match(replenishBlock, /Err\(/, "RadioNeedReplenish must handle planner errors instead of stranding radio_replenishing");
});

test("Track B: Cross-platform Cargo gating, standalone onboarding, Tier-2 opt-in gates, and configurable shortcuts", () => {
  const cargo = read("src-tauri/Cargo.toml");
  const settings = read("src/views/SettingsDialog.ts");
  const keymap = read("src/keymap.ts");
  const mainTs = read("src/main.ts");

  assert.match(cargo, /\[target\.'cfg\(windows\)'\.dependencies\][\s\S]*wasapi\s*=/, "wasapi must be gated under Windows target dependencies");
  assert.match(cargo, /\[target\.'cfg\(not\(windows\)\)'\.dependencies\][\s\S]*cpal\s*=/, "cpal must be declared for non-Windows audio output");
  assert.doesNotMatch(settings, /D:\\\\Music_Stems/, "SettingsDialog must not hardcode D:\\Music_Stems");
  assert.match(keymap, /findConflicts/, "keymap.ts must expose shortcut conflict detection");
  assert.match(mainTs, /mountTier2Gate/, "main.ts must mount calm Tier-2 opt-in gates");
  assert.match(mainTs, /OnboardingModal/, "main.ts must wire First-Run OnboardingModal");
});

test("Track B layout guard: .view must remain position:absolute inset:0 with no position:relative override", () => {
  const css = read("src/styles.css");
  const viewRules = [...css.matchAll(/(?:^|\n)\.view\s*\{([^}]*)\}/g)];
  assert.equal(viewRules.length, 1, `Expected exactly 1 .view {} rule in src/styles.css, found ${viewRules.length}`);
  assert.match(viewRules[0][1], /position:\s*absolute/, ".view must stay position: absolute");
  assert.match(viewRules[0][1], /inset:\s*0/, ".view must stay inset: 0");
});

test("Phase 3: playlist overlay, default order, projected-key multi-select, pointer-capture drag, lifecycle, and context menu", () => {
  const lv = read("src/views/LibraryView.ts");
  const tel = read("src-tauri/src/db/telemetry.rs");
  const pm = read("src/views/PropertiesModal.ts");

  assert.match(tel, /PRAGMA foreign_keys=ON/, "telemetry.rs must enforce PRAGMA foreign_keys=ON");
  assert.match(lv, /aria-multiselectable/, "LibraryView viewport must declare aria-multiselectable");
  assert.match(lv, /selectedKeys\s*=\s*new Set/, "LibraryView must track projected selectedKeys");
  assert.match(lv, /DRAG_THRESHOLD_PX\s*=\s*6/, "Drag threshold must be >= 6px");
  assert.match(lv, /this\.viewport\.setPointerCapture/, "Drag must capture pointer on stable viewport, not recycled row");
  assert.match(lv, /pointercancel/, "Drag must cancel on pointercancel");
  assert.match(lv, /lostpointercapture/, "Drag must cancel on lostpointercapture");
  assert.match(lv, /Reset to playlist order/, "Temporary playlist sort must offer 1-click reset to stored order");
  assert.match(lv, /destroy\s*\(\)/, "LibraryView must expose explicit destroy() lifecycle teardown");
  assert.match(lv, /revealInFileManager/, "Context menu must wire Open Containing Folder to revealInFileManager");
  assert.match(pm, /inspectTrackProperties/, "PropertiesModal must lazily probe track properties via IPC");
});
