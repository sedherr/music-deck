// Typed Tauri IPC wrappers.
//
// Inside Tauri every call goes to the Rust backend (which owns the DAC — there is no
// <audio> / AudioContext anywhere in this frontend). In a plain browser (`npm run dev`
// without Tauri) a deterministic preview backend stands in so the UI can be developed
// and reviewed; it simulates transport state only and never produces sound.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { encodeDenseSelectionBin } from "./binaryPaging";
import type { Commands, EventMap } from "./commands";

export type { Commands, EventMap };

// IPC types generated from the Rust definitions (src/bindings/, `npm run gen:bindings`; see
// docs/ipc-types-plan.md). Only types with no Rust twin are written by hand below.
import type { AiReadiness } from "./bindings/AiReadiness";
import type { AppConfig } from "./bindings/AppConfig";
import type { AppConfigPayload } from "./bindings/AppConfigPayload";
import type { ApprovedMovePair } from "./bindings/ApprovedMovePair";
import type { AudioDeviceInfo } from "./bindings/AudioDeviceInfo";
import type { BulkSelectionSummary } from "./bindings/BulkSelectionSummary";
import type { CatalogMode } from "./bindings/CatalogMode";
import type { CoreStatus } from "./bindings/CoreStatus";
import type { CudaRuntimeProgress } from "./bindings/CudaRuntimeProgress";
import type { CudaRuntimeStatus } from "./bindings/CudaRuntimeStatus";
import type { Diagnostics as DiagnosticsWire } from "./bindings/Diagnostics";
import type { EngineStatus } from "./bindings/EngineStatus";
import type { HybridTrackHit } from "./bindings/HybridTrackHit";
import type { IncomingScanResult } from "./bindings/IncomingScanResult";
import type { InspectedTrackProperties } from "./bindings/InspectedTrackProperties";
import type { InspectTrackInput } from "./bindings/InspectTrackInput";
import type { LocalSidecarStatus } from "./bindings/LocalSidecarStatus";
import type { MovedPair } from "./bindings/MovedPair";
import type { MoveExecuteResponse } from "./bindings/MoveExecuteResponse";
import type { MoveExecuteResult } from "./bindings/MoveExecuteResult";
import type { MovePreviewItem } from "./bindings/MovePreviewItem";
import type { MovePreviewResult } from "./bindings/MovePreviewResult";
import type { MoveProgress } from "./bindings/MoveProgress";
import type { OmakasePick } from "./bindings/OmakasePick";
import type { PlaylistCapabilities } from "./bindings/PlaylistCapabilities";
import type { PlaylistDetail } from "./bindings/PlaylistDetail";
import type { PlaylistEntry } from "./bindings/PlaylistEntry";
import type { PlaylistItemInput } from "./bindings/PlaylistItemInput";
import type { PlaylistMutationOp } from "./bindings/PlaylistMutationOp";
import type { PlaylistMutationResult } from "./bindings/PlaylistMutationResult";
import type { PlaylistSummary } from "./bindings/PlaylistSummary";
import type { AudioPositionEvent as PositionEvent } from "./bindings/AudioPositionEvent";
import type { PreviewResolved } from "./bindings/PreviewResolved";
import type { ProjectionMeta } from "./bindings/ProjectionMeta";
import type { ProjectionQuery } from "./bindings/ProjectionQuery";
import type { ProvenanceChip } from "./bindings/ProvenanceChip";
import type { RadioArcItem } from "./bindings/RadioArcItem";
import type { RadioCrate } from "./bindings/RadioCrate";
import type { RadioCrates } from "./bindings/RadioCrates";
import type { RadioDeckAction } from "./bindings/RadioDeckAction";
import type { RadioDeckSnapshot } from "./bindings/RadioDeckSnapshot";
import type { RadioParams } from "./bindings/RadioParams";
import type { RadioPlayedItem } from "./bindings/RadioPlayedItem";
import type { RadioStatePayload } from "./bindings/RadioStatePayload";
import type { RecentPlayItem } from "./bindings/RecentPlayItem";
import type { RecycleBinResult } from "./bindings/RecycleBinResult";
import type { ReleaseCandidate } from "./bindings/ReleaseCandidate";
import type { ReleaseDetail } from "./bindings/ReleaseDetail";
import type { ReleaseTrack } from "./bindings/ReleaseTrack";
import type { ResolvedShellBatch } from "./bindings/ResolvedShellBatch";
import type { ResolvedShellOpen } from "./bindings/ResolvedShellOpen";
import type { RevealResult } from "./bindings/RevealResult";
import type { RoulettePackSummary as RoulettePackSummaryWire } from "./bindings/RoulettePackSummary";
import type { ScanProgress } from "./bindings/ScanProgress";
import type { ScoutItem } from "./bindings/ScoutItem";
import type { ScoutMute } from "./bindings/ScoutMute";
import type { ScoutProgress } from "./bindings/ScoutProgress";
import type { ScoutSnapshot } from "./bindings/ScoutSnapshot";
import type { SearchHit } from "./bindings/SearchHit";
import type { ShellMenuStatus } from "./bindings/ShellMenuStatus";
import type { StagedRouletteItem } from "./bindings/StagedRouletteItem";
import type { StemCacheStats } from "./bindings/StemCacheStats";
import type { TagApplyFile } from "./bindings/TagApplyFile";
import type { TagApplyResult } from "./bindings/TagApplyResult";
import type { TagField } from "./bindings/TagField";
import type { FieldChange as TagFieldChange } from "./bindings/FieldChange";
import type { TagPreview } from "./bindings/TagPreview";
import type { TagPreviewFile } from "./bindings/TagPreviewFile";
import type { TagSearchResponse } from "./bindings/TagSearchResponse";
import type { TagUndoCandidate } from "./bindings/TagUndoCandidate";
import type { TailscaleStatus } from "./bindings/TailscaleStatus";
import type { SmartCrateFilter } from "./bindings/SmartCrateFilter";
import type { TasteHeadStatus } from "./bindings/TasteHeadStatus";
import type { TasteProfile } from "./bindings/TasteProfile";
import type { TasteSeed } from "./bindings/TasteSeed";
import type { Track } from "./bindings/Track";
import type { TrackEndedEvent } from "./bindings/TrackEndedEvent";
import type { TrackPropertiesReport } from "./bindings/TrackPropertiesReport";
import type { TrackPropertiesSummary } from "./bindings/TrackPropertiesSummary";
import type { TrackStartedEvent } from "./bindings/TrackStartedEvent";
import type { UmapPoint } from "./bindings/UmapPoint";
import type { UpdateInfo } from "./bindings/UpdateInfo";
import type { UpdateProgressEvent } from "./bindings/UpdateProgressEvent";
import type { WantlistItem } from "./bindings/WantlistItem";
export type {
  AiReadiness,
  AppConfig,
  AppConfigPayload,
  ApprovedMovePair,
  AudioDeviceInfo,
  BulkSelectionSummary,
  CatalogMode,
  CoreStatus,
  CudaRuntimeProgress,
  CudaRuntimeStatus,
  EngineStatus,
  HybridTrackHit,
  IncomingScanResult,
  InspectedTrackProperties,
  InspectTrackInput,
  LocalSidecarStatus,
  MovedPair,
  MoveExecuteResponse,
  MoveExecuteResult,
  MovePreviewItem,
  MovePreviewResult,
  MoveProgress,
  OmakasePick,
  PlaylistCapabilities,
  PlaylistDetail,
  PlaylistEntry,
  PlaylistItemInput,
  PlaylistMutationOp,
  PlaylistMutationResult,
  PlaylistSummary,
  PositionEvent,
  PreviewResolved,
  ProjectionMeta,
  ProjectionQuery,
  ProvenanceChip,
  RadioArcItem,
  RadioCrate,
  RadioCrates,
  RadioDeckAction,
  RadioDeckSnapshot,
  RadioParams,
  RadioPlayedItem,
  RadioStatePayload,
  RecentPlayItem,
  RecycleBinResult,
  ReleaseCandidate,
  ReleaseDetail,
  ReleaseTrack,
  ResolvedShellBatch,
  ResolvedShellOpen,
  RevealResult,
  ScanProgress,
  ScoutItem,
  ScoutMute,
  ScoutProgress,
  ScoutSnapshot,
  SearchHit,
  ShellMenuStatus,
  SmartCrateFilter,
  StagedRouletteItem,
  StemCacheStats,
  TagApplyFile,
  TagApplyResult,
  TagField,
  TagFieldChange,
  TagPreview,
  TagPreviewFile,
  TagSearchResponse,
  TagUndoCandidate,
  TailscaleStatus,
  TasteHeadStatus,
  TasteProfile,
  TasteSeed,
  Track,
  TrackEndedEvent,
  TrackPropertiesReport,
  TrackPropertiesSummary,
  TrackStartedEvent,
  UmapPoint,
  UpdateInfo,
  UpdateProgressEvent,
  WantlistItem,
};

