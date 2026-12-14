//! Generated TypeScript bindings for the IPC surface (docs/ipc-types-plan.md, step 1).
//!
//! Types derive `ts_rs::TS` **without** `#[ts(export)]`: that attribute generates tests that read
//! `TS_RS_*` from the environment (so `bigint` unless configured) and write into `./bindings` on
//! every `cargo test`. Instead, this one module owns the configuration in code and exports an
//! explicit list of root types (their dependencies follow automatically) to `src/bindings/`.
//!
//! * `bindings_are_fresh` (part of `npm run check`) exports into a temp dir and fails when the
//!   committed `src/bindings/` differs, has a missing file or a stale extra one.
//! * `npm run gen:bindings` (`UPDATE_IPC_BINDINGS=1 cargo test ipc_bindings`) rewrites `src/bindings/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use ts_rs::{Config, TS};

/// 64-bit integers export as `number`: `JSON.parse` never yields a `bigint` (plan §4.1).
/// `usize` is always `number` in ts-rs 12.
fn config(out_dir: &Path) -> Config {
    Config::new().with_large_int("number").with_out_dir(out_dir)
}

/// Every root type the UI sends or receives. Their dependencies are exported with them.
/// Step 2 extends this to the whole IPC surface; step 1 covers one type per serde feature.
fn export_all(out_dir: &Path) {
    let cfg = config(out_dir);
    macro_rules! roots {
        ($($t:ty),* $(,)?) => { $( <$t as TS>::export_all(&cfg).unwrap_or_else(|e| panic!("export {}: {e}", stringify!($t))); )* };
    }
    roots!(
        crate::db::catalog::Track,                       // 64-bit ints, Option, f64 arrays
        crate::db::projection::ProjectionQuery,
        crate::db::projection::ProjectionMeta,
        crate::db::projection::BulkSelectionSummary,
        crate::db::smart_crate::SmartCrateFilter,
        crate::db::taste_head::ProvenanceChip,
        crate::db::taste_head::TasteHeadStatus,
        crate::db::taste_head::LocalSidecarStatus,
        crate::commands::HybridTrackHit,
        crate::db::playlists::PlaylistMutationOp,        // tag = "op", input optionals
        crate::file_ops::MovePreviewItem,                // skip_serializing_if -> optional
        crate::commands::MoveExecuteResponse,            // flatten
        crate::commands::TrackPropertiesSummary,         // HashMap
        crate::tagger::TagApplyFile,                     // BTreeMap with enum keys
        crate::audio::radio::RadioDeckAction,            // tag = "action", Deserialize-only input
        // slice 1: library, playlists, config
        crate::db::catalog::UmapPoint,
        crate::db::telemetry::RecentPlayItem,
        crate::db::catalog::RadioCrates,
        crate::db::playlists::PlaylistSummary,
        crate::db::playlists::PlaylistDetail,
        crate::db::playlists::PlaylistMutationResult,
        crate::config::AppConfig,
        crate::commands::AppConfigPayload,
        // slice 2: audio, radio, events
        crate::audio::engine::EngineStatus,
        crate::commands::StemCacheStats,
        crate::audio::output::AudioDeviceInfo,
        crate::audio::radio::RadioParams,
        crate::audio::radio::RadioStatePayload,
        crate::commands::AudioPositionEvent,
        crate::commands::TrackStartedEvent,
        crate::commands::TrackEndedEvent,
        // slice 3: moves, tagger, scout, sample jar
        crate::file_ops::MovePreviewResult,
        crate::file_ops::MoveExecuteResult,
        crate::file_ops::MoveProgress,
        crate::file_ops::ApprovedMovePair,
        crate::commands::IncomingScanResult,
        crate::os_shell::RecycleBinResult,
        crate::tagger::commands::TagSearchResponse,
        crate::tagger::matcher::ReleaseDetail,
        crate::tagger::TagPreview,
        crate::tagger::TagApplyResult,
        crate::tagger::TagUndoCandidate,
        crate::scout::ScoutSnapshot,
        crate::scout::PreviewResolved,
        crate::scout::ScoutProgress,
        crate::db::telemetry::WantlistItem,
        crate::db::telemetry::ScoutMute,
        crate::db::telemetry::OmakasePick,
        crate::db::telemetry::StagedRouletteItem,
        crate::db::taste::TasteProfile,
        crate::commands::RoulettePackSummary,
        // slice 4: settings, diagnostics, shell, core
        crate::commands::AiReadiness,
        crate::commands::TailscaleStatus,
        crate::commands::UpdateInfo,
        crate::commands::UpdateProgressEvent,
        crate::audio::cuda_runtime::CudaRuntimeStatus,
        crate::audio::cuda_runtime::CudaRuntimeProgress,
        crate::shell_menu::ShellMenuStatus,
        crate::core_client::CoreStatus,
        crate::core_client::SearchHit,
        crate::commands::Diagnostics,
        crate::commands::RevealResult,
        crate::commands::TrackPropertiesReport,
        crate::commands::InspectTrackInput,
        crate::commands::ResolvedShellBatch,
        crate::commands::ResolvedShellOpen,
        crate::db::indexer::ScanProgress,
    );
}

