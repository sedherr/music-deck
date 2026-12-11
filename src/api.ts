// Typed Tauri IPC wrappers.
//
// Inside Tauri every call goes to the Rust backend (which owns the DAC — there is no
// <audio> / AudioContext anywhere in this frontend). In a plain browser (`npm run dev`
// without Tauri) a deterministic preview backend stands in so the UI can be developed
// and reviewed; it simulates transport state only and never produces sound.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export const IS_TAURI = "__TAURI_INTERNALS__" in window;

export type Stars = number;

export interface Track {
  id: string;
  path: string;
  title: string;
  artist: string;
  album: string;
  album_artist: string | null;
  track_no: number | null;
  year: number | null;
  genre: string | null;
  scene: string | null;
  label: string | null;
  moniker: string | null;
  creator: string | null;
  duration_ms: number | null;
  sample_rate: number | null;
  bit_depth: number | null;
  channels: number | null;
  codec: string | null;
  bpm: number | null;
  musical_key: string | null;
  dr: number | null;
  rg_track_gain: number | null;
  rg_track_peak: number | null;
  cue_start_sample: number | null;
  cue_end_sample: number | null;
  script_variants_json: string | null;
  atlas_id: number | null;
  atlas_uv: [number, number, number, number] | null;
  taste_prior: number | null;
  release_id: string | null;
  nearest_neg_pole_sim: number | null;
  catalog_number: string | null;
  discogs_release_id: number | null;
  play_count: number;
  rating: Stars | null;
}

export interface UmapPoint {
  id: string;
  x: number;
  y: number;
  z: number;
}

export type OutputMode = "Shared" | "Bit-Perfect" | "DSP Pitch" | "32f DJ";

export type RadioCrateType = "none" | "scene" | "label" | "cohort";

export interface RadioParams {
  station: string;
  crate_type: string; // RadioCrateType
  crate_value: string | null;
  seed_track_id: string | null;
  seed_query: string | null;
  screw_bias_pct: number;
  arc_drift: number;
  anchor_gravity: number;
  unheard_ratio: number;
  bumper_mode: string;
  auto_chop: boolean;
}

export interface RadioArcItem {
  track_id: string;
  title: string;
  artist: string;
  album: string;
  bpm: number;
  pitch_pct: number;
  half_time: boolean;
  effective_bpm: number;
  base_key: string;
  shifted_key: string;
  delta_camelot: number;
  fold_mode: string;
  cue_in_ms: number;
  cue_out_ms: number;
  lufs_integrated: number;
  is_5star: boolean;
  is_unheard: boolean;
  needs_bumper: boolean;
  transition_style: string;
}

export interface RadioPlayedItem {
  track_id: string;
  title: string;
  artist: string;
  album: string;
  effective_bpm: number;
  pitch_pct: number;
  shifted_key: string;
  is_5star: boolean;
}

export interface RadioCrate {
  id: string;
  label: string;
  count: number;
}

export type RouletteLaneName = "drums" | "harmonic" | "bass" | "vocal";

export interface StagedRouletteItem {
  item_id: string;
  track_id: string;
  start_bar: number;
  end_bar: number;
  start_ms?: number | null;
  end_ms?: number | null;
  lane_hint: string;
  created_at: string;
}

export interface RecentPlayItem {
  track_id: string;
  started_at: string;
  listen_mode: string;
  listened_ms: number;
  completion_ratio: number;
}

export interface RoulettePackLane {
  lane: RouletteLaneName;
  stem_name: string;
  relative_sample_path: string;
  track_id: string;
  artist: string;
  title: string;
  album: string;
  release_year: number | null;
  label: string | null;
  scene: string | null;
  source_bpm: number;
  source_key: string;
  source_tuning_cents: number;
  transpose_semitones: number;
  detune_cents: number;
  warp_mode: string;
  start_s: number;
  duration_s: number;
}

export interface RoulettePackSummary {
  pack_name: string;
  pack_dir: string;
  als_path: string | null;
  adg_path: string | null;
  preview_path: string | null;
  modified_ms: number;
  provenance: {
    schema_version?: number;
    target_bpm?: number;
    bars?: number;
    lanes?: RoulettePackLane[];
  };
}

export interface LoopSearchItem {
  track_id: string;
  title: string;
  artist: string;
  album: string;
  release_year: number | null;
  label: string | null;
  genre: string | null;
  bpm: number;
  folded_bpm: number;
  camelot_key: string;
  tuning_cents_offset: number;
  transpose_semitones: number;
  detune_cents: number;
  start_s: number;
  duration_s: number;
  bars: number;
  taste_prior_score: number;
  is_5star: boolean;
  semantic_score: number | null;
}