export const IS_TAURI = "__TAURI_INTERNALS__" in window;

export type Stars = number;

// Fields Rust passes through as untyped JSON (`JsonValue`), narrowed here to what the UI reads.
// They are deliberate exceptions (docs/ipc-types-plan.md §16); every other field is generated.

/** `get_diagnostics`: the free-form sections are always objects (or arrays of row objects). */
export type Diagnostics = Omit<DiagnosticsWire, "anomalies" | "taste_gaps" | "catalog" | "telemetry"> & {
  anomalies: Record<string, unknown>[];
  taste_gaps: Record<string, unknown>[];
  catalog: Record<string, unknown>;
  telemetry: Record<string, unknown>;
};

/** `provenance` is the pack's own JSON file (written by ableton-sample-roulette), passed through. */
export type RoulettePackSummary = Omit<RoulettePackSummaryWire, "provenance"> & {
  provenance: {
    schema_version?: number;
    target_bpm?: number;
    bars?: number;
    lanes?: RoulettePackLane[];
  };
};

/** Narrowed in Rust (`#[ts(type)]`, checked against its producers); derived so it can't drift. */
export type OutputMode = EngineStatus["mode"];

export type RadioCrateType = "none" | "scene" | "label" | "cohort";

export type RouletteLaneName = "drums" | "harmonic" | "bass" | "vocal";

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