fn bindings_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("src").join("bindings")
}

/// Relative path -> content with line endings normalised (git may check files out as CRLF).
fn read_tree(dir: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(rel, std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n"));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

#[test]
fn bindings_are_fresh() {
    let dest = bindings_dir();
    if std::env::var_os("UPDATE_IPC_BINDINGS").is_some() {
        let _ = std::fs::remove_dir_all(&dest); // drop stale files of removed types
        export_all(&dest);
        return;
    }
    let tmp = std::env::temp_dir().join(format!("music_deck_bindings_{}", uuid::Uuid::new_v4()));
    export_all(&tmp);
    let (fresh, committed) = (read_tree(&tmp), read_tree(&dest));
    let _ = std::fs::remove_dir_all(&tmp);
    let missing: Vec<_> = fresh.keys().filter(|k| !committed.contains_key(*k)).collect();
    let stale: Vec<_> = committed.keys().filter(|k| !fresh.contains_key(*k)).collect();
    let changed: Vec<_> = fresh.iter().filter(|(k, v)| committed.get(*k).is_some_and(|c| c != *v)).map(|(k, _)| k).collect();
    assert!(
        missing.is_empty() && stale.is_empty() && changed.is_empty(),
        "src/bindings is out of date with the Rust types.\n  missing: {missing:?}\n  stale: {stale:?}\n  changed: {changed:?}\nRun `npm run gen:bindings` and commit the result."
    );
}

// ------------------------------------------------------------------- pinned decisions (plan §4)

fn decl<T: TS + 'static>() -> String {
    T::decl(&config(Path::new(".")))
}

/// §4.1: `i64`/`u64` -> number (never bigint), `usize` -> number.
#[test]
fn large_ints_are_numbers() {
    let t = decl::<crate::db::catalog::Track>();
    assert!(t.contains("duration_ms: number | null"), "{t}");
    assert!(t.contains("play_count: number"), "{t}");
    assert!(!t.contains("bigint"), "{t}");
    assert!(decl::<crate::commands::TrackPropertiesSummary>().contains("total_entries: number"));
}

/// §4.2: output `Option` -> `T | null` (key always present); only `skip_serializing_if` fields
/// become optional; input-only optionals become `field?: T | null`.
#[test]
fn optionality() {
    let t = decl::<crate::db::catalog::Track>();
    assert!(t.contains("album_artist: string | null") && !t.contains("album_artist?"), "{t}");
    let item = decl::<crate::file_ops::MovePreviewItem>();
    assert!(item.contains("catalog_match?: string"), "{item}");
    assert!(item.contains("reason: string | null"), "{item}");
    let input = decl::<crate::db::playlists::PlaylistItemInput>();
    assert!(input.contains("cue_locator?: string | null") && input.contains("track_id_hint?: string | null"), "{input}");
    let action = decl::<crate::audio::radio::RadioDeckAction>();
    assert!(action.contains("beats?: number | null"), "{action}");
}

/// §4.3: internally tagged enums -> discriminated unions with the serde spellings.
#[test]
fn tagged_enums() {
    let op = decl::<crate::db::playlists::PlaylistMutationOp>();
    assert!(op.contains("\"op\": \"permanent_sort\"") && op.contains("\"op\": \"delete\""), "{op}");
    assert!(op.contains("skip_existing?: boolean | null"), "{op}");
    let a = decl::<crate::audio::radio::RadioDeckAction>();
    assert!(a.contains("\"action\": \"toggle_hold_a\"") && a.contains("\"action\": \"eject_queue\""), "{a}");
}

/// §4.5: `flatten` inlines the flattened struct's fields (ts-rs 12 emits one flat object, not an
/// intersection), matching the JSON exactly.
#[test]
fn flatten_inlines_fields() {
    let r = decl::<crate::commands::MoveExecuteResponse>();
    assert!(r.contains("moved_tracks: Array<Track>") && r.contains("relinked_playlist_entries: number"), "{r}");
    assert!(r.contains("undo_available: boolean") && r.contains("locked_sources: Array<MovedPair>"), "{r}");
    assert!(!r.contains("result:"), "the flattened field name must not appear: {r}");
}

/// §4.6: maps.
#[test]
fn maps() {
    let s = decl::<crate::commands::TrackPropertiesSummary>();
    assert!(s.contains("codecs: { [key in string]: number }"), "{s}");
    let f = decl::<crate::tagger::TagApplyFile>();
    assert!(f.contains("set: { [key in TagField]?: string }"), "{f}");
    let field = decl::<crate::tagger::TagField>();
    assert!(field.contains("\"album_artist\"") && field.contains("\"musicbrainz_release_group_id\""), "{field}");
}

/// §4.8: a Rust `String` that the UI narrows to a union keeps the union via `#[ts(type)]`.
#[test]
fn type_override_mechanism() {
    #[derive(serde::Serialize, TS)]
    #[allow(dead_code)]
    struct Probe {
        #[ts(type = "\"A\" | \"B\"")]
        deck: String,
    }
    assert!(decl::<Probe>().contains("deck: \"A\" | \"B\""), "{}", decl::<Probe>());
}

/// Plan §6: every exported type has a wire golden. A type passes when its name appears as a word
/// in `ipc_golden.rs`: either a direct golden, or the explicit `NESTED_COVERAGE` list there,
/// which names the parent golden that serialises it.
#[test]
fn every_binding_has_a_golden() {
    let golden = include_str!("ipc_golden.rs");
    let word = |n: &str| {
        golden.match_indices(n).any(|(i, _)| {
            let ok = |c: Option<char>| c.map_or(true, |c| !(c.is_alphanumeric() || c == '_'));
            ok(golden[..i].chars().last()) && ok(golden[i + n.len()..].chars().next())
        })
    };
    let missing: Vec<String> = read_tree(&bindings_dir())
        .keys()
        .map(|f| f.rsplit('/').next().unwrap().trim_end_matches(".ts").to_string())
        .filter(|n| n != "JsonValue" && !word(n)) // serde_json::Value: arbitrary JSON by definition
        .collect();
    assert!(missing.is_empty(), "exported types without a wire golden: {missing:?}");
}

/// Plan §14.3: `String` fields whose binding is narrowed with `#[ts(type = "…")]`.
/// (binding file, TS field, allowed values, producers). A producer is
/// `(source file, region, prefix)`: in that file (outside `#[cfg(test)]`), within the statement
/// that starts at `region` (whole file if empty), every literal written as `<prefix>"x".into()` /
/// `.to_string()` must be an allowed value.
type Producer = (&'static str, &'static str, &'static str);
type Narrowed = (&'static str, &'static str, &'static [&'static str], &'static [Producer]);
const OUTPUT_MODES: &[&str] = &["Shared", "Bit-Perfect", "DSP Active", "DSP Pitch", "32f DJ"];
const MODE_PRODUCERS: &[Producer] = &[
    ("audio/engine.rs", "fn mode_label(&self) -> String {", ""),
    ("audio/engine.rs", "", "mode: "),
    ("audio/engine.rs", "", "output_mode: "),
];
const TAG_SOURCES: &[&str] = &["musicbrainz", "discogs"];
const TAG_SOURCE_PRODUCERS: &[Producer] = &[("tagger/matcher.rs", "", "source: "), ("tagger/sources.rs", "", "source: ")];
const NARROWED: &[Narrowed] = &[
    ("EngineStatus.ts", "mode", OUTPUT_MODES, MODE_PRODUCERS),
    ("TrackStartedEvent.ts", "outputMode", OUTPUT_MODES, MODE_PRODUCERS),
    (
        "MovePreviewItem.ts",
        "status",
        &["ready", "conflict", "blocked", "error"],
        &[("file_ops.rs", "", "status: "), ("file_ops.rs", "let (status, reason) =", "")],
    ),
    ("ScanProgress.ts", "phase", &["scanning", "covers", "done", "error"], &[("db/indexer.rs", "", "phase: "), ("commands/settings.rs", "", "phase: ")]),
    ("ReleaseCandidate.ts", "source", TAG_SOURCES, TAG_SOURCE_PRODUCERS),
    ("ReleaseDetail.ts", "source", TAG_SOURCES, TAG_SOURCE_PRODUCERS),
    ("AiReadiness.ts", "accelerator", &["cuda", "mps", "cpu"], &[("commands/settings.rs", "let accelerator =", "")]),
    (
        "CudaRuntimeProgress.ts",
        "stage",
        &["downloading", "verifying", "extracting", "ready", "cancelled", "error"],
        &[("audio/cuda_runtime.rs", "", "stage: ")],
    ),
];

/// The statement starting at `at`: up to the first `;` outside braces, or the close of a block
/// opened before it (an `fn` body).
/// `src` without its `#[cfg(test)] mod name { … }` blocks, wherever they sit in the file
/// (a test module can be followed by more production code). Braces inside string and char
/// literals are skipped.
fn drop_test_mods(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(at) = rest.find("#[cfg(test)]") {
        let after = &rest[at + "#[cfg(test)]".len()..];
        let head = after.trim_start();
        let is_mod = head.starts_with("mod ") || head.starts_with("pub mod ");
        let open = after.find('{');
        let (true, Some(open)) = (is_mod, open) else {
            out.push_str(&rest[..at + "#[cfg(test)]".len()]);
            rest = after;
            continue;
        };
        out.push_str(&rest[..at]);
        let body = &after[open + 1..];
        let (mut depth, mut in_str, mut esc) = (1i32, false, false);
        let mut end = body.len();
        let bytes = body.as_bytes();
        let mut j = 0;
        while j < bytes.len() {
            let c = bytes[j];
            if in_str {
                if esc {
                    esc = false;
                } else if c == b'\\' {
                    esc = true;
                } else if c == b'"' {
                    in_str = false;
                }
            } else if c == b'"' {
                in_str = true;
            } else if c == b'\'' && j + 2 < bytes.len() && bytes[j + 2] == b'\'' {
                j += 2; // char literal such as '{' or '"'
            } else if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth -= 1;
                if depth == 0 {
                    end = j + 1;
                    break;
                }
            }
            j += 1;
        }
        rest = &body[end..];
    }
    out.push_str(rest);
    out
}

fn statement(src: &str) -> &str {
    let mut depth = 0i32;
    for (j, c) in src.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return &src[..j];
                }
            }
            ';' if depth == 0 => return &src[..j],
            _ => {}
        }
    }
    src
}