export interface StemJobResponse {
  job_id: string;
  status: "queued" | "running" | "completed" | "failed";
  mode: string;
  track_id: string | null;
  stem: string;
  result: Record<string, unknown> | null;
  error: string | null;
}

export interface RadioCrates {
  scenes: RadioCrate[];
  labels: RadioCrate[];
  cohorts: (RadioCrate & { unheard_count: number })[];
}

export interface RadioDeckSnapshot {
  track_id: string | null;
  title: string;
  artist: string;
  album: string;
  base_bpm: number;
  effective_bpm: number;
  pitch_pct: number;
  half_time: boolean;
  base_key: string;
  shifted_key: string;
  semitones: number;
  position_ms: number;
  duration_ms: number;
  cue_in_ms: number;
  cue_out_ms: number;
  hold: boolean;
  is_5star: boolean;
  is_unheard: boolean;
  next_chop_ms?: number | null;
}

export interface RadioStatePayload {
  active: boolean;
  playing: boolean;
  planner: string;
  params: RadioParams;
  deck_a: RadioDeckSnapshot;
  deck_b: RadioDeckSnapshot;
  active_deck: "A" | "B";
  auto_mix: boolean;
  chop_active: boolean;
  chop_pattern?: string | null;
  chop_delay_ms?: number;
  chop_seq?: number;
  peaks_seq: number;
  crossfader: number;
  bass_owner: string;
  lufs_out: number;
  limiter_gr_db: number;
  vocal_clash: number;
  queue: RadioArcItem[];
  played: RadioPlayedItem[];
}

export type RadioDeckAction =
  | { action: "set_pitch"; deck: "A" | "B"; pitch_pct: number }
  | { action: "toggle_half_time"; deck: "A" | "B" }
  | { action: "toggle_hold_a" }
  | { action: "toggle_hold"; deck: "A" | "B" }
  | { action: "set_auto_mix"; enabled: boolean }
  | { action: "trigger_chop"; beats?: number }
  | { action: "reroll_cued" }
  | { action: "set_crossfader"; value: number }
  | { action: "set_bass_owner"; deck: "A" | "B" }
  | { action: "drop_next" }
  | { action: "reroll_b" }
  | { action: "dislike_cut"; track_id?: string | null }
  | { action: "eject_queue"; index: number }
  | { action: "set_auto_chop"; enabled: boolean }
  | { action: "seek_deck"; deck: "A" | "B"; position_ms: number };

export interface EngineStatus {
  playing: boolean;
  track_id: string | null;
  mode: OutputMode;
  codec: string | null;
  lossless: boolean;
  sample_rate: number | null;
  bit_depth: number | null;
  channels: number | null;
  container: string | null;
  device: string | null;
  preferred_device?: string | null;
  dac_locked: boolean;
  volume: number;
  pitch: number;
  position_ms: number;
  duration_ms: number | null;
  note: string | null;
  omakase_session: string | null;
}

export interface AudioDeviceInfo {
  name: string;
  is_default: boolean;
  is_virtual: boolean;
}

export interface StemCacheStats {
  path: string;
  bytes: number;
  cap_bytes: number;
  file_count: number;
}

export type CatalogMode = "standalone" | "external_core";

export interface AppConfig {
  version: number;
  mode: CatalogMode;
  library_folders: string[];
  external_index_root: string | null;
  core_url: string | null;
  core_dir: string | null;
  core_bearer_token?: string | null;
  core_tailscale_enabled?: boolean;
  core_tailscale_ip?: string | null;
  stems_root: string | null;
  packs_root: string | null;
  ableton_path: string | null;
  global_hotkeys: Record<string, string>;
  check_updates: boolean;
  onboarding_completed: boolean;
  move_template?: string;
  move_to_library_enabled?: boolean;
  ingest_root?: string | null;
  incoming_folders?: string[];
  context_menu_enabled?: boolean;
}

export interface MovedPair {
  from: string;
  to: string;
}

export interface CoreSyncStatus {
  state: "idle" | "scanning" | "projecting" | "done" | "error" | string;
  files_scanned: number;
  delta_files: number;
  started_at: string | null;
  finished_at: string | null;
  last_error: string | null;
}

export interface CoreEnrichStatus {
  running: boolean;
  pending: number;
  done?: number;
  total?: number;
  pct?: number;
  stage?: string | null;
  last_run_at: string | null;
  last_processed: number;
  last_added: number;
  deferred_gpu_busy: boolean;
  last_error: string | null;
}