// music-core contract types: commands that proxy music-core responses unchanged (Rust passes them
// through as JSON). Checked by hand against music-core's server code; docs/ipc-types-plan.md §16.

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

export type Unlisten = () => void;

// ---------------------------------------------------------------------------- backend

/** A command's arguments, optional when every key is (Tauri reads a missing key as `None`). */
export type CallArgs<K extends keyof Commands> = {} extends Commands[K]["args"]
  ? [args?: Commands[K]["args"]]
  : [args: Commands[K]["args"]];

export interface Backend {
  call<K extends keyof Commands>(cmd: K, ...args: CallArgs<K>): Promise<Commands[K]["ret"]>;
  on<K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void): Promise<Unlisten>;
}

const tauriBackend: Backend = {
  call: <K extends keyof Commands>(cmd: K, ...[args]: CallArgs<K>) =>
    invoke<Commands[K]["ret"]>(cmd, args as Record<string, unknown> | undefined),
  on: <K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void) =>
    listen<EventMap[K]>(event, (e) => cb(e.payload)),
};

/** Loads the browser preview backend on first use, so Tauri builds never evaluate it. */
function lazyPreviewBackend(): Backend {
  let ready: Promise<Backend> | null = null;
  const load = () => (ready ??= import("./previewBackend").then((m) => m.createPreviewBackend()));
  return {
    call: <K extends keyof Commands>(cmd: K, ...args: CallArgs<K>) => load().then((b) => b.call(cmd, ...args)),
    on: <K extends keyof EventMap>(event: K, cb: (payload: EventMap[K]) => void) => load().then((b) => b.on(event, cb)),
  };
}

const backend: Backend = IS_TAURI ? tauriBackend : lazyPreviewBackend();

export const on = backend.on;

