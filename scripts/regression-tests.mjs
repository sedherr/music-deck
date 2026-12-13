// Regression tests for bugs 2-6 in music-deck.
// Run with: node --test scripts/regression-tests.mjs

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import ts from "typescript";

const root = process.cwd();
// Normalized to LF: Windows CI checks files out with CRLF, and source-matching regexes use \n.
const read = (rel) => fs.readFileSync(path.join(root, rel), "utf8").replace(/\r\n/g, "\n");

const moduleUrls = new Map();
/**
 * Transpiles a DOM-free TS module to a data: URL. Relative imports are resolved the same way
 * (recursively), so pure modules may import other pure modules; type-only imports are erased.
 */
function pureModuleUrl(rel) {
  if (!moduleUrls.has(rel)) {
    const { outputText } = ts.transpileModule(read(rel), {
      compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
    });
    const linked = outputText.replace(/(\bfrom\s*|\bimport\s*)"(\.{1,2}\/[^"]+)"/g, (_, kw, spec) => {
      const target = path.posix.join(path.posix.dirname(rel), spec.endsWith(".ts") ? spec : `${spec}.ts`);
      return `${kw}"${pureModuleUrl(target)}"`;
    });
    moduleUrls.set(rel, `data:text/javascript;base64,${Buffer.from(linked).toString("base64")}`);
  }
  return moduleUrls.get(rel);
}
const loadPureModule = (rel) => import(pureModuleUrl(rel));

const loadPlaylistOps = () => loadPureModule("src/playlistOps.ts");

/**
 * The source between the first `start` and the next `end` after it. Fails loudly when either
 * marker is missing, so a rename or reorder can never turn a slice into "" (or the rest of the
 * file) and make the assertions on it pass vacuously.
 */
function sliceBetween(src, start, end) {
  const a = src.indexOf(start);
  assert.ok(a >= 0, `slice start marker not found: ${start}`);
  const b = src.indexOf(end, a + start.length);
  assert.ok(b > a, `slice end marker not found after start: ${end}`);
  return src.slice(a, b);
}

test("Explorer batches deduplicate and naturally order unknown track numbers last", async () => {
  const { explorerOrder } = await loadPlaylistOps();
  const meta = id => ({artist:"a",album_artist:null,album:"b",track_no:id === "tagged" ? 4 : null,title:id});
  assert.deepEqual(explorerOrder(["10", "2", "tagged", "2"], meta), ["tagged", "2", "10"]);
});

test("playing row uses the queue entry key, or just the first visible occurrence", async () => {
  const { playingRowIndex } = await loadPlaylistOps();
  const rows = ["one","two"].map(key => ({key, trackId:"same"}));
  assert.equal(playingRowIndex(rows,"same","two"),1);
  assert.equal(playingRowIndex(rows,"same",null),0);
});

test("Bug 2: Galaxy hover-autoplay has reliable audition default, Alt sync, hit radius >= 18px, and non-silent error handling", () => {
  const gv = read("src/views/GalaxyView.ts");
  const renderer = read("src/galaxy/renderer.ts");
  const engine = read("src-tauri/src/audio/engine.rs");

  // 1. Audition state persisted via uiPrefs and enabled by default so hover-autoplay works immediately.
  assert.match(gv, /uiPrefs\.load\(\)\.galaxyAudition/, "GalaxyView should initialize auditionLatched from uiPrefs.galaxyAudition");
  assert.match(gv, /e\.altKey/, "GalaxyView pointermove must sync e.altKey so Alt works even if WebView2 swallows keyup/blur");
  // 2. previewTrack .catch must clear previewingId and surface non-DAC errors via toast (no silent swallow).
  const previewCatch = sliceBetween(gv, "api.previewTrack(", "private stopPreviewNow");
  assert.match(previewCatch, /this\.previewingId\s*=\s*null/, "previewTrack catch must clear stale previewingId so retries work");
  assert.match(previewCatch, /toast\([^)]*"error"/, "previewTrack catch must toast actionable error when non-DAC failure occurs");
  // 3. Generous hit radius in pickStar (>= 18px).
  const radMatch = renderer.match(/let\s+bestScore\s*=\s*(\d+)\s*\*\s*\1/);
  assert.ok(radMatch && Number(radMatch[1]) >= 18, `Expected pickStar hit radius >= 18px, got ${radMatch?.[1]}`);
  // 4. Rust engine mixes preview audio during DJ Mode (radio_bus.is_some()) instead of silently dropping it.
  const radioRender = sliceBetween(engine, "if self.radio_bus.is_some() && matches!(kind, OutKind::SharedFloat)", "let produced = if self.tail_cycles > 0");
  assert.match(radioRender, /next_preview_frame/, "DJ Mode render path must mix Galaxy preview voice instead of dropping it");
});