export interface CoreHealth {
  status: string;
  tracks: number;
  releases: number;
  semantic_ready: boolean;
  sync?: CoreSyncStatus | null;
  enrich?: CoreEnrichStatus | null;
}

export interface CoreEnrichTriggerResponse {
  status: string;
  triggered: boolean;
  enrich: CoreEnrichStatus | null;
}

export interface MovePreviewItem {
  source: string;
  destination: string;
  is_companion: boolean;
  size_bytes: number;
  status: "ready" | "conflict" | "blocked" | "error";
  reason: string | null;
  catalog_match?: "duplicate" | "upgrade" | string | null;
  catalog_match_detail?: string | null;
  existing_path?: string | null;
  existing_codec?: string | null;
  /** Source shares the destination volume (v0.5.7). */
  same_volume?: boolean;
}

// ---------------------------------------------------------------- auto-tagger (v0.5.7 Step 1)

export type TagField =
  | "artist" | "album_artist" | "album" | "title" | "track_number" | "track_total"
  | "disc_number" | "disc_total" | "date" | "label" | "catalog_number" | "genre" | "style"
  | "musicbrainz_release_id" | "musicbrainz_recording_id" | "musicbrainz_release_group_id"
  | "discogs_release_id";

export interface ReleaseCandidate {
  source: "musicbrainz" | "discogs";
  id: string;
  title: string;
  artist: string;
  year: string | null;
  country: string | null;
  label: string | null;
  catalog_no: string | null;
  format: string | null;
  track_count: number | null;
  score: number;
}

export interface ReleaseTrack {
  disc: number;
  position: number;
  title: string;
  artist: string | null;
  length_ms: number | null;
  recording_id: string | null;
}

export interface ReleaseDetail {
  source: "musicbrainz" | "discogs";
  id: string;
  title: string;
  artist: string;
  date: string | null;
  label: string | null;
  catalog_no: string | null;
  genre: string | null;
  style: string | null;
  release_group_id: string | null;
  disc_total: number;
  tracks: ReleaseTrack[];
}

export interface TagSearchResponse {
  artist: string;
  album: string;
  file_count: number;
  candidates: ReleaseCandidate[];
  discogs_enabled: boolean;
  errors: string[];
}

export interface TagFieldChange {
  field: TagField;
  current: string | null;
  proposed: string;
}

export interface TagPreviewFile {
  path: string;
  taggable: boolean;
  reason: string | null;
  matched: { disc: number; position: number; title: string; length_ms: number | null } | null;
  duration_warning: boolean;
  changes: TagFieldChange[];
}

export interface TagPreview {
  release: ReleaseDetail;
  files: TagPreviewFile[];
  unmatched_tracks: number;
}

export interface TagApplyFile {
  path: string;
  set: Partial<Record<TagField, string>>;
}

export interface TagApplyResult {
  operation_id: string;
  applied: number;
  skipped: number;
  failed: number;
  undo_available: boolean;
  changed_paths: string[];
  errors: string[];
  /** The batch stopped: a file could not be restored after a failed write (safety copy kept). */
  halted?: boolean;
}

/** An earlier tag operation that can still be undone on some of the selected files. */
export interface TagUndoCandidate {
  operation_id: string;
  created_at: string;
  source: string | null;
  /** "Artist – Title" of the release (absent in journals older than this field). */
  release_label: string | null;
  /** The selected paths this operation can restore. */
  paths: string[];
  /** Files of the whole operation still undoable. */
  total_pending: number;
}

export interface MovePreviewResult {
  destination_root: string;
  template: string;
  items: MovePreviewItem[];
  ready_count: number;
  conflict_count: number;
  blocked_count: number;
  duplicate_count?: number;
  upgrade_count?: number;
  total_bytes: number;
  /** Free bytes on the destination volume, when the OS reports it. */
  free_bytes?: number | null;
  /** All ready sources already live on the destination volume. */
  same_volume?: boolean;
  required_bytes?: number;
  space_warning?: string | null;
}

export interface ApprovedMovePair {
  source: string;
  destination: string;
  is_companion: boolean;
  expected_size_bytes: number | null;
}

export interface MoveExecuteResult {
  undo_available: boolean;
  operation_id: string;
  moved: number;
  skipped: number;
  failed: number;
  pruned_dirs: number;
  moved_pairs: MovedPair[];
  locked_sources?: MovedPair[];
  moved_tracks?: Track[];
  relinked_playlist_entries?: number;
  errors: string[];
  cancelled?: boolean;
  recovery_needed?: boolean;
}

