// The command and event contract between the Rust backend and the UI (docs/ipc-types-plan.md §5).
//
// Types named here are the generated bindings (src/bindings/, same name as the Rust type),
// except where api.ts narrows a pass-through JSON field or music-core response; those are
// listed in REFINEMENTS in scripts/check-ipc-contract.mjs.

import type {
  CoreEnrichTriggerResponse,
  CoreHealth,
  Diagnostics,
  LoopSearchItem,
  RoulettePackSummary,
  Stars,
  StemJobResponse,
} from "./api";
import type { AiReadiness } from "./bindings/AiReadiness";
import type { AppConfig } from "./bindings/AppConfig";
import type { AppConfigPayload } from "./bindings/AppConfigPayload";
import type { ApprovedMovePair } from "./bindings/ApprovedMovePair";
import type { AudioDeviceInfo } from "./bindings/AudioDeviceInfo";
import type { AudioPositionEvent } from "./bindings/AudioPositionEvent";
import type { BulkSelectionSummary } from "./bindings/BulkSelectionSummary";
import type { CoreStatus } from "./bindings/CoreStatus";
import type { CudaRuntimeProgress } from "./bindings/CudaRuntimeProgress";
import type { CudaRuntimeStatus } from "./bindings/CudaRuntimeStatus";
import type { EngineStatus } from "./bindings/EngineStatus";
import type { HybridTrackHit } from "./bindings/HybridTrackHit";
import type { IncomingScanResult } from "./bindings/IncomingScanResult";
import type { InspectTrackInput } from "./bindings/InspectTrackInput";
import type { LocalSidecarStatus } from "./bindings/LocalSidecarStatus";
import type { MoveExecuteResponse } from "./bindings/MoveExecuteResponse";
import type { MoveExecuteResult } from "./bindings/MoveExecuteResult";
import type { MovePreviewResult } from "./bindings/MovePreviewResult";
import type { MoveProgress } from "./bindings/MoveProgress";
import type { OmakasePick } from "./bindings/OmakasePick";
import type { PlaylistDetail } from "./bindings/PlaylistDetail";
import type { PlaylistMutationOp } from "./bindings/PlaylistMutationOp";
import type { PlaylistMutationResult } from "./bindings/PlaylistMutationResult";
import type { PlaylistSummary } from "./bindings/PlaylistSummary";
import type { PreviewResolved } from "./bindings/PreviewResolved";
import type { ProjectionMeta } from "./bindings/ProjectionMeta";
import type { ProjectionQuery } from "./bindings/ProjectionQuery";
import type { RadioCrates } from "./bindings/RadioCrates";
import type { RadioDeckAction } from "./bindings/RadioDeckAction";
import type { RadioParams } from "./bindings/RadioParams";
import type { RadioStatePayload } from "./bindings/RadioStatePayload";
import type { RecentPlayItem } from "./bindings/RecentPlayItem";
import type { RecycleBinResult } from "./bindings/RecycleBinResult";
import type { ReleaseDetail } from "./bindings/ReleaseDetail";
import type { ResolvedShellBatch } from "./bindings/ResolvedShellBatch";
import type { RevealResult } from "./bindings/RevealResult";
import type { ScanProgress } from "./bindings/ScanProgress";
import type { ScoutMute } from "./bindings/ScoutMute";
import type { ScoutProgress } from "./bindings/ScoutProgress";
import type { ScoutSnapshot } from "./bindings/ScoutSnapshot";
import type { SearchHit } from "./bindings/SearchHit";
import type { ShellMenuStatus } from "./bindings/ShellMenuStatus";
import type { SmartCrateFilter } from "./bindings/SmartCrateFilter";
import type { StagedRouletteItem } from "./bindings/StagedRouletteItem";
import type { StemCacheStats } from "./bindings/StemCacheStats";
import type { TagApplyFile } from "./bindings/TagApplyFile";
import type { TagApplyResult } from "./bindings/TagApplyResult";
import type { TagPreview } from "./bindings/TagPreview";
import type { TagSearchResponse } from "./bindings/TagSearchResponse";
import type { TagUndoCandidate } from "./bindings/TagUndoCandidate";
import type { TailscaleStatus } from "./bindings/TailscaleStatus";
import type { TasteHeadStatus } from "./bindings/TasteHeadStatus";
import type { TasteProfile } from "./bindings/TasteProfile";
import type { Track } from "./bindings/Track";
import type { TrackEndedEvent } from "./bindings/TrackEndedEvent";
import type { TrackPropertiesReport } from "./bindings/TrackPropertiesReport";
import type { TrackStartedEvent } from "./bindings/TrackStartedEvent";
import type { UmapPoint } from "./bindings/UmapPoint";
import type { UpdateInfo } from "./bindings/UpdateInfo";
import type { UpdateProgressEvent } from "./bindings/UpdateProgressEvent";
import type { WantlistItem } from "./bindings/WantlistItem";