/// Literals turned into a `String` at `prefix` inside `region` of `file` (non-test part only).
fn produced_literals((file, region, prefix): &Producer) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(file);
    let full = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
    let src = &*drop_test_mods(&full);
    let regions: Vec<&str> = if region.is_empty() {
        vec![src]
    } else {
        src.match_indices(region).map(|(i, _)| statement(&src[i + region.len()..])).collect()
    };
    let mut out = Vec::new();
    for r in regions {
        // walk the literals in order (so a closing quote is never read as an opening one)
        let mut k = 0;
        while let Some(open) = r[k..].find('"').map(|o| k + o) {
            let Some(close) = r[open + 1..].find('"').map(|c| open + 1 + c) else { break };
            k = close + 1;
            let before = &r[..open];
            let after = &r[close + 1..];
            let made_string = [".into()", ".to_string()", ".to_owned()"].iter().any(|s| after.starts_with(s));
            // `Some("…".into())` is the reason/message next to the value, not the value
            if made_string && before.ends_with(prefix) && !before.ends_with("Some(") {
                out.push(r[open + 1..close].to_string());
            }
        }
    }
    out
}

#[test]
fn narrowed_strings_match_their_producers() {
    let dir = bindings_dir();
    for (file, field, allowed, producers) in NARROWED {
        let union = allowed.iter().map(|v| format!("\"{v}\"")).collect::<Vec<_>>().join(" | ");
        let ts = std::fs::read_to_string(dir.join(file)).unwrap();
        assert!(ts.contains(&format!("{field}: {union},")), "{file}: `{field}` is not `{union}`:\n{ts}");
        let found: Vec<String> = producers.iter().flat_map(produced_literals).collect();
        assert!(!found.is_empty(), "{file}.{field}: producer scan found nothing; markers are stale");
        let bad: Vec<&String> = found.iter().filter(|v| !allowed.contains(&v.as_str())).collect();
        assert!(bad.is_empty(), "{file}.{field}: Rust produces {bad:?}, outside {allowed:?}");
    }
}