export interface IncomingScanResult {
  folders: string[];
  tracks: Track[];
  album_count: number;
}

export interface RecycleBinResult {
  trashed: string[];
  skipped: string[];
  errors: string[];
}

export interface MoveProgress {
  phase: "planning" | "moving" | "pruning" | "undoing" | "done" | "cancelled" | "error" | string;
  operation_id?: string | null;
  current: number;
  total: number;
  moved: number;
  skipped: number;
  failed: number;
  bytes_done: number;
  bytes_total: number;
  current_file: string | null;
  message: string;
}

export interface ShellMenuStatus {
  enabled: boolean;
  supported: boolean;
  platform: string;
  detail: string;
}

export interface ResolvedShellOpen {
  action: "play" | "enqueue" | string;
  track_ids: string[];
  external_tracks: Track[];
  unmatched_paths: string[];
}

export interface ResolvedShellBatch extends ResolvedShellOpen {
  seq: number;
}

export interface AppConfigPayload {
  config: AppConfig;
  platform: string;
  app_version: string;
  index_root: string;
  catalog_exists: boolean;
  scan_running: boolean;
  supports_wasapi_exclusive: boolean;
}

export interface ScanProgress {
  phase: "scanning" | "covers" | "done" | "error";
  scanned: number;
  total: number;
  added: number;
  updated: number;
  message: string;
}

export interface AiReadiness {
  platform: string;
  accelerator: "cuda" | "mps" | "cpu";
  gpu_name: string | null;
  uv_available: boolean;
  core_detected: boolean;
  core_reachable: boolean;
  ableton_detected: boolean;
  ableton_path: string | null;
  m4l_bridge_installed?: boolean;
}

export interface TailscaleStatus {
  installed: boolean;
  ipv4: string | null;
  mobile_url: string | null;
}

export interface UpdateInfo {
  current_version: string;
  latest_version: string | null;
  update_available: boolean;
  can_auto_install: boolean;
  release_url: string | null;
  release_notes: string | null;
  note: string | null;
}

export interface UpdateProgressEvent {
  stage: string;
  downloaded: number;
  total: number | null;
}

export interface TasteSeed {
  name: string;
  score: number;
  plays: number;
  avg_completion: number;
  likes: number;
  track_count: number;
}

export interface TasteProfile {
  top_artists: TasteSeed[];
  top_labels: TasteSeed[];
  top_genres: TasteSeed[];
  avoided_artists: string[];
  signal_source: string;
  total_play_events: number;
}

export interface ScoutItem {
  item_id: string;
  source: string;
  kind: string;
  artist: string;
  title: string;
  label: string | null;
  release_date: string | null;
  cover_url: string | null;
  external_url: string | null;
  preview_url: string | null;
  seed_reason: string;
  score: number;
  fetched_at: string;
  dismissed_at: string | null;
}

export interface WantlistItem {
  want_id: string;
  artist: string;
  title: string;
  label: string | null;
  release_date: string | null;
  cover_url: string | null;
  external_url: string | null;
  source: string;
  status: string;
  matched_release_id: string | null;
  added_at: string;
  acquired_at: string | null;
}

export interface ScoutMute {
  kind: string;
  name_norm: string;
  display_name: string;
  created_at: string;
}

export interface ScoutProgress {
  phase: string;
  done: number;
  total: number;
  message: string;
  found: number;
}

export interface ScoutSnapshot {
  items: ScoutItem[];
  wantlist: WantlistItem[];
  mutes: ScoutMute[];
  last_fetched_at: string | null;
  refreshing: boolean;
}

export interface PreviewResolved {
  local_path: string;
  track_id: string;
  preview_url: string;
  cover_url: string | null;
}

export interface PlaylistCapabilities {
  can_reorder: boolean;
  can_append: boolean;
  can_remove: boolean;
  can_rename: boolean;
  can_delete: boolean;
  can_hide: boolean;
  can_reset: boolean;
}

export interface PlaylistSummary {
  id: string;
  name: string;
  source_kind: "native" | "fb2k" | "m3u" | string;
  mode: "live_import" | "snapshot" | "native" | string;
  source_status: "native" | "live" | "unchanged" | "source_changed" | "source_missing" | string;
  hidden: boolean;
  revision: number;
  item_count: number;
  unresolved_count: number;
  capabilities: PlaylistCapabilities;
}

export interface PlaylistEntry {
  entry_id: string;
  ordinal: number;
  locator: string;
  cue_locator: string | null;
  track_id: string | null;
  resolution: "catalog" | "external" | "missing" | string;
  display_name: string;
  added_at: string;
}