/** Every Tauri command: camelCase argument keys (Tauri's default) and the return type.
 *  Rust is the source of truth; `scripts/check-ipc-contract.mjs` fails `npm run check` if this
 *  map and the Rust signatures disagree. */
export interface Commands {
  list_tracks: { args: {}; ret: Track[] };
  query_library_projection: { args: { query: ProjectionQuery }; ret: ProjectionMeta };
  fetch_track_window_bin: { args: { offset: number; limit: number }; ret: ArrayBuffer };
  bulk_select_dense_bin: { args: {}; ret: BulkSelectionSummary };
  list_scenes: { args: {}; ret: Record<string, unknown>[] };
  list_playlists: { args: {}; ret: PlaylistSummary[] };
  get_playlist: { args: { id: string }; ret: PlaylistDetail };
  create_playlist: { args: { name: string }; ret: PlaylistSummary };
  mutate_playlist: { args: { id: string; expectedRevision: number; requestId: string; op: PlaylistMutationOp }; ret: PlaylistMutationResult };
  reveal_in_file_manager: { args: { paths: string[] }; ret: RevealResult };
  inspect_track_properties: { args: { items: InspectTrackInput[] }; ret: TrackPropertiesReport };
  list_recently_played: { args: { limit?: number | null }; ret: RecentPlayItem[] };
  load_cover_atlas: { args: { atlasId: number; mip?: 0 | 1 | 2 | null }; ret: ArrayBuffer };
  load_umap_points: { args: {}; ret: UmapPoint[] };
  load_waveform_peaks: { args: { trackId: string }; ret: ArrayBuffer };
  get_diagnostics: { args: {}; ret: Diagnostics };
  play_track: { args: { trackId: string; autoplay?: boolean | null; omakaseSession?: string | null; listenMode?: string | null }; ret: void };
  queue_next: { args: { trackId?: string | null }; ret: void };
  transport: { args: { action: string }; ret: void };
  seek: { args: { positionMs: number }; ret: void };
  set_volume: { args: { volume: number }; ret: void };
  set_pitch: { args: { pitch: number }; ret: void };
  set_dac_lock: { args: { locked: boolean }; ret: void };
  set_stem_gains: { args: { gainsDb: number[] }; ret: void };
  set_stem_strip_open: { args: { open: boolean }; ret: void };
  preview_track: { args: { trackId: string; startRatio?: number | null }; ret: void };
  stop_preview: { args: {}; ret: void };
  engine_status: { args: {}; ret: EngineStatus };
  list_audio_devices: { args: {}; ret: AudioDeviceInfo[] };
  set_audio_device: { args: { device?: string | null }; ret: void };
  get_stem_cache_stats: { args: {}; ret: StemCacheStats };
  prune_stem_cache: { args: { clearAll: boolean }; ret: StemCacheStats };
  rate_track: { args: { trackId: string; stars?: Stars | null }; ret: void };
  surprise_me: { args: { exclude?: string | null; candidateIds?: string[] | null }; ret: OmakasePick | null };
  reveal_omakase: { args: { sessionId: string }; ret: string | null };
  rate_omakase: { args: { sessionId: string; stars: number }; ret: void };
  stage_roulette: { args: { trackId: string; kind?: string | null; startMs?: number | null; endMs?: number | null }; ret: string };
  list_staged_roulette: { args: {}; ret: StagedRouletteItem[] };
  remove_staged_roulette: { args: { itemId: string }; ret: void };
  update_staged_lane: { args: { itemId: string; laneHint: string }; ret: void };
  list_roulette_packs: { args: {}; ret: RoulettePackSummary[] };
  play_local_pack_audio: { args: { path: string; title?: string | null; artist?: string | null }; ret: void };
  open_pack_in_shell: { args: { path: string }; ret: void };
  search_loops: { args: { q?: string | null; lane?: string | null; bpm?: number | null; key?: string | null; scene?: string | null; label?: string | null; bars?: number | null; limit?: number | null }; ret: { status: string; count: number; loops: LoopSearchItem[] } };
  request_stems: { args: { body: Record<string, unknown> }; ret: StemJobResponse };
  get_stem_job: { args: { jobId: string }; ret: StemJobResponse };
  track_neighbors: { args: { trackId: string; k?: number | null }; ret: SearchHit[] };
  hybrid_search_crate: { args: { seedTrackId?: string | null; filter: SmartCrateFilter; limit?: number | null }; ret: HybridTrackHit[] };
  local_sidecar_status: { args: {}; ret: LocalSidecarStatus };
  get_taste_head_status: { args: {}; ret: TasteHeadStatus };
  set_taste_head_paused: { args: { paused: boolean }; ret: TasteHeadStatus };
  reset_taste_head: { args: {}; ret: TasteHeadStatus };
  record_taste_feedback: { args: { trackId: string; seedTrackId?: string | null; signal: string }; ret: TasteHeadStatus };
  semantic_search: { args: { query: string; k?: number | null }; ret: SearchHit[] };
  geodesic: { args: { from: string; to: string; hops?: number | null; avoidNegativePoles?: boolean | null }; ret: string[] };
  core_sync: { args: {}; ret: unknown };
  core_status: { args: {}; ret: CoreStatus };
  core_health: { args: {}; ret: CoreHealth };
  core_enrich_delta: { args: {}; ret: CoreEnrichTriggerResponse };
  radio_start: { args: { params?: Partial<RadioParams> | null }; ret: void };
  radio_stop: { args: {}; ret: void };
  radio_update_params: { args: { params: RadioParams }; ret: void };
  radio_deck_control: { args: { action: RadioDeckAction }; ret: void };
  radio_status: { args: {}; ret: RadioStatePayload };
  load_radio_peaks: { args: { trackId: string }; ret: ArrayBuffer };
  list_radio_crates: { args: {}; ret: RadioCrates };
  get_app_config: { args: {}; ret: AppConfigPayload };
  save_app_config: { args: { config: Partial<AppConfig> }; ret: AppConfigPayload };
  pick_music_folder: { args: {}; ret: string | null };
  start_library_scan: { args: {}; ret: void };
  get_scan_status: { args: {}; ret: boolean };
  detect_ai_readiness: { args: {}; ret: AiReadiness };
  detect_tailscale_status: { args: {}; ret: TailscaleStatus };
  generate_core_token: { args: {}; ret: string };
  check_for_updates: { args: {}; ret: UpdateInfo };
  install_update: { args: {}; ret: void };
  get_cuda_runtime_status: { args: {}; ret: CudaRuntimeStatus };
  install_cuda_runtime: { args: {}; ret: CudaRuntimeStatus };
  cancel_cuda_runtime_install: { args: {}; ret: void };
  remove_cuda_runtime: { args: {}; ret: CudaRuntimeStatus };
  get_taste_profile: { args: {}; ret: TasteProfile };
  scout_snapshot: { args: {}; ret: ScoutSnapshot };
  scout_refresh: { args: { chaos?: number | null; reroll?: boolean | null }; ret: ScoutSnapshot };
  scout_rabbit_hole: { args: { artist: string; title: string; label?: string | null; seedReason?: string | null; chaos?: number | null }; ret: ScoutSnapshot };
  scout_play_preview: { args: { itemId: string; artist: string; title: string; existingPreviewUrl?: string | null }; ret: PreviewResolved };
  scout_dismiss_item: { args: { itemId: string }; ret: void };
  scout_mute_entity: { args: { kind: string; name: string }; ret: ScoutSnapshot };
  scout_unmute_entity: { args: { kind: string; nameNorm: string }; ret: ScoutMute[] };
  scout_wantlist_add: { args: { artist: string; title: string; label?: string | null; releaseDate?: string | null; coverUrl?: string | null; externalUrl?: string | null; source?: string | null }; ret: WantlistItem[] };
  scout_wantlist_remove: { args: { wantId: string }; ret: WantlistItem[] };
  open_external_url: { args: { url: string }; ret: void };
  pick_move_sources: { args: { pickFiles?: boolean | null }; ret: string[] };
  preview_move_to_library: { args: { sources: string[]; destinationRoot: string; template: string }; ret: MovePreviewResult };
  execute_move_to_library: { args: { sources: string[]; destinationRoot: string; template: string; approvedPairs?: ApprovedMovePair[] | null }; ret: MoveExecuteResponse };
  cancel_move_to_library: { args: { operationId?: string | null }; ret: boolean };
  undo_move_to_library: { args: { operationId: string }; ret: MoveExecuteResult };
  tagger_search: { args: { pathsIn: string[]; artist?: string | null; album?: string | null }; ret: TagSearchResponse };
  tagger_release: { args: { source: string; id: string }; ret: ReleaseDetail };
  tagger_preview: { args: { pathsIn: string[]; release: ReleaseDetail }; ret: TagPreview };
  tagger_apply: { args: { files: TagApplyFile[]; source?: string | null; releaseId?: string | null; releaseLabel?: string | null }; ret: TagApplyResult };
  tagger_undo: { args: { operationId: string; pathsIn?: string[] | null }; ret: TagApplyResult };
  tagger_undo_candidates: { args: { pathsIn: string[] }; ret: TagUndoCandidate[] };
  discogs_token_status: { args: {}; ret: boolean };
  discogs_token_set: { args: { token: string }; ret: boolean };
  discogs_token_clear: { args: {}; ret: void };
  discogs_token_test: { args: {}; ret: string };
  scan_incoming_folders: { args: {}; ret: IncomingScanResult };
  set_incoming_folders: { args: { folders: string[] }; ret: string[] };
  move_to_recycle_bin: { args: { pathsToTrash: string[] }; ret: RecycleBinResult };
  get_shell_menu_status: { args: {}; ret: ShellMenuStatus };
  set_shell_menu_enabled: { args: { enabled: boolean }; ret: ShellMenuStatus };
  drain_shell_ingress: { args: {}; ret: ResolvedShellBatch[] };
}

/** Every event channel and its payload, one per `Channel` constant in src-tauri/src/ipc_events.rs. */
export interface EventMap {
  "audio://status": EngineStatus;
  "audio://position": AudioPositionEvent;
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
  "core://error": string;
  "update-progress": UpdateProgressEvent;
  "cuda-runtime://progress": CudaRuntimeProgress;
  "indexer://progress": ScanProgress;
  "library://updated": ScanProgress;
  "scout://progress": ScoutProgress;
  "file-ops://move-progress": MoveProgress;
  "playlists://updated": number;
}
