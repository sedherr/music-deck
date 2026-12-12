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
  | { action: "toggle_hold"; deck: string }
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
  | { op: "append"; items: PlaylistItemInput[]; skip_existing?: boolean; before_entry_id?: string | null }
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
  /** Entry ids an append created (exact even when a live import re-keys every row). */
  inserted_entry_ids: string[];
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

interface Backend {
  call<T>(cmd: string, args?: Record<string, unknown>): Promise<T>;
  on<K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void): Promise<Unlisten>;
}

const tauriBackend: Backend = {
  call: <T,>(cmd: string, args?: Record<string, unknown>) => invoke<T>(cmd, args),
  on: <K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void) =>
    listen<EventMap[K]>(event, (e) => cb(e.payload)),
};

const backend: Backend = IS_TAURI ? tauriBackend : createPreviewBackend();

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

// ---------------------------------------------------------------------------- preview

/** Browser-only stand-in. Deterministic data, simulated transport, no audio output. */
function createPreviewBackend(): Backend {
  const listeners = new Map<string, Set<(p: unknown) => void>>();
  const emit = (event: string, payload: unknown) => listeners.get(event)?.forEach((cb) => cb(payload));

  let seed = 0x5eed;
  const rand = () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const pick = <T,>(arr: readonly T[]) => arr[Math.floor(rand() * arr.length)];

  const genres = ["Ambient", "Breakbeat", "Chopped & Screwed", "Dub Techno", "Footwork", "Garage", "Grime", "IDM", "Jungle", "Phonk", "Plunderphonics", "Vaporwave", "Trip-Hop", "Drill", "Electro"];
  const scenes = ["Houston Screw", "Bristol Soundsystem", "Chicago Juke", "Detroit", "UK Bass", "Memphis Tapes", "Berlin Dub", "Osaka Noise"];
  const labels = ["Warp", "Hyperdub", "Planet Mu", "Tri Angle", "Basic Channel", "Swishahouse", "PAN", "Ninja Tune", "Rephlex", "Big Dada", "Kranky"];
  const syll = ["ka", "zo", "mi", "ra", "vel", "tor", "nu", "shi", "dex", "lo", "qua", "ryn", "bo", "sen", "ji", "mar"];
  const word = (n: number) => Array.from({ length: n }, () => pick(syll)).join("");
  const cap = (s: string) => s[0].toUpperCase() + s.slice(1);

  const creators = Array.from({ length: 700 }, () => cap(word(2)) + " " + cap(word(2)));
  const tracks: Track[] = [];
  let id = 1;
  const keys = ["1A", "2A", "3A", "4A", "5A", "6A", "7A", "8A", "9A", "10A", "11A", "12A", "1B", "5B", "8B", "11B"];
  while (tracks.length < 18087) {
    const creator = pick(creators);
    const moniker = rand() < 0.35 ? cap(word(3)) : creator;
    const album = cap(word(2)) + " " + cap(word(3));
    const year = 1988 + Math.floor(rand() * 37);
    const genre = pick(genres);
    const scene = pick(scenes);
    const label = pick(labels);
    const hiRes = rand() < 0.3;
    const atlas = Math.floor(rand() * 6);
    const cell = Math.floor(rand() * 64);
    const n = 4 + Math.floor(rand() * 10);
    const unheard = rand() < 0.22;
    const prior = rand();
    for (let k = 1; k <= n && tracks.length < 18087; k++) {
      const title = cap(word(2 + Math.floor(rand() * 2))) + (rand() < 0.2 ? ` (${cap(word(2))} Mix)` : "");
      tracks.push({
        id: String(id++),
        path: `D:\\Music\\${moniker}\\${album}\\${String(k).padStart(2, "0")} ${title}.flac`,
        title,
        artist: moniker,
        album,
        album_artist: moniker,
        track_no: k,
        year,
        genre,
        scene,
        label,
        moniker,
        creator,
        duration_ms: Math.floor((120 + rand() * 360) * 1000),
        sample_rate: hiRes ? pick([48000, 96000]) : 44100,
        bit_depth: hiRes ? 24 : 16,
        channels: 2,
        codec: "flac",
        bpm: Math.round((60 + rand() * 110) * 10) / 10,
        musical_key: pick(keys),
        dr: Math.round(4 + rand() * 10),
        rg_track_gain: -6 - rand() * 4,
        rg_track_peak: 0.98,
        cue_start_sample: null,
        cue_end_sample: null,
        script_variants_json: rand() < 0.05 ? JSON.stringify([title.toUpperCase(), "テスト " + title]) : null,
        atlas_id: atlas,
        atlas_uv: [(cell % 8) / 8, Math.floor(cell / 8) / 8, (cell % 8 + 1) / 8, (Math.floor(cell / 8) + 1) / 8],
        taste_prior: Math.min(1, prior + (rand() - 0.5) * 0.1),
        release_id: `rel_${album.toLowerCase().replace(/\s+/g, "_")}`,
        nearest_neg_pole_sim: rand() * 0.9,
        catalog_number: null,
        discogs_release_id: null,
        play_count: unheard ? 0 : Math.floor(rand() * 40),
        rating: rand() < 0.03 ? 5 : rand() < 0.01 ? 0.5 : null,
      });
    }
  }
  const byId = new Map(tracks.map((t) => [t.id, t]));
  const previewStaged: StagedRouletteItem[] = [];
  const playlists: { id: string; name: string; track_ids: string[]; unresolved: number }[] = [
    "Late Night Screw",
    "Sample Diggin'",
    "Rainy Bristol",
    "Gym Phonk",
    "Ableton Jar",
  ].map((name, i) => ({
    id: `preview-${i}`,
    name,
    track_ids: Array.from({ length: 30 + Math.floor(rand() * 200) }, () => String(1 + Math.floor(rand() * tracks.length))),
    unresolved: 0,
  }));

  const status: EngineStatus = {
    playing: false,
    track_id: null,
    mode: "Shared",
    codec: null,
    lossless: true,
    sample_rate: null,
    bit_depth: null,
    channels: null,
    container: null,
    device: "Preview (no audio output)",
    dac_locked: false,
    volume: 0.8,
    pitch: 0,
    position_ms: 0,
    duration_ms: null,
    note: "Browser preview — transport is simulated; the Rust engine owns real playback.",
    omakase_session: null,
  };
  let queued: string | null = null;
  let bands = new Array(12).fill(0);

  const mode = (): OutputMode => (radio.active ? "32f DJ" : status.dac_locked ? "Bit-Perfect" : status.pitch !== 0 ? "DSP Pitch" : "Shared");
  const publish = () => {
    status.mode = mode();
    emit("audio://status", { ...status });
  };
  const start = (tid: string, session: string | null) => {
    const t = byId.get(tid);
    if (!t) throw new Error(`track ${tid} not found`);
    if (status.track_id != null) {
      emit("audio://track-ended", { trackId: status.track_id, listenedMs: status.position_ms, durationMs: status.duration_ms ?? 0, completed: false });
    }
    Object.assign(status, {
      track_id: tid,
      codec: t.codec,
      sample_rate: t.sample_rate,
      bit_depth: t.bit_depth,
      channels: 2,
      container: status.dac_locked ? (t.bit_depth === 16 ? "16/16" : "32/24") : "32f",
      position_ms: 0,
      duration_ms: t.duration_ms,
      playing: true,
      omakase_session: session,
    });
    emit("audio://track-started", { trackId: tid, outputMode: mode(), omakaseSession: session });
    publish();
  };

  setInterval(() => {
    if (radio.active || !status.playing || status.track_id == null) return;
    status.position_ms += 100 * (status.dac_locked ? 1 : 1 + status.pitch / 100);
    const dur = status.duration_ms ?? 0;
    if (status.position_ms >= dur) {
      emit("audio://track-ended", { trackId: status.track_id, listenedMs: dur, durationMs: dur, completed: true });
      const nxt = queued;
      queued = null;
      status.track_id = null;
      if (nxt != null) start(nxt, null);
      else {
        status.playing = false;
        publish();
      }
      return;
    }
    emit("audio://position", { trackId: status.track_id, positionMs: status.position_ms, durationMs: dur });
  }, 100);

  setInterval(() => {
    const target = status.playing ? 1 : 0;
    bands = bands.map((b, i) => {
      const v = target * Math.min(1, Math.max(0, 0.75 - i * 0.04 + (rand() - 0.5) * 0.5));
      return v > b ? v : b * 0.8 + v * 0.2;
    });
    if (status.playing || bands.some((b) => b > 0.01)) emit("audio://spectrum", bands);
  }, 33);

  const atlasCache = new Map<number, Promise<ArrayBuffer>>();
  const makeAtlas = async (aid: number): Promise<ArrayBuffer> => {
    const size = 512;
    const c = new OffscreenCanvas(size, size);
    const g = c.getContext("2d")!;
    const cell = size / 8;
    for (let i = 0; i < 64; i++) {
      const x = (i % 8) * cell;
      const y = Math.floor(i / 8) * cell;
      const h = (aid * 47 + i * 23) % 360;
      const grad = g.createLinearGradient(x, y, x + cell, y + cell);
      grad.addColorStop(0, `hsl(${h} 30% 34%)`);
      grad.addColorStop(1, `hsl(${(h + 40) % 360} 24% 16%)`);
      g.fillStyle = grad;
      g.fillRect(x, y, cell, cell);
      g.strokeStyle = "rgba(255,255,255,.18)";
      g.beginPath();
      g.arc(x + cell / 2, y + cell / 2, cell * (0.18 + (i % 5) * 0.05), 0, Math.PI * 2);
      g.stroke();
    }
    const blob = await c.convertToBlob({ type: "image/webp" });
    return blob.arrayBuffer();
  };

  // ------------------------------------------------------------------ DJ Mode sim
  // Mirrors the Rust RadioBus contract closely enough to exercise RadioView: two decks,
  // an A<->B crossfader glide at cue-out (or on drop_next / 0.5★ cut), hold loops,
  // chop stutter flag, crate-filtered arc and a 50-entry broadcast log.

  const RADIO_DEFAULTS: RadioParams = {
    station: "screw",
    crate_type: "none",
    crate_value: null,
    seed_track_id: null,
    seed_query: null,
    screw_bias_pct: -18,
    arc_drift: 0.35,
    anchor_gravity: 0.7,
    unheard_ratio: 0.25,
    bumper_mode: "cuts",
    auto_chop: false,
  };
  const emptyDeck = (): RadioDeckSnapshot => ({
    track_id: null, title: "", artist: "", album: "", base_bpm: 0, effective_bpm: 0, pitch_pct: 0, half_time: false,
    base_key: "", shifted_key: "", semitones: 0, position_ms: 0, duration_ms: 0, cue_in_ms: 0, cue_out_ms: 0,
    hold: false, is_5star: false, is_unheard: false,
  });
  const radio: RadioStatePayload = {
    active: false, playing: false, planner: "preview", params: { ...RADIO_DEFAULTS },
    deck_a: emptyDeck(), deck_b: emptyDeck(), active_deck: "A", auto_mix: true, chop_active: false, peaks_seq: 0,
    crossfader: 0, bass_owner: "A", lufs_out: -14, limiter_gr_db: 0, vocal_clash: 0, queue: [], played: [],
  };
  const radioItems = new Map<string, RadioArcItem>();
  let radioPool: Track[] = [];
  let radioCursor = 0;
  let glide: { from: number; to: number; t0: number; ms: number } | null = null;
  let chopUntil = 0;
  let lastRadioTick = performance.now();

  const semis = (pitchPct: number) => Math.round(12 * Math.log2(Math.max(0.01, 1 + pitchPct / 100)));
  const camelotShift = (key: string, st: number) => {
    const m = /^(\d+)([AB])$/.exec(key);
    if (!m) return key;
    return `${((((Number(m[1]) - 1 + st * 7) % 12) + 12) % 12) + 1}${m[2]}`;
  };
  const deckRatio = (d: RadioDeckSnapshot) => (1 + d.pitch_pct / 100) * (d.half_time ? 0.5 : 1);
  const effBpm = (d: RadioDeckSnapshot) => Math.round(d.base_bpm * deckRatio(d) * 10) / 10;

  const mkRadioItem = (t: Track, p: RadioParams): RadioArcItem => {
    const bpm = t.bpm ?? 120;
    const half = bpm > 130;
    const st = semis(p.screw_bias_pct);
    const needsBumper = p.bumper_mode !== "off" && rand() < (p.bumper_mode === "cuts" ? 0.12 : 0.3);
    return {
      track_id: t.id,
      title: t.title,
      artist: t.artist,
      album: t.album,
      bpm,
      pitch_pct: p.screw_bias_pct,
      half_time: half,
      effective_bpm: Math.round(bpm * (1 + p.screw_bias_pct / 100) * (half ? 0.5 : 1) * 10) / 10,
      base_key: t.musical_key ?? "8A",
      shifted_key: camelotShift(t.musical_key ?? "8A", st),
      delta_camelot: Math.floor(rand() * 2),
      fold_mode: half ? "2:1" : "1:1",
      cue_in_ms: 8000,
      cue_out_ms: Math.max(45000, (t.duration_ms ?? 180000) - 24000),
      lufs_integrated: -14 + (rand() - 0.5) * 2,
      is_5star: (t.rating ?? 0) >= 4.5 || (t.taste_prior ?? 0) >= 0.75,
      is_unheard: t.play_count === 0,
      needs_bumper: needsBumper,
      transition_style: needsBumper ? "bumper" : "blend",
    };
  };
  const mkRadioDeck = (it: RadioArcItem): RadioDeckSnapshot => ({
    track_id: it.track_id,
    title: it.title,
    artist: it.artist,
    album: it.album,
    base_bpm: it.bpm,
    effective_bpm: it.effective_bpm,
    pitch_pct: it.pitch_pct,
    half_time: it.half_time,
    base_key: it.base_key,
    shifted_key: it.shifted_key,
    semitones: semis(it.pitch_pct),
    position_ms: it.cue_in_ms,
    duration_ms: it.cue_out_ms + 10000,
    cue_in_ms: it.cue_in_ms,
    cue_out_ms: it.cue_out_ms,
    hold: false,
    is_5star: it.is_5star,
    is_unheard: it.is_unheard,
  });
  const crateMatch = (t: Track, p: RadioParams) => {
    if (!p.crate_value || p.crate_type === "none") return true;
    if (p.crate_type === "scene") return t.scene === p.crate_value;
    if (p.crate_type === "label") return t.label === p.crate_value;
    if (p.crate_type === "cohort") return t.genre === p.crate_value;
    return true;
  };
  const buildRadioPool = (p: RadioParams) => {
    const ok = (t: Track) => !(t.rating != null && t.rating <= 0.5);
    let pool = tracks.filter((t) => ok(t) && crateMatch(t, p));
    const seed = p.seed_track_id ? byId.get(p.seed_track_id) : null;
    if (seed) {
      const near = pool.filter((t) => t.id !== seed.id && (t.scene === seed.scene || t.genre === seed.genre));
      pool = [seed, ...(near.length >= 8 ? near : pool.filter((t) => t.id !== seed.id))];
    } else if (p.unheard_ratio > 0.6) {
      pool = [...pool.filter((t) => t.play_count === 0), ...pool.filter((t) => t.play_count > 0)];
    }
    radioPool = pool.length ? pool : tracks.filter(ok);
    radioCursor = 0;
  };
  const nextRadioItem = (): RadioArcItem | null => {
    const used = new Set([radio.deck_a.track_id, radio.deck_b.track_id, ...radio.queue.map((x) => x.track_id)]);
    for (let tries = 0; tries < radioPool.length; tries++) {
      const t = radioPool[radioCursor % radioPool.length];
      radioCursor++;
      if (t && !used.has(t.id) && !(t.rating != null && t.rating <= 0.5)) {
        const it = mkRadioItem(t, radio.params);
        radioItems.set(it.track_id, it);
        return it;
      }
    }
    return null;
  };
  const replenishRadio = () => {
    while (radio.queue.length < 6) {
      const it = nextRadioItem();
      if (!it) break;
      radio.queue.push(it);
    }
  };
  const activeDeck = () => (radio.active_deck === "B" ? radio.deck_b : radio.deck_a);
  const cuedDeck = () => (radio.active_deck === "B" ? radio.deck_a : radio.deck_b);
  const setSlot = (slot: "A" | "B", d: RadioDeckSnapshot) => {
    if (slot === "A") radio.deck_a = d;
    else radio.deck_b = d;
  };
  const loadCued = () => {
    const slot = radio.active_deck === "A" ? "B" : "A";
    const it = radio.queue.shift() ?? nextRadioItem();
    setSlot(slot, it ? mkRadioDeck(it) : emptyDeck());
    replenishRadio();
    radio.peaks_seq++;
  };
  const publishRadio = () => emit("radio://state", structuredClone(radio));
  /** Platter / scrubber seek: clamp into the deck, re-emit position for the on-air deck. */
  const seekRadioDeck = (slot: "A" | "B", ms: number) => {
    const d = slot === "B" ? radio.deck_b : radio.deck_a;
    if (!d.track_id) return;
    d.position_ms = Math.max(0, Math.min(d.duration_ms, Number.isFinite(ms) ? ms : 0));
    if (slot === radio.active_deck) {
      status.position_ms = d.position_ms;
      emit("audio://position", { trackId: d.track_id, positionMs: d.position_ms, durationMs: d.duration_ms });
    }
    publishRadio();
  };
  const syncRadioStatus = () => {
    const d = activeDeck();
    status.track_id = d.track_id;
    status.position_ms = d.position_ms;
    status.duration_ms = d.duration_ms;
    emit("audio://status", { ...status, mode: "32f DJ" });
  };
  const startGlide = (ms: number) => {
    if (!cuedDeck().track_id) return;
    glide = { from: radio.crossfader, to: radio.active_deck === "A" ? 1 : 0, t0: performance.now(), ms };
  };
  /** Outgoing deck is fully faded out: log it, swap active deck, cue the next arc item. */
  const completeTransition = () => {
    const out = activeDeck();
    if (out.track_id) {
      radio.played.unshift({
        track_id: out.track_id,
        title: out.title,
        artist: out.artist,
        album: out.album,
        effective_bpm: out.effective_bpm,
        pitch_pct: out.pitch_pct,
        shifted_key: out.shifted_key,
        is_5star: out.is_5star,
      });
      if (radio.played.length > 50) radio.played.length = 50;
      emit("audio://track-ended", { trackId: out.track_id, listenedMs: out.position_ms - out.cue_in_ms, durationMs: out.duration_ms, completed: true });
    }
    radio.active_deck = radio.active_deck === "A" ? "B" : "A";
    radio.crossfader = radio.active_deck === "B" ? 1 : 0;
    radio.bass_owner = radio.active_deck;
    glide = null;
    loadCued();
    const inc = activeDeck();
    if (inc.track_id) emit("audio://track-started", { trackId: inc.track_id, outputMode: "32f DJ", omakaseSession: null });
    syncRadioStatus();
  };

  setInterval(() => {
    const now = performance.now();
    const dt = Math.min(500, now - lastRadioTick);
    lastRadioTick = now;
    if (!radio.active || !radio.playing) return;
    const act = activeDeck();
    const cue = cuedDeck();

    // Transport: active deck always runs; the cued deck runs once it is audible.
    if (act.track_id) {
      act.position_ms += dt * deckRatio(act);
      if (act.hold && act.position_ms >= act.cue_out_ms) {
        act.position_ms -= Math.min((4 * 240000) / Math.max(40, act.base_bpm), act.cue_out_ms * 0.5);
      }
      act.position_ms = Math.min(act.position_ms, act.duration_ms);
    }
    const audibleB = radio.active_deck === "A" ? radio.crossfader > 0.001 : radio.crossfader < 0.999;
    if (cue.track_id && (glide || audibleB)) cue.position_ms = Math.min(cue.duration_ms, cue.position_ms + dt * deckRatio(cue));

    // Auto-mix: glide out at cue-out (8 s blend, 2.5 s for bumper cuts).
    if (!glide && radio.auto_mix && !act.hold && act.track_id && act.position_ms >= act.cue_out_ms) {
      const style = cue.track_id ? radioItems.get(cue.track_id)?.transition_style : "blend";
      startGlide(style === "bumper" ? 2500 : 8000);
    }
    if (glide) {
      const k = Math.min(1, (now - glide.t0) / glide.ms);
      const e = k * k * (3 - 2 * k);
      radio.crossfader = glide.from + (glide.to - glide.from) * e;
      radio.bass_owner = radio.crossfader >= 0.5 ? "B" : "A"; // LR4 bass swap at the midpoint
      if (k >= 1) completeTransition();
    } else if (!radio.auto_mix && cue.track_id) {
      if ((radio.active_deck === "A" && radio.crossfader > 0.999) || (radio.active_deck === "B" && radio.crossfader < 0.001)) completeTransition();
    }
    if (act.track_id && !glide && act.position_ms >= act.duration_ms) completeTransition();

    // Auto-chop: occasional 1-beat stutter on the active deck.
    if (radio.params.auto_chop && !radio.chop_active && rand() < 0.008) {
      chopUntil = now + 60000 / Math.max(40, act.effective_bpm || 90);
      radio.chop_seq = (radio.chop_seq ?? 0) + 1;
      radio.chop_pattern = "1B CHOP";
      radio.chop_delay_ms = Math.round(60000 / Math.max(40, act.effective_bpm || 90));
    }
    radio.chop_active = now < chopUntil;
    act.next_chop_ms = radio.params.auto_chop && act.track_id ? Math.round(act.position_ms + 4500) : null;

    radio.lufs_out = -14 + (rand() - 0.5) * 0.6;
    radio.limiter_gr_db = -(0.2 + rand() * 0.8);
    radio.vocal_clash = glide ? 0.04 + rand() * 0.05 : rand() * 0.02;
    const live = activeDeck();
    if (live.track_id) {
      status.position_ms = live.position_ms;
      emit("audio://position", { trackId: live.track_id, positionMs: live.position_ms, durationMs: live.duration_ms });
    }
    publishRadio();
  }, 100);

  /** "RP54" + u32 offsetMs, then 10 ms bins of [peak_u8, low_u8, mid_u8, high_u8] (mirrors radio.rs). */
  const rp54Peaks = (trackId: string): ArrayBuffer => {
    let h = 1;
    for (let i = 0; i < trackId.length; i++) h = (h * 31 + trackId.charCodeAt(i)) | 0;
    const t = byId.get(trackId);
    const durMs = t?.duration_ms ?? 180000;
    const BIN = 10;
    const nBins = Math.ceil(durMs / BIN);
    const buf = new ArrayBuffer(8 + nBins * 4);
    const u8 = new Uint8Array(buf);
    u8.set([82, 80, 53, 52], 0); // "RP54"
    new DataView(buf).setUint32(4, 0, true); // offsetMs
    const binsPerBeat = Math.max(8, Math.round(60000 / (t?.bpm ?? 120) / BIN));
    let s = h >>> 0 || 1;
    const noise = () => {
      s ^= s << 13;
      s ^= s >>> 17;
      s ^= s << 5;
      return (s >>> 0) / 4294967296;
    };
    const q = (v: number) => Math.round(Math.max(0, Math.min(1, v)) * 255);
    for (let b = 0; b < nBins; b++) {
      const ms = b * BIN;
      const section = 0.55 + 0.45 * Math.abs(Math.sin(ms / 23000 + h));
      const fade = Math.max(0, Math.min(1, ms / 4000, (durMs - ms) / 6000));
      const env = fade * section;
      const ph = b % binsPerBeat;
      const kick = Math.exp(-ph / 3.5); // sub-bass thump decaying over ~35 ms
      const snare = Math.floor(b / binsPerBeat) % 2 === 1 ? Math.exp(-ph / 2.2) : 0;
      const hat = (b + (binsPerBeat >> 1)) % (binsPerBeat >> 1) < 2 ? 0.5 : 0;
      const low = env * (0.18 + 0.75 * kick + 0.06 * noise());
      const mid = env * (0.22 + 0.25 * noise() + 0.45 * snare);
      const high = env * (0.08 + 0.18 * noise() + 0.4 * hat + 0.25 * snare);
      const peak = Math.min(1, Math.max(low, mid, high) * 1.05 + env * 0.08 * noise());
      const o = 8 + b * 4;
      u8[o] = q(peak);
      u8[o + 1] = q(low);
      u8[o + 2] = q(mid);
      u8[o + 3] = q(high);
    }
    return buf;
  };

  const handlers: Record<string, (a: Record<string, any>) => unknown> = {
    list_tracks: () => tracks.map((t) => ({ ...t })),
    list_scenes: () => scenes.map((name, i) => ({ id: i + 1, name })),
    list_playlists: () =>
      playlists.map((p) => ({
        id: p.id,
        name: p.name,
        source_kind: "fb2k",
        mode: "live_import",
        source_status: "live",
        hidden: false,
        revision: 1,
        item_count: p.track_ids.length,
        unresolved_count: p.unresolved,
        capabilities: {
          can_reorder: true,
          can_append: true,
          can_remove: true,
          can_rename: true,
          can_delete: false,
          can_hide: true,
          can_reset: false,
        },
      })),
    get_playlist: ({ id }) => {
      const p = playlists.find((x) => x.id === id);
      if (!p) throw new Error(`NOT_FOUND: ${id}`);
      return {
        summary: {
          id: p.id,
          name: p.name,
          source_kind: "fb2k",
          mode: "live_import",
          source_status: "live",
          hidden: false,
          revision: 1,
          item_count: p.track_ids.length,
          unresolved_count: p.unresolved,
          capabilities: {
            can_reorder: true,
            can_append: true,
            can_remove: true,
            can_rename: true,
            can_delete: false,
            can_hide: true,
            can_reset: false,
          },
        },
        entries: p.track_ids.map((tid, idx) => ({
          entry_id: `live:${p.id}:${idx}`,
          ordinal: idx,
          locator: tracks.find((t) => t.id === tid)?.path ?? "",
          cue_locator: null,
          track_id: tid,
          resolution: "catalog",
          display_name: tracks.find((t) => t.id === tid)?.title ?? tid,
          added_at: "",
        })),
        extra_tracks: [],
      };
    },
    create_playlist: ({ name }) => ({
      id: `pl:${Date.now()}`,
      name: String(name || "New Playlist"),
      source_kind: "native",
      mode: "native",
      source_status: "native",
      hidden: false,
      revision: 1,
      item_count: 0,
      unresolved_count: 0,
      capabilities: {
        can_reorder: true,
        can_append: true,
        can_remove: true,
        can_rename: true,
        can_delete: true,
        can_hide: false,
        can_reset: false,
      },
    }),
    mutate_playlist: ({ id, expectedRevision }) => ({
      playlist_id: id,
      revision: Number(expectedRevision ?? 1) + 1,
      operation_id: null,
      inserted_count: 0,
      skipped_count: 0,
      removed_count: 0,
      moved_count: 0,
      summary: null,
      entries: [],
      extra_tracks: [],
    }),
    reveal_in_file_manager: () => ({ revealed: 0, errors: ["Browser preview cannot open file manager"] }),
    inspect_track_properties: () => ({
      items: [],
      summary: {
        total_entries: 0,
        unique_files: 0,
        existing_files: 0,
        missing_files: 0,
        total_size_bytes: 0,
        total_duration_ms: 0,
        unique_folders: 0,
        codecs: {},
      },
    }),
    list_recently_played: () =>
      tracks.slice(0, 12).map((t, idx) => ({
        track_id: t.id,
        started_at: new Date(Date.now() - idx * 240_000).toISOString(),
        listen_mode: idx % 3 === 0 ? "library" : idx % 3 === 1 ? "omakase" : "radio",
        listened_ms: Math.min(t.duration_ms ?? 95_000, 95_000),
        completion_ratio: 0.65,
      })),
    load_cover_atlas: ({ atlasId }) => {
      if (!atlasCache.has(atlasId)) atlasCache.set(atlasId, makeAtlas(atlasId));
      return atlasCache.get(atlasId);
    },
    load_umap_points: () => {
      const centers = Array.from({ length: 12 }, (_, i) => {
        const a = (i / 12) * Math.PI * 2;
        const r = 3.2 + (i % 3) * 1.4;
        return [6 + Math.cos(a) * r, (i % 4 - 1.5) * 2.1, 8 + Math.sin(a) * r];
      });
      return tracks.map((t, i) => {
        const c = centers[(t.genre ? t.genre.charCodeAt(0) : i) % centers.length];
        const jx = (rand() - 0.5) * 2.4;
        const jy = (rand() - 0.5) * 2.0;
        const jz = (rand() - 0.5) * 2.4;
        return { id: t.id, x: c[0] + jx, y: c[1] + jy, z: c[2] + jz };
      });
    },
    load_waveform_peaks: ({ trackId }) => {
      let h = 1;
      for (const ch of String(trackId ?? "")) h = (h * 31 + ch.charCodeAt(0)) | 0;
      const nBins = 512;
      const out = new Int8Array(nBins * 2);
      for (let i = 0; i < nBins; i++) {
        const env = Math.min(1, i / 20, (nBins - 1 - i) / 28);
        const mod = 0.3 + 0.7 * Math.abs(Math.sin(i * 0.09 + (h & 255)) * Math.cos(i * 0.023 + (h >>> 4)));
        const peak = Math.max(4, Math.min(127, Math.round(env * mod * 124)));
        out[i * 2] = -peak;
        out[i * 2 + 1] = peak;
      }
      return out.buffer;
    },
    get_diagnostics: (): Diagnostics => ({
      anomalies: [
        { id: 1, track_id: 412, kind: "clipping", detail: "true peak +0.4 dBTP", detected_at: "2026-11-30T21:04:00Z" },
        { id: 2, track_id: 9077, kind: "cue_mismatch", detail: "cue end beyond file length by 588 frames", detected_at: "2026-12-01T08:12:00Z" },
        { id: 3, track_id: 15002, kind: "fake_lossless", detail: "spectral cutoff 16 kHz in 24/96 file", detected_at: "2026-12-02T17:40:00Z" },
      ],
      taste_gaps: [],
      engine: { ...status },
      core: { reachable: false, ws_connected: false, last_sync: null, last_sync_at: null, last_error: "preview mode: music-core not contacted" },
      catalog: { path: "D:\\Music_Index\\catalog.sqlite", mode: "preview", tracks: tracks.length },
      telemetry: { path: "D:\\Music_Index\\telemetry.sqlite", journal_mode: "preview" },
      log: [],
    }),
    play_track: ({ trackId, autoplay, omakaseSession }) => {
      start(trackId, omakaseSession ?? null);
      if (autoplay === false) {
        status.playing = false;
        publish();
      }
    },
    queue_next: ({ trackId }) => {
      queued = trackId ?? null;
    },
    transport: ({ action }) => {
      if (status.track_id == null) return;
      if (action === "stop") {
        status.playing = false;
        status.track_id = null;
      } else status.playing = action === "play" ? true : action === "pause" ? false : !status.playing;
      publish();
    },
    seek: ({ positionMs }) => {
      if (radio.active) {
        seekRadioDeck(radio.active_deck, Number(positionMs));
        return;
      }
      status.position_ms = Math.min(positionMs, status.duration_ms ?? 0);
      emit("audio://position", { trackId: status.track_id, positionMs: status.position_ms, durationMs: status.duration_ms });
    },
    set_volume: ({ volume }) => {
      status.volume = volume;
      publish();
    },
    set_pitch: ({ pitch }) => {
      status.pitch = Math.round(pitch * 10) / 10;
      publish();
    },
    set_dac_lock: ({ locked }) => {
      status.dac_locked = locked;
      const t = status.track_id != null ? byId.get(status.track_id) : null;
      status.container = locked ? (t?.bit_depth === 16 ? "16/16" : "32/24") : "32f";
      publish();
    },
    preview_track: () => {
      if (status.dac_locked) throw new Error("DAC_LOCKED");
    },
    stop_preview: () => {},
    engine_status: () => ({ ...status, mode: mode() }),
    list_audio_devices: () => [
      { name: "Preview (no audio output)", is_default: true, is_virtual: false },
      { name: "USB DAC (Preview)", is_default: false, is_virtual: false },
      { name: "VB-Audio Virtual Cable (Preview)", is_default: false, is_virtual: true },
    ],
    set_audio_device: ({ device }) => {
      status.preferred_device = device ?? null;
      status.device = device || "Preview (no audio output)";
      publish();
    },
    get_stem_cache_stats: () => ({
      path: "D:\\Music_Stems",
      bytes: 14_200_000_000,
      cap_bytes: 40 * 1024 * 1024 * 1024,
      file_count: 142,
    }),
    rate_track: ({ trackId, stars }) => {
      const t = byId.get(trackId);
      if (t) t.rating = stars;
    },
    surprise_me: ({ exclude, candidateIds }) => {
      const allow = Array.isArray(candidateIds) && candidateIds.length ? new Set<string>(candidateIds) : null;
      const pool = tracks.filter(
        (t) => t.id !== exclude && !(t.rating != null && t.rating <= 0.5) && (!allow || allow.has(t.id)),
      );
      if (!pool.length) return null;
      let best = pool[0];
      for (let i = 0; i < 40; i++) {
        const c = pick(pool);
        if ((c.taste_prior ?? 0) * (c.play_count === 0 ? 3 : 1) > (best.taste_prior ?? 0)) best = c;
      }
      const session_id = crypto.randomUUID();
      start(best.id, session_id);
      return { session_id, track_id: best.id, prior_score: best.taste_prior ?? 0.5 };
    },
    reveal_omakase: () => status.track_id,
    rate_omakase: ({ stars }) => {
      const t = status.track_id != null ? byId.get(status.track_id) : null;
      if (t) t.rating = stars;
    },
    stage_roulette: ({ trackId, kind, startMs, endMs }) => {
      const id = crypto.randomUUID();
      const t = byId.get(trackId);
      const bpm = t?.bpm || 120;
      const barMs = 240_000 / Math.max(45, bpm);
      const sb = startMs != null ? Math.max(0, Math.floor(startMs / barMs)) : 0;
      const eb =
        startMs != null && endMs != null && endMs > startMs
          ? sb + Math.max(1, Math.round((endMs - startMs) / barMs))
          : sb + 8;
      previewStaged.unshift({
        item_id: id,
        track_id: trackId,
        start_bar: sb,
        end_bar: eb,
        start_ms: startMs ?? null,
        end_ms: endMs ?? null,
        lane_hint: kind || "track",
        created_at: new Date().toISOString(),
      });
      return id;
    },
    list_staged_roulette: () => previewStaged.slice(),
    remove_staged_roulette: ({ itemId }) => {
      const idx = previewStaged.findIndex((x) => x.item_id === itemId);
      if (idx >= 0) previewStaged.splice(idx, 1);
    },
    update_staged_lane: () => {},
    list_roulette_packs: () => [],
    play_local_pack_audio: () => {},
    open_pack_in_shell: () => {},
    search_loops: () => ({ status: "ok", count: 0, loops: [] }),
    request_stems: () => ({ job_id: crypto.randomUUID(), status: "failed", mode: "staged", track_id: null, stem: "drums", result: null, error: "preview mode" }),
    get_stem_job: () => ({ job_id: "", status: "failed", mode: "staged", track_id: null, stem: "drums", result: null, error: "preview mode" }),
    track_neighbors: ({ trackId, k }) => {
      const idx = tracks.findIndex((t) => t.id === String(trackId));
      const base = idx >= 0 ? idx : 0;
      const n = Math.min(k ?? 8, 12);
      const out: SearchHit[] = [];
      for (let i = 1; i <= n && out.length < n; i++) {
        const t = tracks[(base + i * 17) % tracks.length];
        if (t && t.id !== String(trackId)) {
          out.push({ track_id: t.id, score: Math.round((0.93 - i * 0.03) * 1000) / 1000 });
        }
      }
      return out;
    },
    semantic_search: ({ query, k }) => {
      let h = 0;
      for (const ch of String(query)) h = (h * 31 + ch.charCodeAt(0)) | 0;
      return Array.from({ length: Math.min(k ?? 20, 12) }, (_, i) => ({
        track_id: 1 + (Math.abs(h * (i + 7)) % tracks.length),
        score: Math.round((0.92 - i * 0.03) * 1000) / 1000,
      }));
    },
    geodesic: ({ from, to, hops }) => {
      const targetLen = Math.max(2, (hops ?? 7) + 1);
      const out: string[] = [String(from)];
      const used = new Set<string>([String(from), String(to)]);
      while (out.length < targetLen - 1) {
        const cand = String(1 + Math.floor(rand() * tracks.length));
        if (!used.has(cand)) {
          used.add(cand);
          out.push(cand);
        }
      }
      out.push(String(to));
      return out;
    },
    core_sync: () => ({ preview: true }),
    core_status: () => ({ reachable: false, ws_connected: false, last_sync: null, last_sync_at: null, last_error: "preview" }),
    core_health: (): CoreHealth => ({
      status: "ok",
      tracks: tracks.length,
      releases: 0,
      semantic_ready: false,
      sync: { state: "idle", files_scanned: 0, delta_files: 0, started_at: null, finished_at: null, last_error: null },
      enrich: { running: false, pending: 0, last_run_at: null, last_processed: 0, last_added: 0, deferred_gpu_busy: false, last_error: null },
    }),
    core_enrich_delta: (): CoreEnrichTriggerResponse => ({
      status: "ok",
      triggered: false,
      enrich: { running: false, pending: 0, last_run_at: null, last_processed: 0, last_added: 0, deferred_gpu_busy: false, last_error: null },
    }),
    list_radio_crates: () => {
      const count = <K extends "scene" | "label" | "genre">(k: K) => {
        const m = new Map<string, { count: number; unheard: number }>();
        for (const t of tracks) {
          const v = t[k];
          if (!v) continue;
          const e = m.get(v) ?? { count: 0, unheard: 0 };
          e.count++;
          if (t.play_count === 0) e.unheard++;
          m.set(v, e);
        }
        return [...m.entries()].sort((a, b) => b[1].count - a[1].count);
      };
      return {
        scenes: count("scene").map(([id, e]) => ({ id, label: id, count: e.count })),
        labels: count("label").map(([id, e]) => ({ id, label: id, count: e.count })),
        cohorts: count("genre").map(([id, e]) => ({ id, label: `${id} binge`, count: e.count, unheard_count: e.unheard })),
      };
    },
    radio_start: ({ params }) => {
      radio.params = { ...RADIO_DEFAULTS, ...(params ?? {}) };
      radio.queue = [];
      radio.played = [];
      radio.deck_a = emptyDeck();
      radio.deck_b = emptyDeck();
      radio.active_deck = "A";
      radio.crossfader = 0;
      radio.bass_owner = "A";
      radio.auto_mix = true;
      radio.chop_active = false;
      glide = null;
      buildRadioPool(radio.params);
      const a = nextRadioItem();
      if (a) radio.deck_a = mkRadioDeck(a);
      loadCued();
      radio.active = true;
      radio.playing = true;
      radio.planner = "preview";
      status.playing = true;
      status.mode = "32f DJ";
      if (a) emit("audio://track-started", { trackId: a.track_id, outputMode: "32f DJ", omakaseSession: null });
      syncRadioStatus();
      publishRadio();
    },
    radio_stop: () => {
      radio.active = false;
      radio.playing = false;
      glide = null;
      publishRadio();
      status.playing = false;
      publish();
    },
    radio_update_params: ({ params }) => {
      const prev = radio.params;
      radio.params = { ...RADIO_DEFAULTS, ...params };
      if (prev.crate_type !== radio.params.crate_type || prev.crate_value !== radio.params.crate_value || prev.seed_track_id !== radio.params.seed_track_id) {
        buildRadioPool(radio.params);
        radio.queue = [];
      } else {
        radio.queue = radio.queue.map((it) => {
          const t = byId.get(it.track_id);
          return t ? mkRadioItem(t, radio.params) : it;
        });
      }
      replenishRadio();
      publishRadio();
    },
    radio_deck_control: ({ action }) => {
      const act = action as RadioDeckAction;
      if (!radio.active) return;
      const deckOf = (d: string) => (d === "B" ? radio.deck_b : radio.deck_a);
      switch (act.action) {
        case "set_pitch": {
          const d = deckOf(act.deck);
          d.pitch_pct = Math.max(-33, Math.min(16, act.pitch_pct));
          d.effective_bpm = effBpm(d);
          d.semitones = semis(d.pitch_pct);
          d.shifted_key = camelotShift(d.base_key, d.semitones);
          break;
        }
        case "toggle_half_time": {
          const d = deckOf(act.deck);
          d.half_time = !d.half_time;
          d.effective_bpm = effBpm(d);
          break;
        }
        case "toggle_hold_a":
          activeDeck().hold = !activeDeck().hold;
          break;
        case "toggle_hold":
          deckOf(act.deck).hold = !deckOf(act.deck).hold;
          break;
        case "set_crossfader":
          radio.auto_mix = false;
          glide = null;
          radio.crossfader = Math.max(0, Math.min(1, act.value));
          radio.bass_owner = radio.crossfader >= 0.5 ? "B" : "A";
          break;
        case "set_auto_mix":
          radio.auto_mix = act.enabled;
          if (act.enabled && !glide) {
            radio.crossfader = radio.active_deck === "B" ? 1 : 0;
            radio.bass_owner = radio.active_deck;
          }
          break;
        case "set_bass_owner":
          radio.bass_owner = act.deck;
          break;
        case "trigger_chop":
          chopUntil = performance.now() + (60000 / Math.max(40, activeDeck().effective_bpm || 90)) * Math.max(0.5, Math.min(2, act.beats ?? 1)) * 2;
          radio.chop_active = true;
          break;
        case "drop_next":
          radio.auto_mix = true;
          startGlide(700);
          break;
        case "dislike_cut": {
          const tid = act.track_id ?? activeDeck().track_id;
          const t = tid ? byId.get(tid) : null;
          if (t) t.rating = 0.5;
          radio.auto_mix = true;
          startGlide(700);
          break;
        }
        case "set_auto_chop":
          // Live toggle — the arc queue is left untouched (no params rebuild).
          radio.params = { ...radio.params, auto_chop: act.enabled };
          if (!act.enabled) {
            chopUntil = 0;
            radio.chop_active = false;
          }
          break;
        case "seek_deck":
          seekRadioDeck(act.deck, act.position_ms);
          return;
        case "eject_queue":
          radio.queue.splice(act.index, 1);
          replenishRadio();
          break;
        case "reroll_b":
        case "reroll_cued":
          if (!glide) loadCued();
          break;
      }
      publishRadio();
    },
    load_radio_peaks: ({ trackId }) => rp54Peaks(String(trackId)),
    radio_status: () => structuredClone(radio),
    get_app_config: (): AppConfigPayload => ({
      config: {
        version: 1,
        mode: "external_core",
        library_folders: [],
        external_index_root: "D:\\Music_Index",
        core_url: null,
        core_dir: null,
        core_bearer_token: null,
        core_tailscale_enabled: false,
        core_tailscale_ip: null,
        stems_root: "D:\\Music_Stems",
        packs_root: "D:\\Ableton_Roulette_Packs",
        ableton_path: null,
        global_hotkeys: { previous: "F9", toggle: "F10", next: "F11" },
        check_updates: true,
        onboarding_completed: true,
      },
      platform: "windows",
      app_version: "0.1.0",
      index_root: "D:\\Music_Index",
      catalog_exists: true,
      scan_running: false,
      supports_wasapi_exclusive: true,
    }),
    save_app_config: ({ config }) => ({
      config,
      platform: "windows",
      app_version: "0.1.0",
      index_root: "D:\\Music_Index",
      catalog_exists: true,
      scan_running: false,
      supports_wasapi_exclusive: true,
    }),
    pick_music_folder: () => null,
    start_library_scan: () => undefined,
    get_scan_status: () => false,
    detect_ai_readiness: (): AiReadiness => ({
      platform: "windows",
      accelerator: "cuda",
      gpu_name: "Preview GPU",
      uv_available: true,
      core_detected: true,
      core_reachable: true,
      ableton_detected: false,
      ableton_path: null,
      m4l_bridge_installed: false,
    }),
    detect_tailscale_status: (): TailscaleStatus => ({
      installed: false,
      ipv4: null,
      mobile_url: null,
    }),
    generate_core_token: (): string =>
      Array.from({ length: 64 }, () => Math.floor(Math.random() * 16).toString(16)).join(""),
    check_for_updates: (): UpdateInfo => ({
      current_version: "0.5.3",
      latest_version: null,
      update_available: false,
      can_auto_install: false,
      release_url: null,
      release_notes: null,
      note: "Browser preview",
    }),
    install_update: (): void => {
      throw new Error("In-app updates are only available in the desktop app");
    },
    get_taste_profile: (): TasteProfile => ({
      top_artists: [],
      top_labels: [],
      top_genres: [],
      avoided_artists: [],
      signal_source: "catalog_cold_start",
      total_play_events: 0,
    }),
    scout_snapshot: (): ScoutSnapshot => ({
      items: [],
      wantlist: [],
      mutes: [],
      last_fetched_at: null,
      refreshing: false,
    }),
    scout_refresh: (): ScoutSnapshot => ({
      items: [],
      wantlist: [],
      mutes: [],
      last_fetched_at: new Date().toISOString(),
      refreshing: false,
    }),
    scout_rabbit_hole: (): ScoutSnapshot => ({
      items: [],
      wantlist: [],
      mutes: [],
      last_fetched_at: new Date().toISOString(),
      refreshing: false,
    }),
    scout_play_preview: () => {
      throw new Error("Preview streaming requires the desktop app");
    },
    scout_dismiss_item: () => undefined,
    scout_mute_entity: (): ScoutSnapshot => ({
      items: [],
      wantlist: [],
      mutes: [],
      last_fetched_at: null,
      refreshing: false,
    }),
    scout_unmute_entity: () => [],
    scout_wantlist_add: () => [],
    scout_wantlist_remove: () => [],
    open_external_url: () => undefined,
    pick_move_sources: () => [],
    preview_move_to_library: ({ destinationRoot, template }): MovePreviewResult => ({
      destination_root: destinationRoot,
      template,
      items: [],
      ready_count: 0,
      conflict_count: 0,
      blocked_count: 0,
      total_bytes: 0,
    }),
    execute_move_to_library: (): MoveExecuteResult => ({
      undo_available: true,
      operation_id: "preview-op",
      moved: 0,
      skipped: 0,
      failed: 0,
      pruned_dirs: 0,
      moved_pairs: [],
      locked_sources: [],
      errors: [],
      cancelled: false,
      recovery_needed: false,
    }),
    cancel_move_to_library: () => true,
    tagger_search: (): TagSearchResponse => ({
      artist: "", album: "", file_count: 0, candidates: [], discogs_enabled: false, errors: [],
    }),
    tagger_apply: (): TagApplyResult => ({
      operation_id: "preview-op", applied: 0, skipped: 0, failed: 0, undo_available: false, changed_paths: [], errors: [],
    }),
    tagger_undo: (): TagApplyResult => ({
      operation_id: "preview-op", applied: 0, skipped: 0, failed: 0, undo_available: false, changed_paths: [], errors: [],
    }),
    tagger_undo_candidates: (): TagUndoCandidate[] => [],
    discogs_token_status: () => false,
    undo_move_to_library: (): MoveExecuteResult => ({
      undo_available: true,
      operation_id: "preview-op",
      moved: 0,
      skipped: 0,
      failed: 0,
      pruned_dirs: 0,
      moved_pairs: [],
      locked_sources: [],
      relinked_playlist_entries: 0,
      errors: [],
      cancelled: false,
      recovery_needed: false,
    }),
    scan_incoming_folders: (): IncomingScanResult => ({
      folders: [],
      tracks: [],
      album_count: 0,
    }),
    set_incoming_folders: ({ folders }) => (folders as string[]) ?? [],
    move_to_recycle_bin: ({ pathsToTrash }): RecycleBinResult => ({
      trashed: (pathsToTrash as string[]) ?? [],
      skipped: [],
      errors: [],
    }),
    get_shell_menu_status: (): ShellMenuStatus => ({
      enabled: false,
      supported: false,
      platform: "browser",
      detail: "Browser preview — context menu requires the desktop app",
    }),
    set_shell_menu_enabled: (): ShellMenuStatus => ({
      enabled: false,
      supported: false,
      platform: "browser",
      detail: "Browser preview — context menu requires the desktop app",
    }),
    drain_shell_ingress: () => [],
  };

  return {
    async call<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
      const h = handlers[cmd];
      if (!h) throw new Error(`preview backend: unknown command ${cmd}`);
      await new Promise((r) => setTimeout(r, 0));
      return (await h(args as Record<string, any>)) as T;
    },
    async on<K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void): Promise<Unlisten> {
      const set = listeners.get(event) ?? new Set<(p: unknown) => void>();
      listeners.set(event, set);
      set.add(cb as (p: unknown) => void);
      return () => set.delete(cb as (p: unknown) => void);
    },
  };
}