export interface PlaylistDetail {
  summary: PlaylistSummary;
  entries: PlaylistEntry[];
  extra_tracks: Track[];
}

export interface PlaylistItemInput {
  locator: string;
  cue_locator?: string | null;
  track_id_hint?: string | null;
}

export type PlaylistMutationOp =
  | { op: "append"; items: PlaylistItemInput[]; skip_existing?: boolean }
  | { op: "remove"; entry_ids: string[] }
  | { op: "move"; entry_ids: string[]; before_entry_id: string | null }
  | { op: "permanent_sort"; ordered_entry_ids: string[] }
  | { op: "rename"; name: string }
  | { op: "set_hidden"; hidden: boolean }
  | { op: "delete" }
  | { op: "reset" }
  | { op: "undo"; operation_id: string };

export interface PlaylistMutationResult {
  playlist_id: string;
  revision: number;
  operation_id: string | null;
  inserted_count: number;
  skipped_count: number;
  removed_count: number;
  moved_count: number;
  summary: PlaylistSummary | null;
  entries: PlaylistEntry[];
  extra_tracks: Track[];
}

export interface RevealResult {
  revealed: number;
  errors: string[];
}

export interface InspectTrackInput {
  track_id?: string | null;
  locator?: string | null;
  cue_locator?: string | null;
}

export interface InspectedTrackProperties {
  track_id: string | null;
  display_path: string;
  exists: boolean;
  resolution: "catalog" | "external" | "missing" | string;
  file_size_bytes: number | null;
  modified_at: string | null;
  codec: string | null;
  sample_rate: number | null;
  bit_depth: number | null;
  channels: number | null;
  bitrate_kbps: number | null;
  duration_ms: number | null;
  title: string | null;
  artist: string | null;
  album: string | null;
  album_artist: string | null;
  track_no: number | null;
  disc_no: number | null;
  year: number | null;
  genre: string | null;
  comment: string | null;
  cue_locator: string | null;
  cue_start_sample: number | null;
  cue_end_sample: number | null;
  error: string | null;
}

export interface TrackPropertiesSummary {
  total_entries: number;
  unique_files: number;
  existing_files: number;
  missing_files: number;
  total_size_bytes: number;
  total_duration_ms: number;
  unique_folders: number;
  codecs: Record<string, number>;
}

export interface TrackPropertiesReport {
  items: InspectedTrackProperties[];
  summary: TrackPropertiesSummary;
}

export interface SearchHit {
  track_id: string;
  score: number | null;
}

export interface OmakasePick {
  session_id: string;
  track_id: string;
  prior_score: number;
}

export interface CoreStatus {
  reachable: boolean;
  ws_connected: boolean;
  last_sync: unknown;
  last_sync_at: string | null;
  last_error: string | null;
}

export interface Diagnostics {
  anomalies: Record<string, unknown>[];
  taste_gaps: Record<string, unknown>[];
  engine: EngineStatus;
  core: CoreStatus;
  catalog: Record<string, unknown>;
  telemetry: Record<string, unknown>;
  log: { at: string; source: string; message: string }[];
}

export interface PositionEvent {
  trackId: string;
  positionMs: number;
  durationMs: number | null;
}

export interface TrackStartedEvent {
  playbackSeq?: number;
  trackId: string;
  title?: string | null;
  artist?: string | null;
  outputMode: OutputMode;
  omakaseSession: string | null;
}

export interface TrackEndedEvent {
  playbackSeq?: number;
  trackId: string;
  listenedMs: number;
  durationMs: number;
  completed: boolean;
}

export interface EventMap {
  "audio://status": EngineStatus;
  "audio://position": PositionEvent;
  "audio://track-started": TrackStartedEvent;
  "audio://track-ended": TrackEndedEvent;
  "audio://spectrum": number[];
  "audio://media-key": "next" | "previous" | "toggle";
  "audio://error": string;
  "radio://state": RadioStatePayload;
  "shell://inbox-updated": number;
  "core://event": unknown;
  "core://sync": unknown;
  "core://status": CoreStatus;
  "update-progress": UpdateProgressEvent;
  "core://error": string;
  "indexer://progress": ScanProgress;
  "library://updated": ScanProgress;
  "scout://progress": ScoutProgress;
  "file-ops://move-progress": MoveProgress;
  "playlists://updated": number;
}

export type Unlisten = () => void;

// ---------------------------------------------------------------------------- backend

export interface Backend {
  call<T>(cmd: string, args?: Record<string, unknown>): Promise<T>;
  on<K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void): Promise<Unlisten>;
}