export const api = {
  listTracks: () => backend.call("list_tracks"),
  queryLibraryProjection: (query: ProjectionQuery) => backend.call("query_library_projection", { query }),
  fetchTrackWindowBin: (offset: number, limit: number) => backend.call("fetch_track_window_bin", { offset, limit }),
  bulkSelectDenseBin: (denseIds: readonly number[] | Uint32Array): Promise<BulkSelectionSummary> => {
    const packed = encodeDenseSelectionBin(denseIds);
    return IS_TAURI
      ? invoke<BulkSelectionSummary>("bulk_select_dense_bin", packed)
      : backend.call("bulk_select_dense_bin");
  },
  listScenes: () => backend.call("list_scenes"),
  listPlaylists: () => backend.call("list_playlists"),
  getPlaylist: (id: string) => backend.call("get_playlist", { id }),
  createPlaylist: (name: string) => backend.call("create_playlist", { name }),
  mutatePlaylist: (id: string, expectedRevision: number, requestId: string, op: PlaylistMutationOp) =>
    backend.call("mutate_playlist", { id, expectedRevision, requestId, op }),
  revealInFileManager: (paths: string[]) => backend.call("reveal_in_file_manager", { paths }),
  inspectTrackProperties: (items: InspectTrackInput[]) =>
    backend.call("inspect_track_properties", { items }),
  listRecentlyPlayed: (limit = 250) => backend.call("list_recently_played", { limit }),
  loadCoverAtlas: (atlasId: number, mip?: 0 | 1 | 2) =>
    backend.call("load_cover_atlas", { atlasId, mip: mip ?? null }),
  loadUmapPoints: () => backend.call("load_umap_points"),
  loadWaveformPeaks: (trackId: string) => backend.call("load_waveform_peaks", { trackId }),
  diagnostics: () => backend.call("get_diagnostics"),

  playTrack: (
    trackId: string,
    opts: { autoplay?: boolean; omakaseSession?: string; listenMode?: string } = {},
  ) =>
    backend.call("play_track", {
      trackId,
      autoplay: opts.autoplay ?? true,
      omakaseSession: opts.omakaseSession ?? null,
      listenMode: opts.listenMode ?? null,
    }),
  queueNext: (trackId: string | null) => backend.call("queue_next", { trackId }),
  transport: (action: "play" | "pause" | "toggle" | "stop") => backend.call("transport", { action }),
  seek: (positionMs: number) => backend.call("seek", { positionMs: Math.max(0, Math.round(positionMs)) }),
  setVolume: (volume: number) => backend.call("set_volume", { volume }),
  setPitch: (pitch: number) => backend.call("set_pitch", { pitch }),
  setDacLock: (locked: boolean) => backend.call("set_dac_lock", { locked }),
  setStemGains: (gainsDb: [number, number, number, number]) => backend.call("set_stem_gains", { gainsDb }),
  setStemStripOpen: (open: boolean) => backend.call("set_stem_strip_open", { open }),
  previewTrack: (trackId: string, startRatio = 0.35) =>
    backend.call("preview_track", { trackId, startRatio }),
  stopPreview: () => backend.call("stop_preview"),
  engineStatus: () => backend.call("engine_status"),
  listAudioDevices: () => backend.call("list_audio_devices"),
  setAudioDevice: (device: string | null) => backend.call("set_audio_device", { device }),
  getStemCacheStats: () => backend.call("get_stem_cache_stats"),
  pruneStemCache: (clearAll = false) => backend.call("prune_stem_cache", { clearAll }),

  rateTrack: (trackId: string, stars: Stars | null) => backend.call("rate_track", { trackId, stars }),
  surpriseMe: (exclude: string | null, candidateIds?: string[] | null) =>
    backend.call("surprise_me", { exclude, candidateIds: candidateIds ?? null }),
  revealOmakase: (sessionId: string) => backend.call("reveal_omakase", { sessionId }),
  rateOmakase: (sessionId: string, stars: Stars) => backend.call("rate_omakase", { sessionId, stars }),
  stageRoulette: (trackId: string, kind: "track" | "loop" | `radio_${string}` = "track", startMs: number | null = null, endMs: number | null = null) =>
    backend.call("stage_roulette", { trackId, kind, startMs, endMs }),
  listStagedRoulette: () => backend.call("list_staged_roulette"),
  removeStagedRoulette: (itemId: string) => backend.call("remove_staged_roulette", { itemId }),
  updateStagedLane: (itemId: string, laneHint: string) => backend.call("update_staged_lane", { itemId, laneHint }),
  listRoulettePacks: () => backend.call("list_roulette_packs"),
  playLocalPackAudio: (path: string, title?: string, artist?: string) =>
    backend.call("play_local_pack_audio", { path, title: title ?? null, artist: artist ?? null }),
  openPackInShell: (path: string) => backend.call("open_pack_in_shell", { path }),
  searchLoops: (opts: { q?: string; lane?: string; bpm?: number; key?: string; scene?: string; label?: string; bars?: number; limit?: number }) =>
    backend.call("search_loops", opts),
  requestStems: (body: Record<string, unknown>) => backend.call("request_stems", { body }),
  getStemJob: (jobId: string) => backend.call("get_stem_job", { jobId }),

  trackNeighbors: (trackId: string, k = 8) => backend.call("track_neighbors", { trackId, k }),
  hybridSearchCrate: (
    seedTrackId: string | null,
    filter: SmartCrateFilter,
    limit = 16,
  ) => backend.call("hybrid_search_crate", { seedTrackId, filter, limit }),
  localSidecarStatus: () => backend.call("local_sidecar_status"),
  getTasteHeadStatus: () => backend.call("get_taste_head_status"),
  setTasteHeadPaused: (paused: boolean) => backend.call("set_taste_head_paused", { paused }),
  resetTasteHead: () => backend.call("reset_taste_head"),
  recordTasteFeedback: (
    trackId: string,
    signal: "positive_anchor" | "negative_pole",
    seedTrackId: string | null = null,
  ) => backend.call("record_taste_feedback", { trackId, seedTrackId, signal }),
  semanticSearch: (query: string, k = 40) => backend.call("semantic_search", { query, k }),
  geodesic: (from: string, to: string, hops = 8, avoidNegativePoles = true) =>
    backend.call("geodesic", { from, to, hops, avoidNegativePoles }),
  coreSync: () => backend.call("core_sync"),
  coreStatus: () => backend.call("core_status"),
  coreHealth: () => backend.call("core_health"),
  coreEnrichDelta: () => backend.call("core_enrich_delta"),
  radioStart: (params?: Partial<RadioParams>) => backend.call("radio_start", { params: params ?? null }),
  radioStop: () => backend.call("radio_stop"),
  radioUpdateParams: (params: RadioParams) => backend.call("radio_update_params", { params }),
  radioDeckControl: (action: RadioDeckAction) => backend.call("radio_deck_control", { action }),
  radioStatus: () => backend.call("radio_status"),
  loadRadioPeaks: (trackId: string) => backend.call("load_radio_peaks", { trackId }),
  listRadioCrates: () => backend.call("list_radio_crates"),
  getAppConfig: () => backend.call("get_app_config"),
  // Rust fills absent fields from AppConfig::default() (container #[serde(default)]).
  saveAppConfig: (config: Partial<AppConfig>) => backend.call("save_app_config", { config }),
  pickMusicFolder: () => backend.call("pick_music_folder"),
  startLibraryScan: () => backend.call("start_library_scan"),
  getScanStatus: () => backend.call("get_scan_status"),
  detectAiReadiness: () => backend.call("detect_ai_readiness"),
  detectTailscaleStatus: () => backend.call("detect_tailscale_status"),
  generateCoreToken: () => backend.call("generate_core_token"),
  checkForUpdates: () => backend.call("check_for_updates"),
  installUpdate: () => backend.call("install_update"),
  getCudaRuntimeStatus: () => backend.call("get_cuda_runtime_status"),
  installCudaRuntime: () => backend.call("install_cuda_runtime"),
  cancelCudaRuntimeInstall: () => backend.call("cancel_cuda_runtime_install"),
  removeCudaRuntime: () => backend.call("remove_cuda_runtime"),
  getTasteProfile: () => backend.call("get_taste_profile"),
  scoutSnapshot: () => backend.call("scout_snapshot"),
  scoutRefresh: (chaos = 0.5, reroll = false) => backend.call("scout_refresh", { chaos, reroll }),
  scoutRabbitHole: (args: {
    artist: string;
    title: string;
    label?: string | null;
    seedReason?: string | null;
    chaos?: number;
  }) =>
    backend.call("scout_rabbit_hole", {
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
    backend.call("scout_play_preview", {
      itemId: args.itemId,
      artist: args.artist,
      title: args.title,
      existingPreviewUrl: args.existingPreviewUrl ?? null,
    }),
  scoutDismissItem: (itemId: string) => backend.call("scout_dismiss_item", { itemId }),
  scoutMuteEntity: (kind: "artist" | "label", name: string) =>
    backend.call("scout_mute_entity", { kind, name }),
  scoutUnmuteEntity: (kind: "artist" | "label", nameNorm: string) =>
    backend.call("scout_unmute_entity", { kind, nameNorm }),
  scoutWantlistAdd: (args: {
    artist: string;
    title: string;
    label?: string | null;
    releaseDate?: string | null;
    coverUrl?: string | null;
    externalUrl?: string | null;
    source?: string | null;
  }) =>
    backend.call("scout_wantlist_add", {
      artist: args.artist,
      title: args.title,
      label: args.label ?? null,
      releaseDate: args.releaseDate ?? null,
      coverUrl: args.coverUrl ?? null,
      externalUrl: args.externalUrl ?? null,
      source: args.source ?? null,
    }),
  scoutWantlistRemove: (wantId: string) => backend.call("scout_wantlist_remove", { wantId }),
  openExternalUrl: (url: string) => backend.call("open_external_url", { url }),
  pickMoveSources: (pickFiles = false) => backend.call("pick_move_sources", { pickFiles }),
  previewMoveToLibrary: (sources: string[], destinationRoot: string, template: string) =>
    backend.call("preview_move_to_library", { sources, destinationRoot, template }),
  executeMoveToLibrary: (
    sources: string[],
    destinationRoot: string,
    template: string,
    approvedPairs?: ApprovedMovePair[],
  ) =>
    backend.call("execute_move_to_library", {
      sources,
      destinationRoot,
      template,
      approvedPairs: approvedPairs ?? null,
    }),
  cancelMoveToLibrary: (operationId?: string | null) =>
    backend.call("cancel_move_to_library", { operationId: operationId ?? null }),
  undoMoveToLibrary: (operationId: string) =>
    backend.call("undo_move_to_library", { operationId }),
  taggerSearch: (paths: string[], artist?: string | null, album?: string | null) =>
    backend.call("tagger_search", { pathsIn: paths, artist: artist ?? null, album: album ?? null }),
  taggerRelease: (source: string, id: string) => backend.call("tagger_release", { source, id }),
  taggerPreview: (paths: string[], release: ReleaseDetail) =>
    backend.call("tagger_preview", { pathsIn: paths, release }),
  taggerApply: (files: TagApplyFile[], source: string | null, releaseId: string | null, releaseLabel: string | null) =>
    backend.call("tagger_apply", { files, source, releaseId, releaseLabel }),
  /** Undo a tag operation; with `paths`, only on those files (the rest stay undoable). */
  taggerUndo: (operationId: string, paths?: string[]) =>
    backend.call("tagger_undo", { operationId, pathsIn: paths ?? null }),
  taggerUndoCandidates: (paths: string[]) =>
    backend.call("tagger_undo_candidates", { pathsIn: paths }),
  discogsTokenStatus: () => backend.call("discogs_token_status"),
  discogsTokenSet: (token: string) => backend.call("discogs_token_set", { token }),
  discogsTokenClear: () => backend.call("discogs_token_clear"),
  discogsTokenTest: () => backend.call("discogs_token_test"),
  scanIncomingFolders: () => backend.call("scan_incoming_folders"),
  setIncomingFolders: (folders: string[]) => backend.call("set_incoming_folders", { folders }),
  moveToRecycleBin: (pathsToTrash: string[]) =>
    backend.call("move_to_recycle_bin", { pathsToTrash }),
  getShellMenuStatus: () => backend.call("get_shell_menu_status"),
  setShellMenuEnabled: (enabled: boolean) => backend.call("set_shell_menu_enabled", { enabled }),
  drainShellIngress: () => backend.call("drain_shell_ingress"),
};