test("Bug 3: Galaxy tracks lastPannedId and smoothly auto-pans on setActive(true) when track changed off-tab", () => {
  const gv = read("src/views/GalaxyView.ts");
  assert.match(gv, /\blastPannedId\b/, "GalaxyView must track lastPannedId");
  const setActiveBlock = sliceBetween(gv, "setActive(on: boolean)", "setSearchMatches(");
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
  const cmds = read("src-tauri/src/commands/events.rs");

  // SampleJarView: updateStagedLane & auto-play preview must not silently swallow errors
  assert.doesNotMatch(sj, /updateStagedLane\([^)]*\)\.catch\(\(\)\s*=>\s*\{\}\)/, "updateStagedLane must not silently swallow errors");
  assert.doesNotMatch(
    sj,
    /playLocalPackAudio\([^)]*\)\s*\.catch\(\(\)\s*=>\s*\{\}\)/s,
    "SampleJarView playLocalPackAudio must surface errors via toast",
  );

  // RadioView: every radioStop / radioDeckControl call (with or without `void`) must surface
  // failures through a toast, not an empty or missing .catch.
  const radioCalls = [...rv.matchAll(/(?<!typeof )api\.(?:radioStop|radioDeckControl)\(/g)].map((m) =>
    rv.slice(m.index, rv.indexOf("\n", m.index)),
  );
  assert.ok(radioCalls.length >= 2, "expected RadioView radioStop/radioDeckControl call sites");
  for (const call of radioCalls) {
    assert.match(call, /\.catch\(\(?\w*\)?\s*=>\s*toast\(/, `RadioView IPC call must .catch into a toast: ${call}`);
  }

  // Rust engine: stop_radio invalidates radio_gen so stale in-flight loads/replenishes drop cleanly
  const stopRadio = sliceBetween(engine, "fn stop_radio(&mut self)", "fn handle_radio_action");
  assert.match(stopRadio, /radio_gen\s*=\s*self\.radio_gen\.wrapping_add\(1\)/, "stop_radio must bump radio_gen");
  assert.match(stopRadio, /radio_replenishing\s*=\s*false/, "stop_radio must reset radio_replenishing");

  // Rust commands: RadioNeedReplenish failure must not strand radio_replenishing=true forever
  const replenishBlock = sliceBetween(cmds, "EngineEvent::RadioNeedReplenish", "EngineEvent::MediaKey");
  assert.match(replenishBlock, /Err\(/, "RadioNeedReplenish must handle planner errors instead of stranding radio_replenishing");
  assert.match(
    replenishBlock,
    /EngineCmd::RadioReplenishFailed\s*\{\s*gen\s*\}/,
    "a failed replenish must tell the engine (RadioReplenishFailed) so radio_replenishing is cleared",
  );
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
  // The capture element is the track list viewport or a browser column viewport, never a pooled row.
  assert.match(lv, /d\.captureEl\.setPointerCapture/, "Drag must capture pointer on a stable viewport, not recycled row");
  assert.match(lv, /captureEl: this\.viewport,/, "Table drags capture on the track list viewport");
  assert.match(lv, /this\.beginBrowserDrag\(e, vp,/, "Browser drags capture on the column viewport");
  assert.match(lv, /pointercancel/, "Drag must cancel on pointercancel");
  assert.match(lv, /lostpointercapture/, "Drag must cancel on lostpointercapture");
  assert.match(lv, /Reset to playlist order/, "Temporary playlist sort must offer 1-click reset to stored order");
  assert.match(lv, /destroy\s*\(\)/, "LibraryView must expose explicit destroy() lifecycle teardown");
  assert.match(lv, /revealInFileManager/, "Context menu must wire Open Containing Folder to revealInFileManager");
  assert.match(pm, /inspectTrackProperties/, "PropertiesModal must lazily probe track properties via IPC");
});

test("Playlist hardening: selected-only album sort, bottom append snap (duplicate-safe), serialized mutations, and consistent navigation", async () => {
  const {
    buildSelectedAlbumSortOrder,
    computeAppendSnapPlan,
    computeRangeBottomScrollTop,
  } = await loadPlaylistOps();

  const tracks = new Map([
    ["t1", { artist: "Boards of Canada", album_artist: null, album: "Geogaddi", track_no: 1, title: "Ready Lets Go" }],
    ["t2", { artist: "Boards of Canada", album_artist: null, album: "Geogaddi", track_no: 2, title: "Music Is Math" }],
    ["t3", { artist: "Boards of Canada", album_artist: null, album: "Geogaddi", track_no: 3, title: "Beware the Friendly Stranger" }],
    ["t_untagged", { artist: "Boards of Canada", album_artist: null, album: "Geogaddi", track_no: null, title: "Bonus" }],
    ["t_other", { artist: "Autechre", album_artist: null, album: "Amber", track_no: 1, title: "Foil" }],
  ]);
  const getTrack = (id) => (id ? tracks.get(id) ?? null : null);

  // 1. Contiguous selection sorted in-place; unselected entries outside selection are untouched.
  const entries = [
    { entry_id: "e0", track_id: "t3" }, // unselected, intentionally out of order at top
    { entry_id: "e1", track_id: "t3" }, // selected
    { entry_id: "e2", track_id: "t_untagged" }, // selected (null track_no must sort AFTER numbered tracks)
    { entry_id: "e3", track_id: "t1" }, // selected
    { entry_id: "e4", track_id: "t2" }, // selected
    { entry_id: "e5", track_id: "t_other" }, // unselected at bottom (alphabetically earlier artist!)
  ];
  const plan = buildSelectedAlbumSortOrder(entries, new Set(["e1", "e2", "e3", "e4"]), getTrack);
  assert.equal(plan.changed, true);
  assert.deepEqual(plan.slotIndices, [1, 2, 3, 4]);
  assert.deepEqual(plan.orderedEntryIds, ["e0", "e3", "e4", "e1", "e2", "e5"]);

  // 2. Already-ordered selection is a clean no-op (changed: false).
  const alreadyEntries = plan.orderedEntryIds.map((eid) => entries.find((e) => e.entry_id === eid));
  const noopPlan = buildSelectedAlbumSortOrder(alreadyEntries, new Set(["e1", "e2", "e3", "e4"]), getTrack);
  assert.equal(noopPlan.changed, false);

  // 3. Single or empty selection is a no-op.
  assert.equal(buildSelectedAlbumSortOrder(entries, new Set(["e1"]), getTrack).changed, false);
  assert.equal(buildSelectedAlbumSortOrder(entries, new Set(), getTrack).changed, false);

  // 4. Non-contiguous selection sorts only its exact slots, leaving intervening tracks fixed.
  const nonContig = buildSelectedAlbumSortOrder(
    [
      { entry_id: "a", track_id: "t3" }, // selected (slot 0)
      { entry_id: "b", track_id: "t_other" }, // unselected (slot 1)
      { entry_id: "c", track_id: "t1" }, // selected (slot 2)
    ],
    new Set(["a", "c"]),
    getTrack,
  );
  assert.equal(nonContig.changed, true);
  assert.deepEqual(nonContig.orderedEntryIds, ["c", "b", "a"]);

  // 5. Append snap matches by entry_id (NOT track_id), so earlier duplicates never hijack scroll.
  const rows = [
    { key: "old-e1", trackId: "t1" },
    { key: "old-e2", trackId: "t2" },
    { key: "new-e3", trackId: "t1" }, // duplicate track_id appended at bottom
    { key: "new-e4", trackId: "t2" },
  ];
  const resEntries = rows.map((r) => ({ entry_id: r.key, track_id: r.trackId }));
  const snap = computeAppendSnapPlan(rows, resEntries, 2);
  assert.deepEqual(snap.newEntryIds, ["new-e3", "new-e4"]);
  assert.deepEqual(snap.visibleIndices, [2, 3]);
  assert.equal(snap.firstVisibleIdx, 2);
  assert.equal(snap.lastVisibleIdx, 3);
  assert.equal(snap.hiddenByFilter, false);

  // 6. Filtered-out appended rows report hiddenByFilter: true.
  const hiddenSnap = computeAppendSnapPlan([{ key: "old-e1", trackId: "t1" }], resEntries, 2);
  assert.equal(hiddenSnap.hiddenByFilter, true);
  assert.equal(hiddenSnap.visibleIndices.length, 0);

  // 7. Range bottom scroll shows the entire appended block when it fits, or starts at first row when taller.
  assert.equal(computeRangeBottomScrollTop(98, 99, 26, 260), 100 * 26 - 260);
  assert.equal(computeRangeBottomScrollTop(50, 70, 26, 260), 50 * 26);

  // 8. LibraryView wiring invariants.
  const lv = read("src/views/LibraryView.ts");
  assert.match(lv, /playlistMutationChains/, "LibraryView must serialize playlist mutations per playlist to prevent stale-revision conflicts");
  assert.match(lv, /buildSelectedAlbumSortOrder/, "LibraryView must sort only highlighted tracks via buildSelectedAlbumSortOrder");
  assert.match(lv, /computeAppendSnapPlan/, "LibraryView must snap appended rows by entry_id via computeAppendSnapPlan");
  assert.doesNotMatch(lv, /Sort Playlist by Album \/ Track #/, "Context menu must not expose full-playlist album sort; only selected tracks");
  const appendFn = sliceBetween(lv, "async appendToCurrentPlaylist(", "private async loadRecentPlays(");
  assert.match(appendFn, /capabilities\.can_append/, "appendToCurrentPlaylist must verify capabilities.can_append");
  assert.match(appendFn, /this\.runPlaylistMutation\(/, "appendToCurrentPlaylist must route through serialized runPlaylistMutation");
  assert.doesNotMatch(appendFn, /snapToTrackInView/, "appendToCurrentPlaylist must not snap by track_id (breaks on duplicates)");
});

test("Settings target folder picker updates input and persists chosen directory", () => {
  const sd = read("src/views/SettingsDialog.ts");
  const pickBlock = sliceBetween(sd, '"#set-move-dest-pick"', '"#set-move-dest")?.addEventListener');
  assert.match(pickBlock, /inp\.value\s*=\s*picked/, "Folder picker must update #set-move-dest input value before refreshing preview");
  assert.match(pickBlock, /refreshMovePreview\(picked\)/, "Folder picker must pass picked folder directly to refreshMovePreview");
});

test("Explorer lookup uses full catalog path_index (raw + canonical) and omits noisy undo toast", () => {
  const cmds = read("src-tauri/src/commands/shell.rs");
  const lookupFn = sliceBetween(cmds, "fn lookup_catalog_id_by_path(", "pub fn resolve_shell_open_inner(");
  assert.match(lookupFn, /c\.path_index\(\)/, "lookup_catalog_id_by_path must use Catalog::path_index() so D:\\Music raw paths match catalog tracks");
  assert.match(lookupFn, /paths::compare_key\(/, "lookup_catalog_id_by_path must key paths like Catalog::path_index()");
  assert.match(read("src-tauri/src/db/catalog.rs"), /out\.insert\(paths::compare_key\(&path\), id\)/, "Catalog::path_index() keys by paths::compare_key");
  const mainTs = read("src/main.ts");
  const enqueueBlock = sliceBetween(mainTs, 'action === "enqueue"', "const handleShellOpen");
  assert.doesNotMatch(enqueueBlock, /undoToast:\s*true/, "Explorer enqueue must not pop up the undo toast banner");
  assert.match(mainTs, /semantic\|catalog\|sync/, "main.ts must react to semantic_updated WebSocket events");
  const drawerTs = read("src/views/LibraryDrawer.ts");
  assert.match(drawerTs, /store\.sub\("tracks-meta"[\s\S]*neighborCache\.clear\(\)/, "LibraryDrawer must clear neighborCache on tracks-meta updates");
});

test("v0.5.7 Bug B: Undo Last Move rescans Incoming and forgets stale move mappings", () => {
  const sd = read("src/views/SettingsDialog.ts");
  const undo = sliceBetween(sd, "const runUndoLastMove", "const refreshMovePreview");
  assert.match(undo, /store\.emit\("incoming"\)/, "undo success must trigger the same Incoming rescan as a move");
  assert.match(undo, /forgetMovedPaths\(res\.moved_pairs\)/, "undo must drop original->library path mappings");
});

test("v0.5.7 session restore: capture skips special sessions, caps the queue around the current track", async () => {
  const { captureSession, SESSION_QUEUE_CAP } = await loadPureModule("src/session.ts");
  const base = { source: { kind: "library" }, queue: ["a", "b"], entryKeys: [], queueIndex: 1, specialSession: false, now: 1 };
  assert.equal(captureSession({ ...base, nowPlayingId: null }), null, "first run / nothing played");
  assert.equal(captureSession({ ...base, nowPlayingId: "b", specialSession: true }), null, "Omakase/Auto DJ never saved");
  assert.equal(captureSession({ ...base, nowPlayingId: "scout_preview:x" }), null);
  const snap = captureSession({ ...base, nowPlayingId: "b" });
  assert.equal(snap.trackId, "b");
  assert.equal(snap.queueIndex, 1);
  assert.deepEqual(snap.entryKeys, [null, null]);
  // Out-of-sync index is repaired from the queue; unknown track becomes a one-item queue.
  assert.equal(captureSession({ ...base, nowPlayingId: "a", queueIndex: 5 }).queueIndex, 0);
  assert.deepEqual(captureSession({ ...base, nowPlayingId: "zzz" }).queue, ["zzz"]);
  const big = Array.from({ length: SESSION_QUEUE_CAP + 500 }, (_, i) => `t${i}`);
  const capped = captureSession({ ...base, queue: big, queueIndex: 4000, nowPlayingId: "t4000" });
  assert.equal(capped.queue.length, SESSION_QUEUE_CAP);
  assert.equal(capped.queue[capped.queueIndex], "t4000");
});

test("v0.5.7 session restore: parse rejects junk; plan falls back for missing tracks/playlists and honours entryKey", async () => {
  const { captureSession, parseSession, planSessionRestore } = await loadPureModule("src/session.ts");
  assert.equal(parseSession(null), null);
  assert.equal(parseSession({ version: 99 }), null);
  assert.equal(parseSession({ version: 1, source: { kind: "playlist" }, trackId: "a", queue: [] }), null);

  const snap = parseSession(JSON.parse(JSON.stringify(captureSession({
    source: { kind: "playlist", id: "pl1" },
    nowPlayingId: "dup",
    queue: ["x", "dup", "gone", "dup"],
    entryKeys: ["k0", "k1", "k2", "k3"],
    queueIndex: 3,
    specialSession: false,
    now: 1,
  }))));
  const all = { hasTrack: (id) => id !== "gone", hasPlaylist: (id) => id === "pl1" };
  const plan = planSessionRestore(snap, all);
  assert.deepEqual(plan.queue, ["x", "dup", "dup"], "missing tracks dropped");
  assert.equal(plan.queueIndex, 2, "second duplicate kept via its position/entryKey");
  assert.equal(plan.entryKey, "k3");
  assert.deepEqual(plan.source, { kind: "playlist", id: "pl1" });

  assert.equal(planSessionRestore(snap, { ...all, hasTrack: () => false }), null, "track gone -> Library, no selection");
  assert.deepEqual(planSessionRestore(snap, { ...all, hasPlaylist: () => false }).source, { kind: "library" });
  // Shifted queue: index no longer matches, entryKey disambiguates.
  const shifted = { ...snap, queueIndex: 0 };
  assert.equal(planSessionRestore(shifted, all).entryKey, "k3");
});

test("v0.5.7 session restore wiring: Play resumes a primed track via playTrack and boot restores after the catalog", () => {
  const store = read("src/store.ts");
  const toggle = sliceBetween(store, "export async function togglePlay", "export async function surpriseMe");
  assert.match(toggle, /store\.restorePending[\s\S]*jumpToQueueIndex\(store\.queueIndex\)/);
  const prime = sliceBetween(store, "export function primeRestoredSession", "\n}\n");
  assert.doesNotMatch(prime, /playTrack/, "restore must not start playback");
  const main = read("src/main.ts");
  assert.ok(main.indexOf("await loadLibrary();") < main.indexOf("library.restoreSession("), "restore after catalog load");
});

test("v0.5.7 session restore hardening: Auto DJ never saved, playlist ext items survive, Play never wedges", () => {
  const st = read("src/store.ts");
  assert.match(st, /specialSession: store\.ephemeralSession \|\|/, "Auto DJ / Omakase / stray engine queues are not saved");
  assert.match(st, /if \(s\.mode === "32f DJ"\) store\.ephemeralSession = true;/);
  assert.match(st, /ephemeralSession = true;\n  store\.omakase = \{/, "Surprise Me marks the session ephemeral");
  const playFrom = sliceBetween(st, "export async function playFrom", "export function enqueueAfterCurrent");
  assert.match(playFrom, /store\.ephemeralSession = false;/, "a real queue makes the session savable again");
  const next = sliceBetween(st, "export async function next", "export async function prev");
  assert.match(next, /store\.restorePending = false;/, "Next clears the restore state");
  const toggle = sliceBetween(st, "export async function togglePlay", "export async function surpriseMe");
  assert.match(toggle, /!store\.status\.track_id/, "Play retries the queue entry when the engine has nothing loaded");
  assert.match(st, /export async function seekTo/);
  const main = read("src/main.ts");
  assert.doesNotMatch(main, /api\.seek\(dragMs\)/, "scrubbing goes through seekTo (kept while a restore is pending)");
  assert.match(main, /seekAndPlay\(clipSelection\.startMs\)/);
  const lib = read("src/views/LibraryView.ts");
  const rs = sliceBetween(lib, "async restoreSession", "private snapToTrackInView");
  assert.ok(rs.indexOf("loadPlaylistDetail(savedPlaylist)") < rs.indexOf("planSessionRestore("), "playlist detail loads before planning");
  assert.match(rs, /store\.queue\.length > 0/, "an Explorer launch that already queued wins over the restore");
});

test("v0.5.7 free-space pre-flight: same-volume needs the largest file, cross-volume the total", async () => {
  const { moveSpaceShortfall, requiredMoveBytes, heldCompanions, FREE_SPACE_HEADROOM_BYTES: H } = await loadPureModule("src/moveOps.ts");
  const GB = 1024 ** 3;
  const x = (size_bytes, sameVolume) => ({ size_bytes, sameVolume });
  assert.equal(moveSpaceShortfall([x(GB, false), x(GB, false)], null), null, "unknown free space never warns");
  assert.equal(moveSpaceShortfall([], 0), null);
  assert.deepEqual(moveSpaceShortfall([x(GB, false), x(GB, false)], 1.5 * GB), { requiredBytes: 2 * GB, freeBytes: 1.5 * GB });
  assert.equal(moveSpaceShortfall([x(GB, true), x(GB, true)], 1.5 * GB), null, "same volume: one file at a time");
  assert.ok(moveSpaceShortfall([x(GB, true)], GB + H - 1), "headroom is enforced");
  // Mixed volumes (Gemini #14): one 10 MB cross-volume file + 50 GB same-volume files.
  assert.equal(requiredMoveBytes([x(50 * GB, true), x(10e6, false), x(GB, true)]), 50 * GB + 10e6);
  assert.equal(requiredMoveBytes([x(50 * GB, true), x(GB, true)]), 50 * GB, "unchecking the cross-volume file drops it");
  // Unchecking one track of a folder holds that folder's companions back (Gemini #9).
  const rows = [
    { source: "C:\\In\\Alb\\01.flac", is_companion: false, status: "ready" },
    { source: "C:\\In\\Alb\\02.flac", is_companion: false, status: "ready" },
    { source: "C:\\In\\Alb\\album.cue", is_companion: true, status: "ready" },
    { source: "C:\\In\\Other\\cover.jpg", is_companion: true, status: "ready" },
  ];
  assert.deepEqual([...heldCompanions(rows, new Set())], []);
  assert.deepEqual([...heldCompanions(rows, new Set([rows[1].source]))], [rows[2].source]);
  const rs = read("src-tauri/src/file_ops.rs");
  assert.match(rs, new RegExp(`FREE_SPACE_HEADROOM_BYTES: u64 = 256 \\* 1024 \\* 1024`), "TS/Rust headroom must match");
  assert.equal(H, 256 * 1024 * 1024);
});

test("v0.5.7 tagger: apply payload keeps only taggable, checked files and fields", async () => {
  const { selectedTagEdits, tagChangeKey, TAG_FIELD_LABELS } = await loadPureModule("src/tagOps.ts");
  const files = [
    { path: "a.flac", taggable: true, changes: [{ field: "title", current: "x", proposed: "A" }, { field: "album", current: null, proposed: "LP" }] },
    { path: "b.mp3", taggable: false, reason: "Tagging needs an ID upgrade (Step 2)", changes: [{ field: "title", current: null, proposed: "B" }] },
    { path: "c.flac", taggable: true, changes: [{ field: "title", current: null, proposed: "C" }] },
    { path: "d.flac", taggable: true, changes: [] },
  ];
  const edits = selectedTagEdits(files, new Set(["c.flac"]), new Set([tagChangeKey("a.flac", "album")]));
  assert.deepEqual(edits, [{ path: "a.flac", set: { title: "A" } }]);
  assert.equal(Object.keys(TAG_FIELD_LABELS).length, 17, "labels cover every Rust TagField");
  const rs = read("src-tauri/src/tagger/mod.rs");
  assert.match(rs, /pub const ALL: \[TagField; 17\]/);
});

test("v0.5.7 tagger: per-field checkbox keys survive an HTML attribute round trip", async () => {
  const { selectedTagEdits, tagChangeKey } = await loadPureModule("src/tagOps.ts");
  // The HTML tokenizer replaces U+0000 in attribute values with U+FFFD and normalizes CR/CRLF,
  // so a key holding either never matches the key we stored when the user unchecks the box.
  const paths = ["D:\\Music\\A\\01 x.flac", "/home/u/Music/a b.flac", "\\\\nas\\share\\c.mp3"];
  for (const p of paths) {
    const key = tagChangeKey(p, "title");
    assert.doesNotMatch(key, /[\u0000\r\uFFFD]/, `key for ${p} must be attribute-safe`);
    const attr = key.replace(/\u0000/g, "\uFFFD").replace(/\r\n?/g, "\n"); // what the parser hands back
    assert.equal(attr, key);
  }
  const files = [
    { path: paths[0], taggable: true, changes: [{ field: "title", current: "x", proposed: "A" }, { field: "genre", current: null, proposed: "IDM" }] },
  ];
  // Simulate the dialog: the excluded key is whatever came back from the DOM attribute.
  const fromDom = tagChangeKey(paths[0], "genre").replace(/\u0000/g, "\uFFFD");
  assert.deepEqual(selectedTagEdits(files, new Set(), new Set([fromDom])), [{ path: paths[0], set: { title: "A" } }]);
  assert.notEqual(tagChangeKey("a", "title"), tagChangeKey("a", "genre"));
  assert.notEqual(tagChangeKey("a:title", "genre"), tagChangeKey("a", "title:genre"), "keys stay unambiguous");
});

test("v0.5.7 tagger dialog: lengths floor like fmtDuration, playing path compare is case/separator-insensitive, no close mid-write", async () => {
  const { fmtTrackLength } = await loadPureModule("src/tagOps.ts");
  const { samePath } = await loadPureModule("src/pathKey.ts");
  assert.equal(fmtTrackLength(59_999), "0:59", "floored, never 0:60");
  assert.equal(fmtTrackLength(-5), "0:00");
  assert.equal(fmtTrackLength(null), "");
  assert.equal(fmtTrackLength(3_600_000), "60:00");
  assert.ok(samePath("D:/Music/A.flac", "d:\\music\\a.FLAC"));
  assert.ok(samePath("\\\\?\\D:\\Music\\a.flac", "D:\\Music\\a.flac"));
  assert.ok(samePath("\\\\?\\UNC\\NAS\\Share\\A.flac", "\\\\nas\\share\\a.flac"), "extended UNC matches plain UNC (was a bug)");
  assert.ok(!samePath("/home/u/A.flac", "/home/u/a.flac"), "POSIX paths stay case-sensitive");
  assert.match(read("src/views/TaggerDialog.ts"), /samePath\(p, path\)/, "playing-file check uses the canonical key");
  const dlg = read("src/views/TaggerDialog.ts");
  assert.match(dlg, /if \(this\.busy === WRITING && !force\) return;/, "close is refused while writing");
  assert.match(dlg, /session === this\.session/, "stale apply results never close a reopened dialog");
  assert.match(dlg, /store\.sub\("nowplaying"/);
});

test("v0.5.7 tagger wiring: Find Tags in the context menu and Incoming bar; token never persisted in localStorage/config", () => {
  const lib = read("src/views/LibraryView.ts");
  assert.match(lib, /"Find Tags…"/);
  assert.match(lib, /incoming-tag-btn/);
  const settings = read("src/views/SettingsDialog.ts");
  const section = sliceBetween(settings, "private appendTaggingSection", "private renderAudio");
  assert.match(section, /type="password"/);
  assert.doesNotMatch(section, /localStorage|saveConfigPatch|uiPrefs/, "token goes only to the OS credential store");
});

test("v0.5.7 tag undo banner: Find Tags offers Undo for earlier tag writes on the selected files, scoped to them", async () => {
  const { fmtAgo, undoBannerText } = await loadPureModule("src/tagOps.ts");
  const now = Date.parse("2026-12-11T12:00:00Z");
  assert.equal(fmtAgo("2026-12-11T11:59:30Z", now), "just now");
  assert.equal(fmtAgo("2026-12-11T11:55:00Z", now), "5 min ago");
  assert.equal(fmtAgo("2026-12-11T10:00:00+00:00", now), "2 h ago");
  assert.equal(fmtAgo("2026-12-10T12:00:00Z", now), "1 day ago");
  assert.equal(fmtAgo("2026-10-01T12:00:00Z", now), "on 2026-10-01");
  assert.equal(fmtAgo("garbage", now), "earlier");
  const c = { operation_id: "op", created_at: "2026-12-11T10:00:00Z", source: "musicbrainz", release_label: "Aphex Twin – SAW", paths: ["a", "b"], total_pending: 3 };
  assert.equal(undoBannerText(c, 3, now), "Tagged 2 h ago from MusicBrainz · Aphex Twin – SAW · 2 of 3 selected files");
  assert.equal(undoBannerText({ ...c, source: null, release_label: null, paths: ["a"] }, 1, now), "Tagged 2 h ago · 1 of 1 selected file");

  const api = read("src/api.ts");
  assert.match(api, /"tagger_undo", \{ operationId, pathsIn: paths \?\? null \}/, "undo can be scoped to the selection");
  assert.match(api, /"tagger_undo_candidates", \{ pathsIn: paths \}/);
  const dlg = read("src/views/TaggerDialog.ts");
  assert.match(dlg, /api\.taggerUndo\(cand\.operation_id, cand\.paths\)/, "banner undo touches only the selected files");
  assert.match(dlg, /void this\.loadUndoCandidates\(\);/, "candidates load when the dialog opens");
  assert.match(dlg, /act === "undo-prev" && !this\.busy/, "no undo while another action runs");
  assert.match(dlg, /release\.artist\} – \$\{release\.title\}/, "apply journals the release label");
  const main = read("src-tauri/src/main.rs");
  assert.match(main, /tagger::commands::tagger_undo_candidates/, "command is registered");
});

test("html.esc escapes markup and quotes; null/undefined become empty", async () => {
  const { esc } = await loadPureModule("src/html.ts");
  assert.equal(esc(`<a href="x">Tom & Jerry's</a>`), "&lt;a href=&quot;x&quot;&gt;Tom &amp; Jerry&#39;s&lt;/a&gt;");
  assert.equal(esc(null), "");
  assert.equal(esc(undefined), "");
  assert.equal(esc(0), "0");
  assert.equal(esc("&amp;"), "&amp;amp;", "escapes are not idempotent: never double-pass");
});

test("format: fmtTime / fmtRate / codecLabel keep their display contracts", async () => {
  const { fmtTime, fmtRate, codecLabel } = await loadPureModule("src/format.ts");
  assert.equal(fmtTime(null), "–:––");
  assert.equal(fmtTime(Number.NaN), "–:––");
  assert.equal(fmtTime(-5), "0:00");
  assert.equal(fmtTime(61_999), "1:01", "seconds are floored");
  assert.equal(fmtTime(3_725_000), "1:02:05");
  assert.equal(fmtRate(0), "–");
  assert.equal(fmtRate(44_100), "44.1 kHz");
  assert.equal(fmtRate(96_000), "96 kHz");
  assert.equal(codecLabel("pcm_s24le"), "WAV");
  assert.equal(codecLabel(null, "D:\\x\\song.flac"), "FLAC");
  assert.equal(codecLabel(undefined), "—");
});

test("libraryColumns: projected rows render missing entries, formats and playlist locators", async () => {
  const { COLS, formatOf, toPlaylistItemInput } = await loadPureModule("src/views/libraryColumns.ts");
  const col = (k) => COLS.find((c) => c.key === k);
  const track = { id: "flac_1", path: "D:\\M\\a.flac", codec: "flac", bit_depth: 24, sample_rate: 96000,
    title: "T", artist: "A", album: "B", track_no: 3, duration_ms: 61_000, cue_start_sample: null };
  assert.equal(formatOf(track), "FLAC 24/96");
  assert.equal(formatOf({ ...track, codec: null, bit_depth: null, sample_rate: 44100, path: "x.wav" }), "WAV 44.1");
  const missing = { key: "e1", trackId: null, track: null, entry: { resolution: "missing", display_name: "Gone", locator: "D:\\gone.flac", cue_locator: null }, ordinal: 4 };
  assert.equal(col("title").text(missing), "Gone");
  assert.equal(col("album").text(missing), "[Missing]");
  assert.equal(col("format").text(missing), "MISSING");
  assert.equal(col("track_no").text(missing), "5", "falls back to the playlist ordinal");
  assert.equal(col("duration").text({ key: "k", trackId: "flac_1", track }), "1:01");
  assert.deepEqual(toPlaylistItemInput(missing), { locator: "D:\\gone.flac", cue_locator: null, track_id_hint: null });
  assert.deepEqual(toPlaylistItemInput({ key: "k", trackId: "flac_1", track: { ...track, cue_start_sample: 0 } }),
    { locator: "D:\\M\\a.flac", cue_locator: "0", track_id_hint: "flac_1" });
  assert.equal(toPlaylistItemInput({ key: "k", trackId: null, track: null }), null);
});

test("pathKey mirrors Rust paths::compare_key on every shared fixture row", async () => {
  const { pathKey, parentKey, samePath } = await loadPureModule("src/pathKey.ts");
  const { rows } = JSON.parse(read("src-tauri/fixtures/path-keys.json"));
  assert.ok(rows.length >= 15);
  for (const { input, key } of rows) assert.equal(pathKey(input), key, `pathKey(${JSON.stringify(input)})`);
  assert.equal(parentKey("D:\\Music\\Album\\01.flac"), "d:/music/album");
  assert.equal(parentKey("/home/u/A/01.flac"), "/home/u/A");
  assert.ok(samePath("D:\\Music\\Étoile", "d:/MUSIC/ÉTOILE/"), "Unicode case + trailing separator");
  // Every TS path comparison goes through pathKey.ts: no hand-rolled lowercase path keys.
  for (const rel of ["src/store.ts", "src/moveOps.ts", "src/tagOps.ts", "src/views/LibraryView.ts", "src/views/SettingsDialog.ts"]) {
    assert.doesNotMatch(read(rel), /normalizePathKey|tagPathKey|parentDir\s*=/, `${rel} must use src/pathKey.ts`);
  }
});

test("moveOps.heldCompanions groups by canonical parent folder (case, separators, \\\\?\\)", async () => {
  const { heldCompanions } = await loadPureModule("src/moveOps.ts");
  const items = [
    { source: "D:\\In\\Alb\\01.flac", is_companion: false, status: "ready" },
    { source: "D:\\In\\Alb\\02.flac", is_companion: false, status: "ready" },
    { source: "\\\\?\\D:\\IN\\alb\\cover.jpg", is_companion: true, status: "ready" },
    { source: "D:/In/Other/x.cue", is_companion: true, status: "ready" },
  ];
  const held = heldCompanions(items, new Set(["D:\\In\\Alb\\02.flac"]));
  assert.deepEqual([...held], ["\\\\?\\D:\\IN\\alb\\cover.jpg"]);
});

test("Find Tags: written tags show on loaded tracks at once, and Undo puts the old values back", async () => {
  const { landedEdits, previousValues, reflectTagEdits, patchTrackFromTags } = await loadPureModule("src/tagOps.ts");
  const track = (path) => ({ id: path, path, title: "t", artist: "a", album: "x", album_artist: null, track_no: null, year: null, genre: null, label: null, catalog_number: null, discogs_release_id: null });
  const a = track("D:\\Music\\Ylia\\01.flac");
  const b = track("D:\\Music\\Ylia\\02.flac");
  const edits = [
    { path: "d:/music/ylia/01.flac", set: { date: "2023-05-12", track_number: "1/8", label: "Balmat", title: "Ame" } },
    { path: "D:\\Music\\Ylia\\02.flac", set: { date: "2023" } },
  ];
  const ok = { applied: 2, failed: 0, skipped: 0, changed_paths: [] };
  assert.equal(reflectTagEdits([a, b], landedEdits(edits, ok)), 2);
  assert.deepEqual([a.year, a.track_no, a.label, a.title, b.year], [2023, 1, "Balmat", "Ame", 2023]);
  assert.equal(reflectTagEdits([a, b], landedEdits(edits, ok)), 0, "already shown: no change, no re-render");

  // Partial run: only files listed in changed_paths are patched.
  const c = track("D:\\Music\\Ylia\\02.flac");
  const partial = { applied: 1, failed: 1, skipped: 0, changed_paths: ["D:\\Music\\Ylia\\01.flac"] };
  assert.deepEqual(landedEdits(edits, partial).map((e) => e.path), ["d:/music/ylia/01.flac"]);
  assert.equal(reflectTagEdits([c], landedEdits(edits, partial)), 0);
  assert.deepEqual(landedEdits(edits, { applied: 0, failed: 2, skipped: 0, changed_paths: [] }), []);

  // Undo: back to the preview's current values; a tag that was absent is cleared.
  const files = [{ path: "D:\\Music\\Ylia\\01.flac", changes: [
    { field: "date", current: null, proposed: "2023-05-12" },
    { field: "track_number", current: "1", proposed: "1/8" },
    { field: "label", current: null, proposed: "Balmat" },
    { field: "title", current: "Old", proposed: "Ame" },
  ] }];
  const undo = previousValues([edits[0]], files);
  reflectTagEdits([a], undo);
  assert.deepEqual([a.year, a.track_no, a.label, a.title], [null, 1, null, "Old"]);
  assert.equal(patchTrackFromTags(a, { style: "Ambient" }), false, "fields rows don't show are left to the rescan");

  // Undo on an untagged file: rows fall back like the scanner does, never to blank cells.
  const u = track("D:\\Music\\Broken\\no tags at all.wav");
  reflectTagEdits([u], [{ path: u.path, set: { title: null, artist: null, album: "" } }]);
  assert.deepEqual([u.title, u.artist, u.album], ["no tags at all", "Unknown Artist", "Broken"]);

  // CUE sub-tracks share one file: a file-level title / track number is not copied onto each of them.
  const cue1 = { ...track("D:\\Incoming\\Cue\\img.flac"), title: "Part One", track_no: 1, cue_start_sample: 0 };
  const cue2 = { ...track("D:\\Incoming\\Cue\\img.flac"), title: "Part Two", track_no: 2, cue_start_sample: 882000 };
  reflectTagEdits([cue1, cue2], [{ path: cue1.path, set: { title: "Whole", track_number: "1", album: "Cue LP" } }]);
  assert.deepEqual([cue1.title, cue2.title, cue1.track_no, cue2.track_no, cue2.album], ["Part One", "Part Two", 1, 2, "Cue LP"]);

  // Cached non-catalog (ext:) tracks are re-read after Apply and Undo, in place (ids stay valid).
  const cmds = read("src-tauri/src/tagger/commands.rs");
  assert.equal((cmds.match(/state\.reprobe_external_tracks\(&res\.changed_paths\);/g) || []).length, 2, "apply and undo re-read ext: tracks");
  const reprobe = read("src-tauri/src/commands/mod.rs").match(/pub fn reprobe_external_tracks[\s\S]*?\n    \}/)[0];
  assert.match(reprobe, /if fresh\.id == t\.id \{\s*\*t = fresh;/, "replaced in place, never removed");
});

// ---------------------------------------------------------------- v0.6.0 Library browser rework

const mkTrack = (o) => ({
  id: o.id, path: `Z:\\${o.id}.flac`, title: o.title ?? o.id, artist: o.artist ?? "A", album: o.album ?? "B",
  album_artist: o.album_artist ?? null, track_no: o.track_no ?? null, year: o.year ?? null, genre: null, scene: null,
  label: null, moniker: o.moniker ?? null, creator: null, script_variants_json: o.variants ?? null, play_count: 0,
});

test("v0.6.0 search: letter-spaced, decorated and full-width names match plain typing", async () => {
  const { compactText, scoreName } = await loadPureModule("src/browse.ts");
  assert.equal(compactText("t e l e p a t h テレパシー能力者"), "telepathテレパシー能力者");
  assert.equal(compactText("ＴＥＡＲＤＲＯＰＳ"), "teardrops");
  assert.equal(compactText("▒disease▒"), "disease");
  assert.ok(scoreName("t e l e p a t h テレパシー能力者", "telepath") >= 80, "prefix match on the compacted name");
  assert.equal(scoreName("Crystal Castles", "telepath"), 0);
  assert.ok(scoreName("Telepath", "telepath") > scoreName("7-Methoxy-β-Carboline: (Telepathine)", "telepath"));
});

test("v0.6.0 search: artists and their albums come back before loose track matches", async () => {
  const { buildSearchIndex, searchLibrary } = await loadPureModule("src/browse.ts");
  const tracks = [
    mkTrack({ id: "cc", title: "Telepath", artist: "Crystal Castles", album: "(III)" }),
    mkTrack({ id: "t1", title: "恋愛中", artist: "t e l e p a t h テレパシー能力者", album: "あなたの愛" }),
    mkTrack({ id: "t2", title: "新しいあなた", artist: "t e l e p a t h テレパシー能力者", album: "アマテラス" }),
  ];
  const res = searchLibrary(buildSearchIndex(tracks), "telepath");
  assert.equal(res.artists[0].key, "t e l e p a t h テレパシー能力者");
  assert.equal(res.artists[0].albums, 2);
  assert.deepEqual(new Set(res.albums.map((a) => a.label)), new Set(["あなたの愛", "アマテラス"]));
  assert.deepEqual(new Set(res.tracks.map((t) => t.id)), new Set(["cc", "t1", "t2"]), "letter-spaced artist tracks now match");
  assert.equal(searchLibrary(buildSearchIndex(tracks), "   ").artists.length, 0);
});

test("v0.6.0 browser: type-to-jump skips the All row, ignores decoration and cycles a repeated letter", async () => {
  const { typeaheadTarget, TypeAhead } = await loadPureModule("src/browse.ts");
  const labels = ["All artists", "--DLM", "▒disease▒", "Telepath", "t e l e p a t h テレパシー能力者", "Tim Hecker", "Zola"];
  assert.equal(typeaheadTarget(labels, "d", 0), 1);
  assert.equal(typeaheadTarget(labels, "di", 0), 2);
  assert.equal(typeaheadTarget(labels, "telepath", 0), 3);
  assert.equal(typeaheadTarget(labels, "telepathテ", 0), 4);
  assert.equal(typeaheadTarget(labels, "a", 0), -1, "the All row is never a target");
  assert.equal(typeaheadTarget(labels, "tt", 3), 4, "repeated letter moves to the next match");
  assert.equal(typeaheadTarget(labels, "t", 5), 3, "single letter on a match cycles and wraps");
  assert.equal(typeaheadTarget(labels, "z", 2), 6);
  const ta = new TypeAhead(900);
  assert.equal(ta.push("t", 0), "t");
  assert.equal(ta.push("e", 300), "te");
  assert.equal(ta.push("z", 2000), "z", "a pause starts a new query");
});

test("v0.6.0 paste: a mid-list insert snaps to the ids the backend reports, not the last rows", async () => {
  const { computeAppendSnapPlan } = await loadPlaylistOps();
  const rows = [{ key: "a" }, { key: "x" }, { key: "y" }, { key: "b" }];
  const entries = rows.map((r) => ({ entry_id: r.key }));
  const plan = computeAppendSnapPlan(rows, entries, 2, ["x", "y"]);
  assert.deepEqual(plan.newEntryIds, ["x", "y"]);
  assert.deepEqual(plan.visibleIndices, [1, 2]);
  assert.deepEqual(computeAppendSnapPlan(rows, entries, 2).newEntryIds, ["y", "b"], "plain append unchanged");
});

test("v0.6.0 browser wiring: library-wide browser, no snap to top, paste and clipboard keys", () => {
  const lib = read("src/views/LibraryView.ts");
  assert.match(lib, /private cascadeFiltersMain\(\): boolean \{\s*return this\.playlistSel === null \|\| this\.activeCrateId !== null;/);
  assert.match(lib, /const base: ProjectedRow\[\] = all\.map/, "browser columns are built from the whole library");
  assert.match(lib, /const same = keepScroll \|\| scope\[id\] === this\.cascadeScope\[id\];/, "columns keep scroll unless upstream changed");
  assert.match(lib, /typeaheadTarget\(list\.items\.map/);
  assert.match(lib, /e\.key\.toLowerCase\(\) === "c" \|\| e\.key\.toLowerCase\(\) === "x"/);
  assert.match(lib, /return \{ op: "append", items, before_entry_id: before \};/);
  assert.match(lib, /this\.resetForRailSource\(id, true\)/, "rail clicks keep the browser's picks");
  const main = read("src/main.ts");
  assert.match(main, /library\.browseTo\("album", entry\.hit\.artistKey, entry\.hit\.key\)/);
  assert.doesNotMatch(main, /function localSearch/);
});

test("v0.6.0 folding keeps kana voicing marks but drops Latin accents", async () => {
  const { foldText, typeaheadTarget } = await loadPureModule("src/browse.ts");
  assert.equal(foldText("Café Ñandú"), "cafe nandu");
  assert.notEqual(foldText("パ"), foldText("ハ"));
  assert.equal(typeaheadTarget(["All", "Burial", "Tim Hecker"], "hecker", 0), 2, "word-start fallback");
});

test("v0.6.0 search: a description puts Sounds Similar first; a name never does", async () => {
  const { buildSearchIndex, searchLibrary, prefersSoundSearch } = await loadPureModule("src/browse.ts");
  const idx = buildSearchIndex([
    mkTrack({ id: "cc", title: "Telepath", artist: "Crystal Castles", album: "(III)" }),
    mkTrack({ id: "t1", title: "恋愛中", artist: "t e l e p a t h テレパシー能力者", album: "あなたの愛" }),
    mkTrack({ id: "dj", title: "Night Drive", artist: "Burial", album: "Untrue" }),
  ]);
  const ask = (q) => prefersSoundSearch(q, searchLibrary(idx, q));
  assert.equal(ask("telepath"), false);
  assert.equal(ask("burial"), false);
  assert.equal(ask("warm dub techno with vinyl crackle"), true);
  assert.equal(ask("dreamy female vocals"), true);
  assert.equal(ask("ab"), false, "too short to judge");
  const main = read("src/main.ts");
  assert.match(main, /return soundFirst \? \[\.\.\.similar, \.\.\.names, \.\.\.local\] : \[\.\.\.names, \.\.\.local, \.\.\.similar\]/);
  assert.match(main, /if \(soundFirst\) sections\.push\(similar, names\);/, "render order matches entry order");
});


// ---------------------------------------------------------------- v0.6.0 red-team fixes (2026-12-12)

test("v0.6.0 red-team: folder companions stay when any audio in the folder cannot move", async () => {
  const { heldCompanions } = await loadPureModule("src/moveOps.ts");
  const row = (source, status, is_companion = false) => ({ source, status, is_companion });
  const items = [
    row("C:\\In\\Album\\01.flac", "conflict"),
    row("C:\\In\\Album\\02.flac", "ready"),
    row("C:\\In\\Album\\album.cue", "ready", true),
    row("C:\\In\\Other\\01.flac", "ready"),
    row("C:\\In\\Other\\cover.jpg", "ready", true),
  ];
  const held = heldCompanions(items, new Set());
  assert.ok(held.has("C:\\In\\Album\\album.cue"), "a conflicting sibling holds the cue back");
  assert.ok(!held.has("C:\\In\\Other\\cover.jpg"), "a fully movable folder keeps its companions");
});

test("v0.6.0 red-team: compilations have no single artist; exact track titles are names, not descriptions", async () => {
  const { buildSearchIndex, searchLibrary, prefersSoundSearch } = await loadPureModule("src/browse.ts");
  const idx = buildSearchIndex([
    mkTrack({ id: "c1", title: "Polygon Window", artist: "The Dice Man", album: "Artificial Intelligence", album_artist: "Various Artists" }),
    mkTrack({ id: "c2", title: "Spiritual High", artist: "Musicology", album: "Artificial Intelligence", album_artist: "Various Artists" }),
    mkTrack({ id: "s1", title: "Everything In Its Right Place", artist: "Radiohead", album: "Kid A" }),
    mkTrack({ id: "s2", title: "Idioteque", artist: "Radiohead", album: "Kid A" }),
  ]);
  const comp = searchLibrary(idx, "artificial intelligence").albums[0];
  assert.equal(comp.artistKey, null);
  assert.equal(comp.tracks, 2);
  assert.equal(searchLibrary(idx, "kid a").albums[0].artistKey, "Radiohead");
  const q = "Everything In Its Right Place";
  assert.equal(prefersSoundSearch(q, searchLibrary(idx, q)), false);
});

test("v0.6.0 red-team wiring: paste anchor resolved at run time, Ctrl+X removes what it copied, live re-key ids", () => {
  const lib = read("src/views/LibraryView.ts");
  assert.match(lib, /const resolved = typeof op === "function" \? op\(\) : op;/, "op built when its turn comes");
  assert.match(lib, /anchorCandidates\.find\(\(id\) => live\.has\(id\)\)/, "first surviving row after the focus");
  assert.match(lib, /if \(copied && e\.key\.toLowerCase\(\) === "x"\) void this\.removeRowsFromPlaylist\(rows\);/);
  assert.doesNotMatch(lib, /this\.selectSingle\(this\.focusedIndex\(\)\)/);
  assert.match(lib, /insertedIds: res\.inserted_entry_ids/);
  assert.match(lib, /if \(this\.suppressNextClick\) \{\s*this\.suppressNextClick = false;\s*return;\s*\}\s*const item = itemAt\(e\);/, "browser click after a drag is eaten");
  const store = read("src/store.ts");
  assert.match(store, /store\.restorePending = false;\s*store\.pendingSeek = null;\s*store\.queueIndex--;/, "prev() leaves the restored track");
  const cmds = read("src-tauri/src/commands/settings.rs") + read("src-tauri/src/commands/moves.rs");
  assert.match(cmds, /RESCAN_AGAIN\.store\(true, Ordering::SeqCst\);/, "a rescan asked for mid-scan is queued");
  assert.match(cmds, /Files left the library again[\s\S]{0,400}spawn_standalone_rescan\(app\.clone\(\)\);/, "Undo Last Move rescans");
  const scan = read("src-tauri/src/commands/settings.rs").match(/pub fn start_library_scan[\s\S]*?\n\}/)[0];
  assert.match(scan, /if crate::db::indexer::is_running\(\) \{[\s\S]{0,300}spawn_standalone_rescan\(app\);\s*return Ok\(\(\)\);/,
    "Scan during a running scan queues one more pass (a just-added folder is not missed)");
  assert.match(scan, /e\.contains\("already running"\)[\s\S]{0,300}spawn_standalone_rescan\(app\.clone\(\)\);\s*return;/,
    "losing the race to a background rescan is not reported as an error");
  assert.match(cmds, /impl Drop for WorkerGuard[\s\S]{0,200}RESCAN_WORKER\.store\(false/, "a panicking rescan never blocks later rescans");
  assert.match(read("src-tauri/src/file_ops.rs"), /let dir = fs::canonicalize\(&dir\)\.unwrap_or\(dir\);/, "junctions resolve before GetVolumePathNameW");
});

test("Smart Crates are library-wide saved filters: picks always saved, no playlist link, no status-bar duplicates", () => {
  const lib = read("src/views/LibraryView.ts");
  const iface = lib.match(/interface SmartCrate \{[\s\S]*?\n\}/)[0];
  assert.doesNotMatch(iface, /playlistId/, "a crate never records the open playlist");
  assert.match(lib, /private smartCrates: SmartCrate\[\] = loadSmartCrates\(\);/, "legacy crates are normalized on load");
  const loader = lib.match(/function loadSmartCrates[\s\S]*?\n\}/)[0];
  assert.doesNotMatch(loader, /playlistId/, "the v0.6.0 playlist link is dropped");
  assert.match(loader, /Array\.isArray\(stored\)[\s\S]*filter\(keepStoredCrate\)/, "malformed storage and empty legacy crates are skipped");
  const apply = lib.match(/private applySmartCrate\(crate: SmartCrate\) \{[\s\S]*?\n  \}/)[0];
  assert.match(apply, /this\.playlistSel = null;/, "opening a crate shows the Library");
  assert.doesNotMatch(apply, /loadPlaylistDetail/, "opening a crate never loads a playlist (the NOT_FOUND toast)");
  assert.match(lib, /facetSel: this\.facetSel,\s*artistMode: this\.artistMode,\s*artistSel: this\.artistSel,\s*albumMode: this\.albumMode,\s*albumSel: this\.albumSel,/,
    "browser picks are saved even while a playlist is open");
  assert.match(lib, /saveBtn\.disabled = !parts\.length;/, "Save needs a pick or a rule");
  assert.doesNotMatch(lib, /status-save-crate|status-browser-add|tracks in browser/, "status bar has no Save Crate button or browser pill");
});

test("engine mode never flips on a stray click; Standalone-with-music-core shows a way back", async () => {
  const dlg = read("src/views/SettingsDialog.ts");
  const toggle = dlg.match(/querySelectorAll<HTMLButtonElement>\("\[data-mode\]"\)\.forEach\(\(btn\) => \{[\s\S]*?\n    \}\);/)[0];
  assert.doesNotMatch(toggle, /saveConfigPatch/, "clicking a mode only previews it");
  assert.match(dlg, /#set-mode-confirm[\s\S]{0,600}this\.saveConfigPatch\(\{ mode \}\)/, "switching takes the explicit Use button");
  const save = dlg.match(/private async saveConfigPatch[\s\S]*?\n  \}/)[0];
  assert.doesNotMatch(save, /mode: "standalone"/, "a save never falls back to default settings");
  assert.match(save, /saveConfigPatchToDisk\(patch\)/, "Settings saves through the shared fresh-read helper");
  const helper = read("src/store.ts").match(/export async function saveConfigPatch[\s\S]*?\n\}/)[0];
  assert.match(helper, /const current = await api\.getAppConfig\(\);\s*const next = await api\.saveAppConfig\(\{ \.\.\.current\.config, \.\.\.patch \}\);/,
    "every save starts from the config as it is now, so backend-side edits are not reverted");
  for (const f of ["src/modeMismatch.ts", "src/views/OnboardingModal.ts"]) {
    const src = read(f);
    assert.doesNotMatch(src, /api\.saveAppConfig\(/, `${f} saves through the helper`);
    assert.doesNotMatch(src, /global_hotkeys: \{ previous: "F9"/, `${f} has no guessed-default config`);
  }

  const { isModeMismatch } = await loadPureModule("src/modeMismatchRule.ts");
  const cfg = (o) => ({ mode: "standalone", external_index_root: null, core_dir: null, core_url: null, ...o });
  assert.equal(isModeMismatch({ config: cfg({ external_index_root: "D:\\Idx" }), catalog_exists: false }), true);
  assert.equal(isModeMismatch({ config: cfg({ core_url: "http://x" }), catalog_exists: false }), true);
  assert.equal(isModeMismatch({ config: cfg({ external_index_root: "D:\\Idx" }), catalog_exists: true }), false, "a real local catalog is fine");
  assert.equal(isModeMismatch({ config: cfg({}), catalog_exists: false }), false, "plain Standalone (first run) is fine");
  assert.equal(isModeMismatch({ config: cfg({ mode: "external_core", core_dir: "C:\\core" }), catalog_exists: false }), false);
  assert.equal(isModeMismatch(null), false);
  assert.match(read("src/main.ts"), /mountModeMismatchNotice\(\);/, "notice is mounted at startup");
  assert.match(dlg, /if \(mode === "standalone"\) acknowledgeStandalone\(\);\s*const ok = await this\.saveConfigPatch/,
    "a deliberate Use Standalone does not pop the switch-back notice");
  assert.match(read("src/main.ts"), /prog\.phase === "done"[\s\S]{0,200}loadAppConfig\(\)/, "a finished scan refreshes catalog_exists");
});

test("legacy Smart Crates: empty playlist-linked v0.6.0 crates are dropped, others kept", async () => {
  const { keepStoredCrate } = await loadPureModule("src/smartCrateRule.ts");
  const base = { facetSel: null, artistSel: null, albumMode: "all", albumSel: null, bpmMin: null, bpmMax: null, camelotKey: null, unplayedOnly: false };
  assert.equal(keepStoredCrate({ ...base, playlistId: "pl1" }), false, "playlist link and nothing else: would show the whole library");
  assert.equal(keepStoredCrate({ ...base, playlistId: "pl1", bpmMin: 85 }), true, "a rule survives as a library filter");
  assert.equal(keepStoredCrate({ ...base, playlistId: "pl1", albumMode: "gems" }), true, "Unheard Gems counts");
  assert.equal(keepStoredCrate({ ...base, playlistId: null, facetSel: "Hip Hop" }), true);
  assert.equal(keepStoredCrate({ ...base }), true, "no link: kept as before");
  assert.equal(keepStoredCrate(null), false);
  assert.equal(keepStoredCrate("x"), false);
});

test("failed play clears stale transport state unless a restored session is pending", async () => {
  const { applyEngineStatus } = await loadPureModule("src/transportStatus.ts");
  const idleStatus = {
    playing: false,
    track_id: null,
    mode: "Shared",
    codec: null,
    lossless: false,
    sample_rate: null,
    bit_depth: null,
    channels: null,
    container: null,
    device: null,
    dac_locked: false,
    volume: 0.8,
    pitch: 0,
    position_ms: 0,
    duration_ms: null,
    note: null,
  };

  // After a failed play while track A was showing, engine publishes track_id: null -> clear bar.
  const active = {
    nowPlayingId: "track-a",
    ephemeralTrack: { id: "track-a", title: "A", artist: "X", album: "Y" },
    omakase: { sessionId: "s1", trackId: "track-a" },
    positionMs: 42_000,
    durationMs: 180_000,
    restorePending: false,
  };
  const diff = applyEngineStatus(active, idleStatus);
  assert.deepEqual(diff, { nowPlayingChanged: true, positionChanged: true });
  assert.equal(active.nowPlayingId, null);
  assert.equal(active.ephemeralTrack, null);
  assert.equal(active.omakase, null);
  assert.equal(active.positionMs, 0);
  assert.equal(active.durationMs, null);

  // Restored-but-unplayed track at startup must stay visible while engine is idle.
  const restored = {
    nowPlayingId: "restored-track",
    ephemeralTrack: null,
    omakase: null,
    positionMs: 0,
    durationMs: 210_000,
    restorePending: true,
  };
  const restoredDiff = applyEngineStatus(restored, idleStatus);
  assert.deepEqual(restoredDiff, { nowPlayingChanged: false, positionChanged: false });
  assert.equal(restored.nowPlayingId, "restored-track");
  assert.equal(restored.durationMs, 210_000);

  // store.ts wires audio://status through applyEngineStatus and emits nowplaying/position on clear.
  const storeSrc = read("src/store.ts");
  const statusHandler = sliceBetween(storeSrc, 'on("audio://status"', 'on("audio://position"');
  assert.match(statusHandler, /applyEngineStatus\(store,\s*s\)/);
  assert.match(statusHandler, /nowPlayingChanged[\s\S]*store\.emit\("nowplaying"\)/);
  assert.match(statusHandler, /positionChanged[\s\S]*store\.emit\("position"\)/);
});

test("RFC-001 Phase 1 binary IPC: MDPG v1 round-trip, 50k packed u32 burst, and LRU PagedWindowCache", async () => {
  const { decodeTrackWindowBin, encodeTrackWindowBin, encodeDenseSelectionBin, PagedWindowCache } =
    await loadPureModule("src/binaryPaging.ts");

  const sampleRows = [
    {
      denseId: 7,
      id: "trk_000007",
      title: "Merry Christmas Mr. Lawrence",
      artist: "坂本龍一",
      album: "1996",
      codec: "FLAC",
      musicalKey: "8A",
      path: "D:\\Music\\坂本龍一\\01.flac",
      durationMs: 284_000,
      trackNo: 1,
      year: 1996,
      sampleRate: 96_000,
      bitDepth: 24,
      channels: 2,
      playCount: 12,
      bpm: 108.5,
      dr: 11.2,
      rating: 5.0,
      tastePrior: 0.875,
      hasCue: true,
      hasAtlas: true,
    },
    {
      denseId: 8,
      id: "trk_000008",
      title: "Minimal Nulls",
      artist: "Unknown",
      album: "",
      codec: null,
      musicalKey: null,
      path: "D:\\Music\\02.wav",
      durationMs: null,
      trackNo: null,
      year: null,
      sampleRate: null,
      bitDepth: null,
      channels: null,
      playCount: 0,
      bpm: null,
      dr: null,
      rating: null,
      tastePrior: null,
      hasCue: false,
      hasAtlas: false,
    },
  ];

  const bin = encodeTrackWindowBin(sampleRows, 150_000);
  const decoded = decodeTrackWindowBin(bin);
  assert.equal(decoded.totalRows, 150_000);
  assert.equal(decoded.rows.length, 2);
  assert.deepEqual(decoded.rows[0], sampleRows[0]);
  assert.deepEqual(decoded.rows[1], sampleRows[1]);

  // 50,000 dense u32 track IDs pack into exactly 200,000 bytes (200 KB).
  const fiftyK = new Uint32Array(50_000);
  for (let i = 0; i < 50_000; i++) fiftyK[i] = i * 3;
  const packed = encodeDenseSelectionBin(fiftyK);
  assert.equal(packed.byteLength, 200_000);
  const dv = new DataView(packed.buffer, packed.byteOffset, packed.byteLength);
  assert.equal(dv.getUint32(0, true), 0);
  assert.equal(dv.getUint32(49_999 * 4, true), 49_999 * 3);

  // PagedWindowCache coalesces concurrent fetches, enforces LRU max pages, and drops stale projections.
  let fetches = 0;
  let notified = 0;
  const cache = new PagedWindowCache(
    2,
    2,
    async (offset, limit) => {
      fetches++;
      return encodeTrackWindowBin(
        Array.from({ length: limit }, (_, j) => ({
          ...sampleRows[1],
          denseId: offset + j,
          id: `trk_${offset + j}`,
          title: `Row ${offset + j}`,
        })),
        10,
      );
    },
    () => {
      notified++;
    },
  );
  cache.reset(1, 10);
  assert.equal(cache.getRow(0), null);
  const [p0a, p0b] = await Promise.all([cache.ensurePage(0), cache.ensurePage(0)]);
  assert.equal(fetches, 1, "concurrent fetches for same page must coalesce");
  assert.equal(p0a[0].id, "trk_0");
  assert.equal(p0b[1].id, "trk_1");
  assert.equal(cache.getRow(1)?.title, "Row 1");

  await cache.ensurePage(1);
  await cache.ensurePage(2);
  assert.equal(cache.getCachedPageCount(), 2, "LRU must evict oldest page when exceeding maxCachedPages");
  assert.equal(notified, 3);

  cache.reset(2, 10);
  assert.equal(cache.getCachedPageCount(), 0, "new projectionId must invalidate cached pages");
});