const tauriBackend: Backend = {
  call: <T,>(cmd: string, args?: Record<string, unknown>) => invoke<T>(cmd, args),
  on: <K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void) =>
    listen<EventMap[K]>(event, (e) => cb(e.payload)),
};

/** Loads the browser preview backend on first use, so Tauri builds never evaluate it. */
function lazyPreviewBackend(): Backend {
  let ready: Promise<Backend> | null = null;
  const load = () => (ready ??= import("./previewBackend").then((m) => m.createPreviewBackend()));
  return {
    call: <T,>(cmd: string, args?: Record<string, unknown>) => load().then((b) => b.call<T>(cmd, args)),
    on: <K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void) => load().then((b) => b.on(event, cb)),
  };
}

const backend: Backend = IS_TAURI ? tauriBackend : lazyPreviewBackend();

export const on = backend.on;

export const api = {
  listTracks: () => backend.call<Track[]>("list_tracks"),
  listScenes: () => backend.call<Record<string, unknown>[]>("list_scenes"),
  listPlaylists: () => backend.call<PlaylistSummary[]>("list_playlists"),
  getPlaylist: (id: string) => backend.call<PlaylistDetail>("get_playlist", { id }),
  createPlaylist: (name: string) => backend.call<PlaylistSummary>("create_playlist", { name }),
  mutatePlaylist: (id: string, expectedRevision: number, requestId: string, op: PlaylistMutationOp) =>
    backend.call<PlaylistMutationResult>("mutate_playlist", { id, expectedRevision, requestId, op }),
  revealInFileManager: (paths: string[]) => backend.call<RevealResult>("reveal_in_file_manager", { paths }),
  inspectTrackProperties: (items: InspectTrackInput[]) =>
    backend.call<TrackPropertiesReport>("inspect_track_properties", { items }),
  listRecentlyPlayed: (limit = 250) => backend.call<RecentPlayItem[]>("list_recently_played", { limit }),
  loadCoverAtlas: (atlasId: number, mip?: 0 | 1 | 2) =>
    backend.call<ArrayBuffer>("load_cover_atlas", { atlasId, mip: mip ?? null }),
  loadUmapPoints: () => backend.call<UmapPoint[]>("load_umap_points"),
  loadWaveformPeaks: (trackId: string) => backend.call<ArrayBuffer>("load_waveform_peaks", { trackId }),
  diagnostics: () => backend.call<Diagnostics>("get_diagnostics"),

  playTrack: (trackId: string, opts: { autoplay?: boolean; omakaseSession?: string } = {}) =>
    backend.call<void>("play_track", { trackId, autoplay: opts.autoplay ?? true, omakaseSession: opts.omakaseSession ?? null }),
  queueNext: (trackId: string | null) => backend.call<void>("queue_next", { trackId }),
  transport: (action: "play" | "pause" | "toggle" | "stop") => backend.call<void>("transport", { action }),
  seek: (positionMs: number) => backend.call<void>("seek", { positionMs: Math.max(0, Math.round(positionMs)) }),
  setVolume: (volume: number) => backend.call<void>("set_volume", { volume }),
  setPitch: (pitch: number) => backend.call<void>("set_pitch", { pitch }),
  setDacLock: (locked: boolean) => backend.call<void>("set_dac_lock", { locked }),
  previewTrack: (trackId: string, startRatio = 0.35) =>
    backend.call<void>("preview_track", { trackId, startRatio }),
  stopPreview: () => backend.call<void>("stop_preview"),
  engineStatus: () => backend.call<EngineStatus>("engine_status"),
  listAudioDevices: () => backend.call<AudioDeviceInfo[]>("list_audio_devices"),
  setAudioDevice: (device: string | null) => backend.call<void>("set_audio_device", { device }),
  getStemCacheStats: () => backend.call<StemCacheStats>("get_stem_cache_stats"),

  rateTrack: (trackId: string, stars: Stars | null) => backend.call<void>("rate_track", { trackId, stars }),
  surpriseMe: (exclude: string | null, candidateIds?: string[] | null) =>
    backend.call<OmakasePick | null>("surprise_me", { exclude, candidateIds: candidateIds ?? null }),
  revealOmakase: (sessionId: string) => backend.call<string | null>("reveal_omakase", { sessionId }),
  rateOmakase: (sessionId: string, stars: Stars) => backend.call<void>("rate_omakase", { sessionId, stars }),
  stageRoulette: (trackId: string, kind: "track" | "loop" | `radio_${string}` = "track", startMs: number | null = null, endMs: number | null = null) =>
    backend.call<string>("stage_roulette", { trackId, kind, startMs, endMs }),
  listStagedRoulette: () => backend.call<StagedRouletteItem[]>("list_staged_roulette"),
  removeStagedRoulette: (itemId: string) => backend.call<void>("remove_staged_roulette", { itemId }),
  updateStagedLane: (itemId: string, laneHint: string) => backend.call<void>("update_staged_lane", { itemId, laneHint }),
  listRoulettePacks: () => backend.call<RoulettePackSummary[]>("list_roulette_packs"),
  playLocalPackAudio: (path: string, title?: string, artist?: string) =>
    backend.call<void>("play_local_pack_audio", { path, title: title ?? null, artist: artist ?? null }),
  openPackInShell: (path: string) => backend.call<void>("open_pack_in_shell", { path }),
  searchLoops: (opts: { q?: string; lane?: string; bpm?: number; key?: string; scene?: string; label?: string; bars?: number; limit?: number }) =>
    backend.call<{ status: string; count: number; loops: LoopSearchItem[] }>("search_loops", opts),
  requestStems: (body: Record<string, unknown>) => backend.call<StemJobResponse>("request_stems", { body }),
  getStemJob: (jobId: string) => backend.call<StemJobResponse>("get_stem_job", { jobId }),

  trackNeighbors: (trackId: string, k = 8) => backend.call<SearchHit[]>("track_neighbors", { trackId, k }),
  semanticSearch: (query: string, k = 40) => backend.call<SearchHit[]>("semantic_search", { query, k }),
  geodesic: (from: string, to: string, hops = 8, avoidNegativePoles = true) =>
    backend.call<string[]>("geodesic", { from, to, hops, avoidNegativePoles }),
  coreSync: () => backend.call<unknown>("core_sync"),
  coreStatus: () => backend.call<CoreStatus>("core_status"),
  coreHealth: () => backend.call<CoreHealth>("core_health"),
  coreEnrichDelta: () => backend.call<CoreEnrichTriggerResponse>("core_enrich_delta"),
  radioStart: (params?: Partial<RadioParams>) => backend.call<void>("radio_start", { params: params ?? null }),
  radioStop: () => backend.call<void>("radio_stop"),
  radioUpdateParams: (params: RadioParams) => backend.call<void>("radio_update_params", { params }),
  radioDeckControl: (action: RadioDeckAction) => backend.call<void>("radio_deck_control", { action }),
  radioStatus: () => backend.call<RadioStatePayload>("radio_status"),
  loadRadioPeaks: (trackId: string) => backend.call<ArrayBuffer>("load_radio_peaks", { trackId }),
  listRadioCrates: () => backend.call<RadioCrates>("list_radio_crates"),
  getAppConfig: () => backend.call<AppConfigPayload>("get_app_config"),
  saveAppConfig: (config: AppConfig) => backend.call<AppConfigPayload>("save_app_config", { config }),
  pickMusicFolder: () => backend.call<string | null>("pick_music_folder"),
  startLibraryScan: () => backend.call<void>("start_library_scan"),
  getScanStatus: () => backend.call<boolean>("get_scan_status"),
  detectAiReadiness: () => backend.call<AiReadiness>("detect_ai_readiness"),
  detectTailscaleStatus: () => backend.call<TailscaleStatus>("detect_tailscale_status"),
  generateCoreToken: () => backend.call<string>("generate_core_token"),
  checkForUpdates: () => backend.call<UpdateInfo>("check_for_updates"),
  installUpdate: () => backend.call<void>("install_update"),
  getTasteProfile: () => backend.call<TasteProfile>("get_taste_profile"),
  scoutSnapshot: () => backend.call<ScoutSnapshot>("scout_snapshot"),
  scoutRefresh: (chaos = 0.5, reroll = false) => backend.call<ScoutSnapshot>("scout_refresh", { chaos, reroll }),
  scoutRabbitHole: (args: {
    artist: string;
    title: string;
    label?: string | null;
    seedReason?: string | null;
    chaos?: number;
  }) =>
    backend.call<ScoutSnapshot>("scout_rabbit_hole", {
      artist: args.artist,
      title: args.title,
      label: args.label ?? null,
      seedReason: args.seedReason ?? null,
      chaos: args.chaos ?? 0.5,
    }),
  scoutPlayPreview: (args: {
    itemId: string;
    artist: string;
    title: string;
    existingPreviewUrl?: string | null;
  }) =>
    backend.call<PreviewResolved>("scout_play_preview", {
      itemId: args.itemId,
      artist: args.artist,
      title: args.title,
      existingPreviewUrl: args.existingPreviewUrl ?? null,
    }),
  scoutDismissItem: (itemId: string) => backend.call<void>("scout_dismiss_item", { itemId }),
  scoutMuteEntity: (kind: "artist" | "label", name: string) =>
    backend.call<ScoutSnapshot>("scout_mute_entity", { kind, name }),
  scoutUnmuteEntity: (kind: "artist" | "label", nameNorm: string) =>
    backend.call<ScoutMute[]>("scout_unmute_entity", { kind, nameNorm }),
  scoutWantlistAdd: (args: {
    artist: string;
    title: string;
    label?: string | null;
    releaseDate?: string | null;
    coverUrl?: string | null;
    externalUrl?: string | null;
    source?: string | null;
  }) =>
    backend.call<WantlistItem[]>("scout_wantlist_add", {
      artist: args.artist,
      title: args.title,
      label: args.label ?? null,
      releaseDate: args.releaseDate ?? null,
      coverUrl: args.coverUrl ?? null,
      externalUrl: args.externalUrl ?? null,
      source: args.source ?? null,
    }),
  scoutWantlistRemove: (wantId: string) => backend.call<WantlistItem[]>("scout_wantlist_remove", { wantId }),
  openExternalUrl: (url: string) => backend.call<void>("open_external_url", { url }),
  pickMoveSources: (pickFiles = false) => backend.call<string[]>("pick_move_sources", { pickFiles }),
  previewMoveToLibrary: (sources: string[], destinationRoot: string, template: string) =>
    backend.call<MovePreviewResult>("preview_move_to_library", { sources, destinationRoot, template }),
  executeMoveToLibrary: (
    sources: string[],
    destinationRoot: string,
    template: string,
    approvedPairs?: ApprovedMovePair[],
  ) =>
    backend.call<MoveExecuteResult>("execute_move_to_library", {
      sources,
      destinationRoot,
      template,
      approvedPairs: approvedPairs ?? null,
    }),
  cancelMoveToLibrary: (operationId?: string | null) =>
    backend.call<boolean>("cancel_move_to_library", { operationId: operationId ?? null }),
  undoMoveToLibrary: (operationId: string) =>
    backend.call<MoveExecuteResult>("undo_move_to_library", { operationId }),
  taggerSearch: (paths: string[], artist?: string | null, album?: string | null) =>
    backend.call<TagSearchResponse>("tagger_search", { pathsIn: paths, artist: artist ?? null, album: album ?? null }),
  taggerRelease: (source: string, id: string) => backend.call<ReleaseDetail>("tagger_release", { source, id }),
  taggerPreview: (paths: string[], release: ReleaseDetail) =>
    backend.call<TagPreview>("tagger_preview", { pathsIn: paths, release }),
  taggerApply: (files: TagApplyFile[], source: string | null, releaseId: string | null, releaseLabel: string | null) =>
    backend.call<TagApplyResult>("tagger_apply", { files, source, releaseId, releaseLabel }),
  /** Undo a tag operation; with `paths`, only on those files (the rest stay undoable). */
  taggerUndo: (operationId: string, paths?: string[]) =>
    backend.call<TagApplyResult>("tagger_undo", { operationId, pathsIn: paths ?? null }),
  taggerUndoCandidates: (paths: string[]) =>
    backend.call<TagUndoCandidate[]>("tagger_undo_candidates", { pathsIn: paths }),
  discogsTokenStatus: () => backend.call<boolean>("discogs_token_status"),
  discogsTokenSet: (token: string) => backend.call<boolean>("discogs_token_set", { token }),
  discogsTokenClear: () => backend.call<void>("discogs_token_clear"),
  discogsTokenTest: () => backend.call<string>("discogs_token_test"),
  scanIncomingFolders: () => backend.call<IncomingScanResult>("scan_incoming_folders"),
  setIncomingFolders: (folders: string[]) => backend.call<string[]>("set_incoming_folders", { folders }),
  moveToRecycleBin: (pathsToTrash: string[]) =>
    backend.call<RecycleBinResult>("move_to_recycle_bin", { pathsToTrash }),
  getShellMenuStatus: () => backend.call<ShellMenuStatus>("get_shell_menu_status"),
  setShellMenuEnabled: (enabled: boolean) => backend.call<ShellMenuStatus>("set_shell_menu_enabled", { enabled }),
  drainShellIngress: () => backend.call<ResolvedShellBatch[]>("drain_shell_ingress"),
};
