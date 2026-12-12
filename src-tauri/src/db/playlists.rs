//! Read-only foobar2000/M3U playlist discovery + transactional overlay in `telemetry.sqlite`.
//!
//! Invariants (P1-3, P1-4):
//! - Source `.fplite` and `.m3u/.m3u8` files are strictly read-only; nothing is ever written back.
//! - Preserve exact stored order, duplicate occurrences, CUE splits, and unresolved rows.
//! - Never drop wholly-unresolved M3U files or dedupe by catalog track ID.
//! - All playlist edits run in a single `BEGIN IMMEDIATE` transaction with expected-revision check,
//!   bound `request_id` idempotency, disjoint ordinal staging, and revision-checked Undo.
//! - No catalog SQLite I/O or filesystem probing happens while holding the telemetry write lock.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::catalog::Track;
use crate::paths::compare_key;
use super::telemetry::Telemetry;

pub fn fb2k_playlist_dir() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("FB2K_PLAYLIST_DIR") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    std::env::var("APPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|appdata| PathBuf::from(appdata).join("foobar2000-v2").join("playlists-v2.0"))
}

// ------------------------------------------------------------------ types

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RawImportEntry {
    pub locator: String,
    pub cue_locator: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SourcePlaylist {
    pub id: String,
    pub source_kind: String, // "fb2k" | "m3u"
    pub source_key: String,  // foobar GUID or normalized M3U path
    pub default_name: String,
    pub source_revision: String,
    pub entries: Vec<RawImportEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct PlaylistCapabilities {
    pub can_reorder: bool,
    pub can_append: bool,
    pub can_remove: bool,
    pub can_rename: bool,
    pub can_delete: bool,
    pub can_hide: bool,
    pub can_reset: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct PlaylistSummary {
    pub id: String,
    pub name: String,
    pub source_kind: String,   // "native" | "fb2k" | "m3u"
    pub mode: String,          // "live_import" | "snapshot" | "native"
    pub source_status: String, // "native" | "live" | "unchanged" | "source_changed" | "source_missing"
    pub hidden: bool,
    pub revision: i64,
    pub item_count: usize,
    pub unresolved_count: usize,
    pub capabilities: PlaylistCapabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct PlaylistEntry {
    pub entry_id: String,
    pub ordinal: i64,
    pub locator: String,
    pub cue_locator: Option<String>,
    pub track_id: Option<String>,
    pub resolution: String, // "catalog" | "external" | "missing"
    pub display_name: String,
    pub added_at: String,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct PlaylistDetail {
    pub summary: PlaylistSummary,
    pub entries: Vec<PlaylistEntry>,
    pub extra_tracks: Vec<Track>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct PlaylistItemInput {
    pub locator: String,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub cue_locator: Option<String>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub track_id_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PlaylistMutationOp {
    Append {
        items: Vec<PlaylistItemInput>,
        #[serde(default)]
        #[ts(optional = nullable)]
        skip_existing: Option<bool>,
        /// Insert the new entries before this entry (a paste at the focused row); `None` appends.
        #[serde(default)]
        #[ts(optional = nullable)]
        before_entry_id: Option<String>,
    },
    Remove {
        entry_ids: Vec<String>,
    },
    Move {
        entry_ids: Vec<String>,
        before_entry_id: Option<String>,
    },
    PermanentSort {
        ordered_entry_ids: Vec<String>,
    },
    Rename {
        name: String,
    },
    SetHidden {
        hidden: bool,
    },
    Delete,
    Reset,
    Undo {
        operation_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredMutationReceipt {
    revision: i64,
    operation_id: Option<String>,
    inserted_count: usize,
    skipped_count: usize,
    removed_count: usize,
    moved_count: usize,
    deleted: bool,
    /// Entry ids an Append created (a live import gets fresh ids for every row when it
    /// materializes, so the caller cannot find the new rows by diffing).
    #[serde(default)]
    inserted_entry_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct PlaylistMutationResult {
    pub playlist_id: String,
    pub revision: i64,
    pub operation_id: Option<String>,
    pub inserted_count: usize,
    pub skipped_count: usize,
    pub removed_count: usize,
    pub moved_count: usize,
    pub inserted_entry_ids: Vec<String>,
    pub summary: Option<PlaylistSummary>,
    pub entries: Vec<PlaylistEntry>,
    pub extra_tracks: Vec<Track>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredItemRow {
    entry_id: String,
    ordinal: i64,
    locator: String,
    cue_locator: Option<String>,
    track_id_hint: Option<String>,
    added_at: String,
}

#[derive(Debug, Clone)]
struct OverlayRow {
    id: String,
    source_kind: String,
    source_key: Option<String>,
    source_revision: Option<String>,
    mode: String,
    name_override: Option<String>,
    hidden: bool,
    revision: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MigrationSummary {
    pub playlists_migrated: usize,
    pub items_migrated: usize,
    pub orphan_playlists_created: usize,
    pub orphan_items_recovered: usize,
}

// ------------------------------------------------------------------ read-only source discovery

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn is_guidish(s: &str) -> bool {
    let s = s.trim().trim_start_matches('{').trim_end_matches('}');
    s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn read_bytes(p: &Path) -> Option<Vec<u8>> {
    let mut f = fs::File::open(p).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn bytes_to_text(buf: &[u8]) -> String {
    let s = String::from_utf8_lossy(buf).into_owned();
    s.trim_start_matches('\u{feff}').to_string()
}

/// `(id, display name)` pairs from `index.txt`, in file order.
fn parse_index(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Option<(&str, &str)> = ['\t', ':', '=', '|']
            .iter()
            .find_map(|sep| line.split_once(*sep).filter(|(a, b)| is_guidish(a) || is_guidish(b)));
        match parts {
            Some((a, b)) if is_guidish(a) => out.push((a.trim().to_string(), b.trim().to_string())),
            Some((a, b)) => out.push((b.trim().to_string(), a.trim().to_string())),
            None => {
                let stem = line.trim_end_matches(".fplite").to_string();
                out.push((stem.clone(), stem));
            }
        }
    }
    out
}

fn find_fplite(dir: &Path, id: &str, all: &[PathBuf]) -> Option<PathBuf> {
    let bare = id.trim_start_matches('{').trim_end_matches('}');
    for cand in [format!("playlist-{bare}.fplite"), format!("{bare}.fplite"), format!("{id}.fplite")] {
        let p = dir.join(&cand);
        if p.is_file() {
            return Some(p);
        }
    }
    let lower = bare.to_ascii_lowercase();
    all.iter()
        .find(|p| {
            p.file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase().contains(&lower))
                .unwrap_or(false)
        })
        .cloned()
}

/// Splits a raw playlist line into `(locator, cue_locator)` while preserving CUE subsong markers
/// such as `album.cue|3` or `album.cue#03` without rewriting media identity.
pub fn split_raw_locator(raw_line: &str) -> RawImportEntry {
    let trimmed = raw_line.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(cue_pos) = lower.find(".cue") {
        let after = cue_pos + 4;
        if let Some(rest) = trimmed.get(after..) {
            if let Some(sub) = rest.strip_prefix('|').or_else(|| rest.strip_prefix('#')) {
                let loc = trimmed[..after].to_string();
                let cue_sub = sub.trim();
                return RawImportEntry {
                    locator: loc,
                    cue_locator: if cue_sub.is_empty() {
                        Some("cue".to_string())
                    } else {
                        Some(cue_sub.to_string())
                    },
                };
            }
        }
    }
    RawImportEntry {
        locator: trimmed.to_string(),
        cue_locator: None,
    }
}

fn parse_fplite_raw(text: &str) -> Vec<RawImportEntry> {
    let mut entries = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        entries.push(split_raw_locator(line));
    }
    entries
}

fn parse_m3u_raw(text: &str, parent: &Path) -> Vec<RawImportEntry> {
    let mut entries = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parsed = split_raw_locator(line);
        let b = parsed.locator.as_bytes();
        let is_win_drive = b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'\\' || b[2] == b'/');
        let loc = if Path::new(&parsed.locator).is_absolute()
            || is_win_drive
            || parsed.locator.starts_with("file://")
            || parsed.locator.starts_with("\\\\")
        {
            parsed.locator
        } else {
            parent.join(&parsed.locator).to_string_lossy().to_string()
        };
        entries.push(RawImportEntry {
            locator: loc,
            cue_locator: parsed.cue_locator,
        });
    }
    entries
}

pub fn discover_sources() -> Result<Vec<SourcePlaylist>, String> {
    let fb2k = fb2k_playlist_dir();
    let folders = crate::config::get().library_folders;
    discover_sources_from(fb2k.as_deref(), &folders)
}

pub fn discover_sources_from(fb2k_dir: Option<&Path>, library_folders: &[String]) -> Result<Vec<SourcePlaylist>, String> {
    let mut out = Vec::new();
    let mut seen_keys: HashSet<(String, String)> = HashSet::new();

    if let Some(dir) = fb2k_dir {
        if dir.is_dir() {
            let all: Vec<PathBuf> = fs::read_dir(dir)
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().map(|e| e.eq_ignore_ascii_case("fplite")).unwrap_or(false))
                .collect();

            let mut index_entries = read_bytes(&dir.join("index.txt"))
                .map(|b| parse_index(&bytes_to_text(&b)))
                .unwrap_or_default();
            if index_entries.is_empty() {
                index_entries = all
                    .iter()
                    .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
                    .map(|s| (s.clone(), s))
                    .collect();
            }

            for (guid, name) in index_entries {
                let Some(file) = find_fplite(dir, &guid, &all) else { continue };
                let Some(raw_bytes) = read_bytes(&file) else { continue };
                let source_revision = blake3::hash(&raw_bytes).to_hex().to_string();
                let entries = parse_fplite_raw(&bytes_to_text(&raw_bytes));
                let key = guid.clone();
                if !seen_keys.insert(("fb2k".to_string(), key.clone())) {
                    continue;
                }
                out.push(SourcePlaylist {
                    id: guid,
                    source_kind: "fb2k".to_string(),
                    source_key: key,
                    default_name: if name.trim().is_empty() { "Untitled".into() } else { name },
                    source_revision,
                    entries,
                });
            }
        }
    }

    // Cross-platform M3U / M3U8 discovery inside configured library folders (depth <= 2).
    // P1-4: Preserve wholly-unresolved M3U files (only skip completely empty files).
    for folder in library_folders {
        let root = crate::paths::to_unc_path(folder);
        if !root.is_dir() {
            continue;
        }
        for entry in walkdir::WalkDir::new(&root).max_depth(2).into_iter().filter_map(Result::ok) {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let is_m3u = p
                .extension()
                .map(|e| e.eq_ignore_ascii_case("m3u") || e.eq_ignore_ascii_case("m3u8"))
                .unwrap_or(false);
            if !is_m3u {
                continue;
            }
            let Some(raw_bytes) = read_bytes(p) else { continue };
            let source_revision = blake3::hash(&raw_bytes).to_hex().to_string();
            let parent = p.parent().unwrap_or(&root);
            let entries = parse_m3u_raw(&bytes_to_text(&raw_bytes), parent);
            if entries.is_empty() {
                continue;
            }
            let source_key = compare_key(&p.to_string_lossy());
            if !seen_keys.insert(("m3u".to_string(), source_key.clone())) {
                continue;
            }
            let default_name = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Playlist".into());
            let id = format!("m3u:{source_key}");
            out.push(SourcePlaylist {
                id,
                source_kind: "m3u".to_string(),
                source_key,
                default_name,
                source_revision,
                entries,
            });
        }
    }

    Ok(out)
}

// ------------------------------------------------------------------ legacy migration

const LEGACY_MIGRATION_KEY: &str = "legacy_playlist_additions_v1";

/// Idempotently migrates legacy `playlist_additions` rows (in original `id ASC` order) into the
/// transactional overlay without deleting the legacy table (preserving rollback parity).
pub fn ensure_legacy_migration(tel: &mut Telemetry, sources: &[SourcePlaylist]) -> Result<MigrationSummary, String> {
    let existing: Option<String> = tel
        .conn()
        .query_row(
            "SELECT summary_json FROM playlist_migrations WHERE migration_key = ?1",
            params![LEGACY_MIGRATION_KEY],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some(json) = existing {
        return serde_json::from_str(&json).map_err(|e| format!("migration summary parse: {e}"));
    }

    let source_map: HashMap<&str, &SourcePlaylist> = sources.iter().map(|s| (s.id.as_str(), s)).collect();
    let ts = now_iso();

    let tx = tel
        .conn_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("migration tx: {e}"))?;

    // Re-check inside immediate transaction.
    let inside: Option<String> = tx
        .query_row(
            "SELECT summary_json FROM playlist_migrations WHERE migration_key = ?1",
            params![LEGACY_MIGRATION_KEY],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some(json) = inside {
        tx.commit().map_err(|e| e.to_string())?;
        return serde_json::from_str(&json).map_err(|e| format!("migration summary parse: {e}"));
    }

    // Read legacy additions strictly in original `id ASC` order.
    let mut grouped: Vec<(String, Vec<(String, String, String)>)> = Vec::new();
    let mut group_idx: HashMap<String, usize> = HashMap::new();
    {
        let mut st = tx
            .prepare("SELECT playlist_id, track_id, path, added_at FROM playlist_additions ORDER BY id ASC")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (pl_id, track_id, path, added_at) = row.map_err(|e| e.to_string())?;
            let idx = match group_idx.get(&pl_id) {
                Some(&i) => i,
                None => {
                    let i = grouped.len();
                    group_idx.insert(pl_id.clone(), i);
                    grouped.push((pl_id, Vec::new()));
                    i
                }
            };
            grouped[idx].1.push((track_id, path, added_at));
        }
    }

    let mut summary = MigrationSummary::default();

    for (legacy_pl_id, additions) in grouped {
        if additions.is_empty() {
            continue;
        }
        if let Some(src) = source_map.get(legacy_pl_id.as_str()) {
            // Check if overlay already exists; if not, create snapshot from source + append legacy additions.
            let exists: bool = tx
                .query_row("SELECT 1 FROM playlists WHERE id = ?1", params![src.id], |_| Ok(true))
                .optional()
                .map_err(|e| e.to_string())?
                .unwrap_or(false);
            if !exists {
                tx.execute(
                    "INSERT INTO playlists (id, source_kind, source_key, source_revision, mode, name_override, hidden, revision, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, 'snapshot', NULL, 0, 1, ?5, ?5)",
                    params![src.id, src.source_kind, src.source_key, src.source_revision, ts],
                )
                .map_err(|e| e.to_string())?;
                let mut ord: i64 = 0;
                for raw in &src.entries {
                    let entry_id = uuid::Uuid::new_v4().to_string();
                    tx.execute(
                        "INSERT INTO playlist_items (entry_id, playlist_id, ordinal, locator, cue_locator, track_id_hint, added_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
                        params![entry_id, src.id, ord, raw.locator, raw.cue_locator, ts],
                    )
                    .map_err(|e| e.to_string())?;
                    ord += 1;
                }
                for (track_id, path, added_at) in &additions {
                    let entry_id = uuid::Uuid::new_v4().to_string();
                    let hint = if track_id.trim().is_empty() { None } else { Some(track_id.as_str()) };
                    tx.execute(
                        "INSERT INTO playlist_items (entry_id, playlist_id, ordinal, locator, cue_locator, track_id_hint, added_at)
                         VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6)",
                        params![entry_id, src.id, ord, path, hint, added_at],
                    )
                    .map_err(|e| e.to_string())?;
                    ord += 1;
                    summary.items_migrated += 1;
                }
                summary.playlists_migrated += 1;
            }
        } else {
            // Orphan legacy additions: preserve in a recoverable native playlist.
            let recovered_id = format!("recovered:{}", legacy_pl_id);
            let exists: bool = tx
                .query_row("SELECT 1 FROM playlists WHERE id = ?1", params![recovered_id], |_| Ok(true))
                .optional()
                .map_err(|e| e.to_string())?
                .unwrap_or(false);
            if !exists {
                let short_id: String = legacy_pl_id.chars().take(16).collect();
                let name = format!("Recovered Additions ({short_id})");
                tx.execute(
                    "INSERT INTO playlists (id, source_kind, source_key, source_revision, mode, name_override, hidden, revision, created_at, updated_at)
                     VALUES (?1, 'native', NULL, NULL, 'native', ?2, 0, 1, ?3, ?3)",
                    params![recovered_id, name, ts],
                )
                .map_err(|e| e.to_string())?;
                for (ord, (track_id, path, added_at)) in additions.iter().enumerate() {
                    let entry_id = uuid::Uuid::new_v4().to_string();
                    let hint = if track_id.trim().is_empty() { None } else { Some(track_id.as_str()) };
                    tx.execute(
                        "INSERT INTO playlist_items (entry_id, playlist_id, ordinal, locator, cue_locator, track_id_hint, added_at)
                         VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6)",
                        params![entry_id, recovered_id, ord as i64, path, hint, added_at],
                    )
                    .map_err(|e| e.to_string())?;
                    summary.orphan_items_recovered += 1;
                }
                summary.orphan_playlists_created += 1;
            }
        }
    }

    let summary_json = serde_json::to_string(&summary).map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO playlist_migrations (migration_key, migrated_at, summary_json) VALUES (?1, ?2, ?3)",
        params![LEGACY_MIGRATION_KEY, ts, summary_json],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(summary)
}

// ------------------------------------------------------------------ resolution & capabilities

fn capabilities_for(source_kind: &str, mode: &str, source_present: bool) -> PlaylistCapabilities {
    let is_native = source_kind == "native";
    let is_snapshot = mode == "snapshot";
    PlaylistCapabilities {
        can_reorder: true,
        can_append: true,
        can_remove: true,
        can_rename: true,
        can_delete: is_native,
        can_hide: !is_native,
        can_reset: !is_native && is_snapshot && source_present,
    }
}

fn display_name_from_locator(locator: &str, cue_locator: Option<&str>) -> String {
    let stripped = locator.trim().strip_prefix("file://").unwrap_or(locator.trim());
    let disp = crate::paths::display_path(stripped);
    let base = Path::new(&disp)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| disp.clone());
    match cue_locator {
        Some(sub) if !sub.is_empty() => format!("{base} [CUE #{sub}]"),
        _ => base,
    }
}

fn resolve_stored_items(
    items: &[StoredItemRow],
    path_index: &HashMap<String, String>,
    resolve_ext: &mut impl FnMut(&str) -> Option<Track>,
) -> (Vec<PlaylistEntry>, Vec<Track>, usize) {
    let mut entries = Vec::with_capacity(items.len());
    let mut extra_tracks = Vec::new();
    let mut seen_extra: HashSet<String> = HashSet::new();
    let mut unresolved = 0usize;

    for row in items {
        let norm = compare_key(&row.locator);
        let (track_id, resolution) = if row.cue_locator.is_some() {
            // For CUE splits, prefer explicit catalog hint if present so distinct CUE tracks
            // sharing one audio file don't collapse to the same track_id.
            if let Some(hint) = row.track_id_hint.as_deref().filter(|h| !h.is_empty() && !h.starts_with("ext:")) {
                (Some(hint.to_string()), "catalog".to_string())
            } else if let Some(cat_id) = path_index.get(&norm) {
                (Some(cat_id.clone()), "catalog".to_string())
            } else if let Some(ext) = resolve_ext(&row.locator) {
                let eid = ext.id.clone();
                if seen_extra.insert(eid.clone()) {
                    extra_tracks.push(ext);
                }
                (Some(eid), "external".to_string())
            } else {
                unresolved += 1;
                (None, "missing".to_string())
            }
        } else if let Some(cat_id) = path_index.get(&norm) {
            (Some(cat_id.clone()), "catalog".to_string())
        } else if let Some(ext) = resolve_ext(&row.locator) {
            let eid = ext.id.clone();
            if seen_extra.insert(eid.clone()) {
                extra_tracks.push(ext);
            }
            (Some(eid), "external".to_string())
        } else {
            unresolved += 1;
            (None, "missing".to_string())
        };

        entries.push(PlaylistEntry {
            entry_id: row.entry_id.clone(),
            ordinal: row.ordinal,
            locator: row.locator.clone(),
            cue_locator: row.cue_locator.clone(),
            track_id,
            resolution,
            display_name: display_name_from_locator(&row.locator, row.cue_locator.as_deref()),
            added_at: row.added_at.clone(),
        });
    }

    (entries, extra_tracks, unresolved)
}

fn load_overlay_rows(conn: &rusqlite::Connection) -> Result<Vec<OverlayRow>, String> {
    let mut st = conn
        .prepare(
            "SELECT id, source_kind, source_key, source_revision, mode, name_override, hidden, revision
             FROM playlists
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| {
            Ok(OverlayRow {
                id: r.get(0)?,
                source_kind: r.get(1)?,
                source_key: r.get(2)?,
                source_revision: r.get(3)?,
                mode: r.get(4)?,
                name_override: r.get(5)?,
                hidden: r.get::<_, i64>(6)? != 0,
                revision: r.get(7)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

fn load_overlay_row(conn: &rusqlite::Connection, id: &str) -> Result<Option<OverlayRow>, String> {
    conn.query_row(
        "SELECT id, source_kind, source_key, source_revision, mode, name_override, hidden, revision
         FROM playlists WHERE id = ?1",
        params![id],
        |r| {
            Ok(OverlayRow {
                id: r.get(0)?,
                source_kind: r.get(1)?,
                source_key: r.get(2)?,
                source_revision: r.get(3)?,
                mode: r.get(4)?,
                name_override: r.get(5)?,
                hidden: r.get::<_, i64>(6)? != 0,
                revision: r.get(7)?,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

fn load_playlist_items(conn: &rusqlite::Connection, playlist_id: &str) -> Result<Vec<StoredItemRow>, String> {
    let mut st = conn
        .prepare(
            "SELECT entry_id, ordinal, locator, cue_locator, track_id_hint, added_at
             FROM playlist_items
             WHERE playlist_id = ?1
             ORDER BY ordinal ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map(params![playlist_id], |r| {
            Ok(StoredItemRow {
                entry_id: r.get(0)?,
                ordinal: r.get(1)?,
                locator: r.get(2)?,
                cue_locator: r.get(3)?,
                track_id_hint: r.get(4)?,
                added_at: r.get(5)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

fn synthetic_live_items(playlist_id: &str, entries: &[RawImportEntry]) -> Vec<StoredItemRow> {
    entries
        .iter()
        .enumerate()
        .map(|(i, raw)| StoredItemRow {
            entry_id: format!("live:{playlist_id}:{i}"),
            ordinal: i as i64,
            locator: raw.locator.clone(),
            cue_locator: raw.cue_locator.clone(),
            track_id_hint: None,
            added_at: String::new(),
        })
        .collect()
}

fn count_unresolved_fast(items: &[StoredItemRow], path_index: &HashMap<String, String>) -> usize {
    items
        .iter()
        .filter(|row| {
            if row.cue_locator.is_some()
                && row
                    .track_id_hint
                    .as_deref()
                    .map(|h| !h.is_empty() && !h.starts_with("ext:"))
                    .unwrap_or(false)
            {
                return false;
            }
            if path_index.contains_key(&compare_key(&row.locator)) {
                return false;
            }
            let stripped = row.locator.trim().strip_prefix("file://").unwrap_or(row.locator.trim());
            !crate::paths::to_unc_path(stripped).is_file()
        })
        .count()
}

// ------------------------------------------------------------------ public API

pub fn list_playlists(
    tel: &mut Telemetry,
    sources: &[SourcePlaylist],
    path_index: &HashMap<String, String>,
) -> Result<Vec<PlaylistSummary>, String> {
    ensure_legacy_migration(tel, sources)?;
    let overlays = load_overlay_rows(tel.conn())?;
    let overlay_by_id: HashMap<&str, &OverlayRow> = overlays.iter().map(|o| (o.id.as_str(), o)).collect();
    let source_by_id: HashMap<&str, &SourcePlaylist> = sources.iter().map(|s| (s.id.as_str(), s)).collect();

    let mut out = Vec::new();
    let mut emitted: HashSet<String> = HashSet::new();

    // 1. Native playlists first (in creation order).
    for ov in overlays.iter().filter(|o| o.source_kind == "native") {
        let items = load_playlist_items(tel.conn(), &ov.id)?;
        let unresolved_count = count_unresolved_fast(&items, path_index);
        out.push(PlaylistSummary {
            id: ov.id.clone(),
            name: ov.name_override.clone().unwrap_or_else(|| "Untitled Playlist".into()),
            source_kind: ov.source_kind.clone(),
            mode: ov.mode.clone(),
            source_status: "native".to_string(),
            hidden: ov.hidden,
            revision: ov.revision,
            item_count: items.len(),
            unresolved_count,
            capabilities: capabilities_for(&ov.source_kind, &ov.mode, false),
        });
        emitted.insert(ov.id.clone());
    }

    // 2. Live discovered imported playlists (preserving foobar2000 index.txt / M3U discovery order).
    for src in sources {
        emitted.insert(src.id.clone());
        if let Some(ov) = overlay_by_id.get(src.id.as_str()) {
            let (items, source_status) = if ov.mode == "snapshot" {
                let items = load_playlist_items(tel.conn(), &ov.id)?;
                let status = if ov.source_revision.as_deref() == Some(src.source_revision.as_str()) {
                    "unchanged"
                } else {
                    "source_changed"
                };
                (items, status.to_string())
            } else {
                (synthetic_live_items(&src.id, &src.entries), "live".to_string())
            };
            let unresolved_count = count_unresolved_fast(&items, path_index);
            out.push(PlaylistSummary {
                id: src.id.clone(),
                name: ov.name_override.clone().unwrap_or_else(|| src.default_name.clone()),
                source_kind: src.source_kind.clone(),
                mode: ov.mode.clone(),
                source_status,
                hidden: ov.hidden,
                revision: ov.revision,
                item_count: items.len(),
                unresolved_count,
                capabilities: capabilities_for(&src.source_kind, &ov.mode, true),
            });
        } else {
            let items = synthetic_live_items(&src.id, &src.entries);
            let unresolved_count = count_unresolved_fast(&items, path_index);
            out.push(PlaylistSummary {
                id: src.id.clone(),
                name: src.default_name.clone(),
                source_kind: src.source_kind.clone(),
                mode: "live_import".to_string(),
                source_status: "live".to_string(),
                hidden: false,
                revision: 1,
                item_count: items.len(),
                unresolved_count,
                capabilities: capabilities_for(&src.source_kind, "live_import", true),
            });
        }
    }

    // 3. Snapshotted or renamed imported playlists whose source file is now missing on disk.
    for ov in &overlays {
        if emitted.contains(&ov.id) {
            continue;
        }
        let items = if ov.mode == "snapshot" {
            load_playlist_items(tel.conn(), &ov.id)?
        } else {
            Vec::new()
        };
        let unresolved_count = count_unresolved_fast(&items, path_index);
        let fallback_name = ov
            .name_override
            .clone()
            .or_else(|| ov.source_key.clone())
            .unwrap_or_else(|| ov.id.clone());
        let _ = source_by_id;
        out.push(PlaylistSummary {
            id: ov.id.clone(),
            name: fallback_name,
            source_kind: ov.source_kind.clone(),
            mode: ov.mode.clone(),
            source_status: "source_missing".to_string(),
            hidden: ov.hidden,
            revision: ov.revision,
            item_count: items.len(),
            unresolved_count,
            capabilities: capabilities_for(&ov.source_kind, &ov.mode, false),
        });
    }

    Ok(out)
}

pub fn get_playlist(
    tel: &mut Telemetry,
    id: &str,
    sources: &[SourcePlaylist],
    path_index: &HashMap<String, String>,
    resolve_ext: &mut impl FnMut(&str) -> Option<Track>,
) -> Result<PlaylistDetail, String> {
    ensure_legacy_migration(tel, sources)?;
    let ov = load_overlay_row(tel.conn(), id)?;
    let src = sources.iter().find(|s| s.id == id);

    let (summary_base, stored_items) = match (ov, src) {
        (Some(ov), Some(src)) => {
            let (items, status) = if ov.mode == "snapshot" {
                let items = load_playlist_items(tel.conn(), &ov.id)?;
                let st = if ov.source_revision.as_deref() == Some(src.source_revision.as_str()) {
                    "unchanged"
                } else {
                    "source_changed"
                };
                (items, st.to_string())
            } else {
                (synthetic_live_items(&src.id, &src.entries), "live".to_string())
            };
            let s = PlaylistSummary {
                id: src.id.clone(),
                name: ov.name_override.unwrap_or_else(|| src.default_name.clone()),
                source_kind: src.source_kind.clone(),
                mode: ov.mode.clone(),
                source_status: status,
                hidden: ov.hidden,
                revision: ov.revision,
                item_count: items.len(),
                unresolved_count: 0,
                capabilities: capabilities_for(&src.source_kind, &ov.mode, true),
            };
            (s, items)
        }
        (None, Some(src)) => {
            let items = synthetic_live_items(&src.id, &src.entries);
            let s = PlaylistSummary {
                id: src.id.clone(),
                name: src.default_name.clone(),
                source_kind: src.source_kind.clone(),
                mode: "live_import".to_string(),
                source_status: "live".to_string(),
                hidden: false,
                revision: 1,
                item_count: items.len(),
                unresolved_count: 0,
                capabilities: capabilities_for(&src.source_kind, "live_import", true),
            };
            (s, items)
        }
        (Some(ov), None) => {
            let items = if ov.mode == "snapshot" || ov.source_kind == "native" {
                load_playlist_items(tel.conn(), &ov.id)?
            } else {
                Vec::new()
            };
            let status = if ov.source_kind == "native" {
                "native".to_string()
            } else {
                "source_missing".to_string()
            };
            let name = ov
                .name_override
                .or_else(|| ov.source_key.clone())
                .unwrap_or_else(|| ov.id.clone());
            let s = PlaylistSummary {
                id: ov.id.clone(),
                name,
                source_kind: ov.source_kind.clone(),
                mode: ov.mode.clone(),
                source_status: status,
                hidden: ov.hidden,
                revision: ov.revision,
                item_count: items.len(),
                unresolved_count: 0,
                capabilities: capabilities_for(&ov.source_kind, &ov.mode, false),
            };
            (s, items)
        }
        (None, None) => return Err(format!("NOT_FOUND: playlist '{id}' does not exist")),
    };

    let (entries, extra_tracks, unresolved_count) = resolve_stored_items(&stored_items, path_index, resolve_ext);
    let mut summary = summary_base;
    summary.item_count = entries.len();
    summary.unresolved_count = unresolved_count;
    Ok(PlaylistDetail {
        summary,
        entries,
        extra_tracks,
    })
}

pub fn create_playlist(tel: &mut Telemetry, name: &str) -> Result<PlaylistSummary, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("INVALID: playlist name cannot be empty".to_string());
    }
    let id = format!("pl:{}", uuid::Uuid::new_v4());
    let ts = now_iso();
    let tx = tel
        .conn_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("create_playlist tx: {e}"))?;
    tx.execute(
        "INSERT INTO playlists (id, source_kind, source_key, source_revision, mode, name_override, hidden, revision, created_at, updated_at)
         VALUES (?1, 'native', NULL, NULL, 'native', ?2, 0, 1, ?3, ?3)",
        params![id, trimmed, ts],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;

    Ok(PlaylistSummary {
        id,
        name: trimmed.to_string(),
        source_kind: "native".to_string(),
        mode: "native".to_string(),
        source_status: "native".to_string(),
        hidden: false,
        revision: 1,
        item_count: 0,
        unresolved_count: 0,
        capabilities: capabilities_for("native", "native", false),
    })
}

/// Atomically rewrites dense `0..N-1` ordinals for `ordered_entry_ids` inside `tx` using a
/// disjoint negative staging range so `UNIQUE(playlist_id, ordinal)` is never violated.
fn reindex_ordinals_staged(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: &str,
    ordered_entry_ids: &[String],
) -> Result<(), String> {
    tx.execute(
        "UPDATE playlist_items SET ordinal = -(ordinal + 1000000) WHERE playlist_id = ?1",
        params![playlist_id],
    )
    .map_err(|e| format!("stage ordinals: {e}"))?;
    let mut st = tx
        .prepare("UPDATE playlist_items SET ordinal = ?1 WHERE playlist_id = ?2 AND entry_id = ?3")
        .map_err(|e| e.to_string())?;
    for (idx, entry_id) in ordered_entry_ids.iter().enumerate() {
        let updated = st
            .execute(params![idx as i64, playlist_id, entry_id])
            .map_err(|e| format!("assign ordinal {idx}: {e}"))?;
        if updated != 1 {
            return Err(format!("INVALID: entry_id '{entry_id}' missing during reindex"));
        }
    }
    Ok(())
}

fn record_undo(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: &str,
    resulting_revision: i64,
    prior_revision: i64,
    prior_mode: &str,
    prior_name: Option<&str>,
    prior_hidden: bool,
    prior_items: &[StoredItemRow],
    ts: &str,
) -> Result<String, String> {
    let op_id = uuid::Uuid::new_v4().to_string();
    let prior_items_json = serde_json::to_string(prior_items).map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO playlist_undo_log
            (operation_id, playlist_id, resulting_revision, prior_revision, prior_mode, prior_name, prior_hidden, prior_items_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            op_id,
            playlist_id,
            resulting_revision,
            prior_revision,
            prior_mode,
            prior_name,
            if prior_hidden { 1i64 } else { 0i64 },
            prior_items_json,
            ts
        ],
    )
    .map_err(|e| format!("record undo: {e}"))?;
    Ok(op_id)
}

pub fn mutate_playlist(
    tel: &mut Telemetry,
    id: &str,
    expected_revision: i64,
    request_id: &str,
    op: PlaylistMutationOp,
    sources: &[SourcePlaylist],
    path_index: &HashMap<String, String>,
    resolve_ext: &mut impl FnMut(&str) -> Option<Track>,
) -> Result<PlaylistMutationResult, String> {
    ensure_legacy_migration(tel, sources)?;
    let req_id = request_id.trim();
    if req_id.is_empty() {
        return Err("INVALID: request_id is required".to_string());
    }
    let op_json = serde_json::to_string(&op).map_err(|e| e.to_string())?;
    let req_hash = blake3::hash(format!("{id}|{op_json}").as_bytes()).to_hex().to_string();
    let src_opt = sources.iter().find(|s| s.id == id);
    let ts = now_iso();

    let receipt: StoredMutationReceipt = {
        let tx = tel
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("mutate_playlist tx: {e}"))?;

        // 1. Idempotency check bound to request_id + request_hash.
        if let Some((saved_hash, saved_json)) = tx
            .query_row(
                "SELECT request_hash, response_json FROM playlist_mutations WHERE request_id = ?1",
                params![req_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?
        {
            if saved_hash != req_hash {
                return Err("INVALID: request_id reused with different operation payload".to_string());
            }
            tx.commit().map_err(|e| e.to_string())?;
            serde_json::from_str(&saved_json).map_err(|e| format!("parse cached receipt: {e}"))?
        } else {
            // 2. Load current overlay or synthesize live_import metadata.
            let existing = load_overlay_row(&tx, id)?;
            let (cur_rev, cur_kind, cur_key, cur_src_rev, cur_mode, cur_name, cur_hidden) = match (&existing, src_opt) {
                (Some(ov), _) => (
                    ov.revision,
                    ov.source_kind.clone(),
                    ov.source_key.clone(),
                    ov.source_revision.clone(),
                    ov.mode.clone(),
                    ov.name_override.clone(),
                    ov.hidden,
                ),
                (None, Some(src)) => (
                    1i64,
                    src.source_kind.clone(),
                    Some(src.source_key.clone()),
                    Some(src.source_revision.clone()),
                    "live_import".to_string(),
                    None,
                    false,
                ),
                (None, None) => return Err(format!("NOT_FOUND: playlist '{id}' does not exist")),
            };

            if cur_rev != expected_revision {
                return Err(format!(
                    "CONFLICT: revision mismatch (expected {expected_revision}, actual {cur_rev})"
                ));
            }

            let next_rev = cur_rev + 1;
            let mut inserted_count = 0usize;
            let mut inserted_entry_ids: Vec<String> = Vec::new();
            let mut skipped_count = 0usize;
            let mut removed_count = 0usize;
            let mut moved_count = 0usize;
            let mut deleted = false;
            let mut operation_id: Option<String> = None;

            // Helper: ensure overlay row exists in `playlists` table (without freezing live_import).
            let ensure_row = |tx: &rusqlite::Transaction<'_>| -> Result<(), String> {
                if existing.is_none() {
                    tx.execute(
                        "INSERT INTO playlists (id, source_kind, source_key, source_revision, mode, name_override, hidden, revision, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                        params![
                            id,
                            cur_kind,
                            cur_key,
                            cur_src_rev,
                            cur_mode,
                            cur_name,
                            if cur_hidden { 1i64 } else { 0i64 },
                            cur_rev,
                            ts
                        ],
                    )
                    .map_err(|e| e.to_string())?;
                }
                Ok(())
            };

            // Helper: materialize live_import into snapshot items inside the transaction, returning
            // (current_items, live_id_map) and prior_items for Undo.
            let materialize_if_live =
                |tx: &rusqlite::Transaction<'_>| -> Result<(Vec<StoredItemRow>, HashMap<String, String>, Vec<StoredItemRow>), String> {
                    ensure_row(tx)?;
                    if cur_mode == "live_import" {
                        let Some(src) = src_opt else {
                            return Err("CONFLICT: source_missing — cannot edit missing live import".to_string());
                        };
                        if let Some(ref saved_rev) = existing.as_ref().and_then(|o| o.source_revision.clone()) {
                            if saved_rev != &src.source_revision {
                                return Err("CONFLICT: source_changed — reload playlist before editing".to_string());
                            }
                        }
                        let mut materialized = Vec::with_capacity(src.entries.len());
                        let mut live_map = HashMap::with_capacity(src.entries.len());
                        for (i, raw) in src.entries.iter().enumerate() {
                            let entry_id = uuid::Uuid::new_v4().to_string();
                            live_map.insert(format!("live:{id}:{i}"), entry_id.clone());
                            tx.execute(
                                "INSERT INTO playlist_items (entry_id, playlist_id, ordinal, locator, cue_locator, track_id_hint, added_at)
                                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
                                params![entry_id, id, i as i64, raw.locator, raw.cue_locator, ts],
                            )
                            .map_err(|e| e.to_string())?;
                            materialized.push(StoredItemRow {
                                entry_id,
                                ordinal: i as i64,
                                locator: raw.locator.clone(),
                                cue_locator: raw.cue_locator.clone(),
                                track_id_hint: None,
                                added_at: ts.clone(),
                            });
                        }
                        tx.execute(
                            "UPDATE playlists SET mode = 'snapshot', source_revision = ?1, updated_at = ?2 WHERE id = ?3",
                            params![src.source_revision, ts, id],
                        )
                        .map_err(|e| e.to_string())?;
                        Ok((materialized, live_map, Vec::new()))
                    } else {
                        let cur_items = load_playlist_items(tx, id)?;
                        Ok((cur_items.clone(), HashMap::new(), cur_items))
                    }
                };

            match op {
                PlaylistMutationOp::Append { items, skip_existing, before_entry_id } => {
                    let (cur_items, live_map, prior_items) = materialize_if_live(&tx)?;
                    let mapped_anchor = before_entry_id.map(|a| live_map.get(&a).cloned().unwrap_or(a));
                    if let Some(ref anchor) = mapped_anchor {
                        if !cur_items.iter().any(|r| &r.entry_id == anchor) {
                            return Err(format!("INVALID: anchor entry_id '{anchor}' not in playlist '{id}'"));
                        }
                    }
                    let mut new_ids: Vec<String> = Vec::new();
                    let skip_dup = skip_existing.unwrap_or(false);
                    let mut existing_keys: HashSet<(String, Option<String>)> = if skip_dup {
                        cur_items
                            .iter()
                            .map(|r| (compare_key(&r.locator), r.cue_locator.clone()))
                            .collect()
                    } else {
                        HashSet::new()
                    };
                    let mut next_ord = cur_items.last().map(|r| r.ordinal + 1).unwrap_or(0);
                    for item in items {
                        let loc = item.locator.trim();
                        if loc.is_empty() {
                            skipped_count += 1;
                            continue;
                        }
                        let key = (compare_key(loc), item.cue_locator.clone());
                        if skip_dup && !existing_keys.insert(key) {
                            skipped_count += 1;
                            continue;
                        }
                        let entry_id = uuid::Uuid::new_v4().to_string();
                        tx.execute(
                            "INSERT INTO playlist_items (entry_id, playlist_id, ordinal, locator, cue_locator, track_id_hint, added_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                            params![entry_id, id, next_ord, loc, item.cue_locator, item.track_id_hint, ts],
                        )
                        .map_err(|e| e.to_string())?;
                        next_ord += 1;
                        inserted_count += 1;
                        new_ids.push(entry_id);
                    }
                    inserted_entry_ids = new_ids.clone();
                    if let (Some(anchor), false) = (mapped_anchor.as_deref(), new_ids.is_empty()) {
                        let mut order: Vec<String> = Vec::with_capacity(cur_items.len() + new_ids.len());
                        for item in &cur_items {
                            if item.entry_id == anchor {
                                order.extend(new_ids.iter().cloned());
                            }
                            order.push(item.entry_id.clone());
                        }
                        reindex_ordinals_staged(&tx, id, &order)?;
                    }
                    tx.execute(
                        "UPDATE playlists SET revision = ?1, updated_at = ?2 WHERE id = ?3",
                        params![next_rev, ts, id],
                    )
                    .map_err(|e| e.to_string())?;
                    operation_id = Some(record_undo(
                        &tx,
                        id,
                        next_rev,
                        cur_rev,
                        &cur_mode,
                        cur_name.as_deref(),
                        cur_hidden,
                        &prior_items,
                        &ts,
                    )?);
                }

                PlaylistMutationOp::Remove { entry_ids } => {
                    if entry_ids.is_empty() {
                        return Err("INVALID: entry_ids cannot be empty".to_string());
                    }
                    let (cur_items, live_map, prior_items) = materialize_if_live(&tx)?;
                    let mapped: HashSet<String> = entry_ids
                        .into_iter()
                        .map(|eid| live_map.get(&eid).cloned().unwrap_or(eid))
                        .collect();
                    let cur_set: HashSet<&str> = cur_items.iter().map(|r| r.entry_id.as_str()).collect();
                    for eid in &mapped {
                        if !cur_set.contains(eid.as_str()) {
                            return Err(format!("INVALID: entry_id '{eid}' does not belong to playlist '{id}'"));
                        }
                    }
                    for eid in &mapped {
                        tx.execute(
                            "DELETE FROM playlist_items WHERE playlist_id = ?1 AND entry_id = ?2",
                            params![id, eid],
                        )
                        .map_err(|e| e.to_string())?;
                        removed_count += 1;
                    }
                    let remaining: Vec<String> = cur_items
                        .iter()
                        .filter(|r| !mapped.contains(&r.entry_id))
                        .map(|r| r.entry_id.clone())
                        .collect();
                    reindex_ordinals_staged(&tx, id, &remaining)?;
                    tx.execute(
                        "UPDATE playlists SET revision = ?1, updated_at = ?2 WHERE id = ?3",
                        params![next_rev, ts, id],
                    )
                    .map_err(|e| e.to_string())?;
                    operation_id = Some(record_undo(
                        &tx,
                        id,
                        next_rev,
                        cur_rev,
                        &cur_mode,
                        cur_name.as_deref(),
                        cur_hidden,
                        &prior_items,
                        &ts,
                    )?);
                }

                PlaylistMutationOp::Move {
                    entry_ids,
                    before_entry_id,
                } => {
                    if entry_ids.is_empty() {
                        return Err("INVALID: entry_ids cannot be empty".to_string());
                    }
                    let (cur_items, live_map, prior_items) = materialize_if_live(&tx)?;
                    let moved_set: HashSet<String> = entry_ids
                        .into_iter()
                        .map(|eid| live_map.get(&eid).cloned().unwrap_or(eid))
                        .collect();
                    let cur_set: HashSet<&str> = cur_items.iter().map(|r| r.entry_id.as_str()).collect();
                    for eid in &moved_set {
                        if !cur_set.contains(eid.as_str()) {
                            return Err(format!("INVALID: entry_id '{eid}' does not belong to playlist '{id}'"));
                        }
                    }
                    let mapped_anchor = before_entry_id
                        .map(|a| live_map.get(&a).cloned().unwrap_or(a));
                    if let Some(ref anchor) = mapped_anchor {
                        if !cur_set.contains(anchor.as_str()) {
                            return Err(format!("INVALID: anchor entry_id '{anchor}' not in playlist '{id}'"));
                        }
                        if moved_set.contains(anchor) {
                            return Err("INVALID: anchor entry_id cannot be inside moved set".to_string());
                        }
                    }

                    // Preserve stored relative order of moved entries.
                    let moved_ordered: Vec<String> = cur_items
                        .iter()
                        .filter(|r| moved_set.contains(&r.entry_id))
                        .map(|r| r.entry_id.clone())
                        .collect();
                    let mut new_order: Vec<String> = Vec::with_capacity(cur_items.len());
                    let mut inserted_moved = false;
                    for item in &cur_items {
                        if moved_set.contains(&item.entry_id) {
                            continue;
                        }
                        if mapped_anchor.as_deref() == Some(item.entry_id.as_str()) {
                            new_order.extend(moved_ordered.iter().cloned());
                            inserted_moved = true;
                        }
                        new_order.push(item.entry_id.clone());
                    }
                    if !inserted_moved {
                        new_order.extend(moved_ordered.iter().cloned());
                    }
                    moved_count = moved_ordered.len();
                    reindex_ordinals_staged(&tx, id, &new_order)?;
                    tx.execute(
                        "UPDATE playlists SET revision = ?1, updated_at = ?2 WHERE id = ?3",
                        params![next_rev, ts, id],
                    )
                    .map_err(|e| e.to_string())?;
                    operation_id = Some(record_undo(
                        &tx,
                        id,
                        next_rev,
                        cur_rev,
                        &cur_mode,
                        cur_name.as_deref(),
                        cur_hidden,
                        &prior_items,
                        &ts,
                    )?);
                }

                PlaylistMutationOp::PermanentSort { ordered_entry_ids } => {
                    let (cur_items, live_map, prior_items) = materialize_if_live(&tx)?;
                    let mapped: Vec<String> = ordered_entry_ids
                        .into_iter()
                        .map(|eid| live_map.get(&eid).cloned().unwrap_or(eid))
                        .collect();
                    if mapped.len() != cur_items.len() {
                        return Err(format!(
                            "INVALID: PermanentSort permutation length {} != playlist length {}",
                            mapped.len(),
                            cur_items.len()
                        ));
                    }
                    let cur_set: HashSet<&str> = cur_items.iter().map(|r| r.entry_id.as_str()).collect();
                    let mut seen: HashSet<&str> = HashSet::with_capacity(mapped.len());
                    for eid in &mapped {
                        if !cur_set.contains(eid.as_str()) || !seen.insert(eid.as_str()) {
                            return Err(format!("INVALID: PermanentSort is not a valid permutation ('{eid}')"));
                        }
                    }
                    moved_count = mapped.len();
                    reindex_ordinals_staged(&tx, id, &mapped)?;
                    tx.execute(
                        "UPDATE playlists SET revision = ?1, updated_at = ?2 WHERE id = ?3",
                        params![next_rev, ts, id],
                    )
                    .map_err(|e| e.to_string())?;
                    operation_id = Some(record_undo(
                        &tx,
                        id,
                        next_rev,
                        cur_rev,
                        &cur_mode,
                        cur_name.as_deref(),
                        cur_hidden,
                        &prior_items,
                        &ts,
                    )?);
                }

                PlaylistMutationOp::Rename { name } => {
                    let trimmed = name.trim();
                    if trimmed.is_empty() {
                        return Err("INVALID: playlist name cannot be empty".to_string());
                    }
                    // Imported rename does NOT freeze live_import items!
                    ensure_row(&tx)?;
                    let prior_items = if cur_mode == "live_import" {
                        Vec::new()
                    } else {
                        load_playlist_items(&tx, id)?
                    };
                    tx.execute(
                        "UPDATE playlists SET name_override = ?1, revision = ?2, updated_at = ?3 WHERE id = ?4",
                        params![trimmed, next_rev, ts, id],
                    )
                    .map_err(|e| e.to_string())?;
                    operation_id = Some(record_undo(
                        &tx,
                        id,
                        next_rev,
                        cur_rev,
                        &cur_mode,
                        cur_name.as_deref(),
                        cur_hidden,
                        &prior_items,
                        &ts,
                    )?);
                }

                PlaylistMutationOp::SetHidden { hidden } => {
                    if cur_kind == "native" {
                        return Err("INVALID: use Delete for native playlists".to_string());
                    }
                    ensure_row(&tx)?;
                    let prior_items = if cur_mode == "live_import" {
                        Vec::new()
                    } else {
                        load_playlist_items(&tx, id)?
                    };
                    tx.execute(
                        "UPDATE playlists SET hidden = ?1, revision = ?2, updated_at = ?3 WHERE id = ?4",
                        params![if hidden { 1i64 } else { 0i64 }, next_rev, ts, id],
                    )
                    .map_err(|e| e.to_string())?;
                    operation_id = Some(record_undo(
                        &tx,
                        id,
                        next_rev,
                        cur_rev,
                        &cur_mode,
                        cur_name.as_deref(),
                        cur_hidden,
                        &prior_items,
                        &ts,
                    )?);
                }

                PlaylistMutationOp::Delete => {
                    if cur_kind != "native" {
                        return Err("INVALID: imported playlists cannot be deleted; use SetHidden instead".to_string());
                    }
                    tx.execute("DELETE FROM playlists WHERE id = ?1", params![id])
                        .map_err(|e| e.to_string())?;
                    deleted = true;
                }

                PlaylistMutationOp::Reset => {
                    if cur_kind == "native" {
                        return Err("INVALID: native playlists cannot be reset to an imported source".to_string());
                    }
                    let Some(src) = src_opt else {
                        return Err("CONFLICT: source_missing — imported source file is unavailable".to_string());
                    };
                    ensure_row(&tx)?;
                    let prior_items = load_playlist_items(&tx, id)?;
                    tx.execute("DELETE FROM playlist_items WHERE playlist_id = ?1", params![id])
                        .map_err(|e| e.to_string())?;
                    tx.execute(
                        "UPDATE playlists SET mode = 'live_import', source_revision = ?1, revision = ?2, updated_at = ?3 WHERE id = ?4",
                        params![src.source_revision, next_rev, ts, id],
                    )
                    .map_err(|e| e.to_string())?;
                    operation_id = Some(record_undo(
                        &tx,
                        id,
                        next_rev,
                        cur_rev,
                        &cur_mode,
                        cur_name.as_deref(),
                        cur_hidden,
                        &prior_items,
                        &ts,
                    )?);
                }

                PlaylistMutationOp::Undo { operation_id: target_op } => {
                    let undo_row: Option<(i64, String, Option<String>, i64, String)> = tx
                        .query_row(
                            "SELECT resulting_revision, prior_mode, prior_name, prior_hidden, prior_items_json
                             FROM playlist_undo_log
                             WHERE operation_id = ?1 AND playlist_id = ?2",
                            params![target_op, id],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                        )
                        .optional()
                        .map_err(|e| e.to_string())?;
                    let Some((resulting_rev, prior_mode, prior_name, prior_hidden, prior_items_json)) = undo_row else {
                        return Err("NOT_FOUND: undo operation not found or already consumed".to_string());
                    };
                    if cur_rev != resulting_rev {
                        return Err(format!(
                            "CONFLICT: playlist changed since this action (expected revision {resulting_rev}, actual {cur_rev}); cannot undo"
                        ));
                    }
                    let prior_items: Vec<StoredItemRow> =
                        serde_json::from_str(&prior_items_json).map_err(|e| format!("undo snapshot parse: {e}"))?;
                    tx.execute("DELETE FROM playlist_items WHERE playlist_id = ?1", params![id])
                        .map_err(|e| e.to_string())?;
                    for item in &prior_items {
                        tx.execute(
                            "INSERT INTO playlist_items (entry_id, playlist_id, ordinal, locator, cue_locator, track_id_hint, added_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                            params![
                                item.entry_id,
                                id,
                                item.ordinal,
                                item.locator,
                                item.cue_locator,
                                item.track_id_hint,
                                item.added_at
                            ],
                        )
                        .map_err(|e| e.to_string())?;
                    }
                    tx.execute(
                        "UPDATE playlists SET mode = ?1, name_override = ?2, hidden = ?3, revision = ?4, updated_at = ?5 WHERE id = ?6",
                        params![prior_mode, prior_name, prior_hidden, next_rev, ts, id],
                    )
                    .map_err(|e| e.to_string())?;
                    tx.execute(
                        "DELETE FROM playlist_undo_log WHERE operation_id = ?1",
                        params![target_op],
                    )
                    .map_err(|e| e.to_string())?;
                }
            }

            let receipt = StoredMutationReceipt {
                revision: next_rev,
                operation_id,
                inserted_count,
                skipped_count,
                removed_count,
                moved_count,
                deleted,
                inserted_entry_ids,
            };
            let receipt_json = serde_json::to_string(&receipt).map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO playlist_mutations (request_id, playlist_id, request_hash, result_revision, response_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![req_id, id, req_hash, next_rev, receipt_json, ts],
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            receipt
        }
    };

    // Outside the write lock: resolve canonical state for the caller.
    if receipt.deleted {
        return Ok(PlaylistMutationResult {
            playlist_id: id.to_string(),
            revision: receipt.revision,
            operation_id: receipt.operation_id,
            inserted_count: receipt.inserted_count,
            skipped_count: receipt.skipped_count,
            removed_count: receipt.removed_count,
            moved_count: receipt.moved_count,
            inserted_entry_ids: receipt.inserted_entry_ids,
            summary: None,
            entries: Vec::new(),
            extra_tracks: Vec::new(),
        });
    }

    let detail = get_playlist(tel, id, sources, path_index, resolve_ext)?;
    Ok(PlaylistMutationResult {
        playlist_id: id.to_string(),
        revision: detail.summary.revision,
        operation_id: receipt.operation_id,
        inserted_count: receipt.inserted_count,
        skipped_count: receipt.skipped_count,
        removed_count: receipt.removed_count,
        moved_count: receipt.moved_count,
        inserted_entry_ids: receipt.inserted_entry_ids,
        summary: Some(detail.summary),
        entries: detail.entries,
        extra_tracks: detail.extra_tracks,
    })
}

/// Safely relinks stored playlist locators after files are moved (e.g., from a Downloads/staging
/// folder into the library) without touching any read-only `.fplite` or `.m3u` source files.
///
/// Matches by normalized path key, updates `locator` to the new display path, clears any stale
/// `ext:` `track_id_hint` so the row resolves cleanly to the catalog once indexed, and bumps
/// `revision` on each modified playlist.
pub fn relink_moved_locators(
    tel: &mut Telemetry,
    moved_pairs: &[(String, String)],
) -> Result<usize, String> {
    if moved_pairs.is_empty() {
        return Ok(0);
    }
    let mut map: HashMap<String, String> = HashMap::with_capacity(moved_pairs.len());
    for (from, to) in moved_pairs {
        let key = compare_key(from);
        let dest = crate::paths::display_path(to);
        if !key.is_empty() && !dest.is_empty() {
            map.insert(key, dest);
        }
    }
    if map.is_empty() {
        return Ok(0);
    }

    let ts = chrono::Utc::now().to_rfc3339();
    let tx = tel
        .conn_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("relink tx: {e}"))?;

    let rows: Vec<(String, String, String, Option<String>)> = {
        let mut stmt = tx
            .prepare("SELECT entry_id, playlist_id, locator, track_id_hint FROM playlist_items")
            .map_err(|e| e.to_string())?;
        let iter = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(|e| e.to_string())?;
        iter.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };

    let mut relinked = 0usize;
    let mut touched_playlists: HashSet<String> = HashSet::new();
    {
        let mut upd = tx
            .prepare("UPDATE playlist_items SET locator = ?1, track_id_hint = ?2 WHERE entry_id = ?3")
            .map_err(|e| e.to_string())?;
        for (entry_id, playlist_id, locator, hint) in rows {
            let key = compare_key(&locator);
            if let Some(new_loc) = map.get(&key) {
                let next_hint: Option<String> = match hint {
                    Some(h) if h.starts_with("ext:") => None,
                    other => other,
                };
                upd.execute(params![new_loc, next_hint, entry_id])
                    .map_err(|e| e.to_string())?;
                touched_playlists.insert(playlist_id);
                relinked += 1;
            }
        }
    }

    if !touched_playlists.is_empty() {
        let mut bump = tx
            .prepare("UPDATE playlists SET revision = revision + 1, updated_at = ?1 WHERE id = ?2")
            .map_err(|e| e.to_string())?;
        for pid in touched_playlists {
            bump.execute(params![ts, pid]).map_err(|e| e.to_string())?;
        }
    }

    tx.commit().map_err(|e| format!("relink commit: {e}"))?;
    Ok(relinked)
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_telemetry() -> (Telemetry, PathBuf) {
        let dir = std::env::temp_dir().join(format!("music_deck_pl_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("telemetry.sqlite");
        let tel = Telemetry::open_at(&db.to_string_lossy()).unwrap();
        (tel, dir)
    }

    #[test]
    fn index_formats_and_cue_splitting() {
        let g = "0a1b2c3d-0000-1111-2222-333344445555";
        let v = parse_index(&format!("{g}:Late Night\n{{{g}}}\tChill\n"));
        assert_eq!(v[0], (g.to_string(), "Late Night".to_string()));
        assert_eq!(v[1].1, "Chill");

        let cue = split_raw_locator("file://D:\\Music\\Album\\disc.cue|3");
        assert_eq!(cue.locator, "file://D:\\Music\\Album\\disc.cue");
        assert_eq!(cue.cue_locator.as_deref(), Some("3"));

        let regular = split_raw_locator("D:\\Music\\Album\\01.flac");
        assert_eq!(regular.locator, "D:\\Music\\Album\\01.flac");
        assert_eq!(regular.cue_locator, None);
    }

    #[test]
    fn preserves_order_duplicates_cue_and_wholly_unresolved_m3u() {
        let dir = std::env::temp_dir().join(format!("music_deck_m3u_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let m3u = dir.join("unresolved_mix.m3u8");
        fs::write(
            &m3u,
            "#EXTM3U\nZ:\\Missing\\02.flac\nZ:\\Missing\\01.flac\nZ:\\Missing\\02.flac\nZ:\\Missing\\set.cue|2\n",
        )
        .unwrap();

        let sources = discover_sources_from(None, &[dir.to_string_lossy().to_string()]).unwrap();
        assert_eq!(sources.len(), 1, "wholly-unresolved M3U must NOT be dropped");
        assert_eq!(sources[0].entries.len(), 4, "duplicates and CUE splits must be preserved");
        assert_eq!(sources[0].entries[0].locator, "Z:\\Missing\\02.flac");
        assert_eq!(sources[0].entries[1].locator, "Z:\\Missing\\01.flac");
        assert_eq!(sources[0].entries[2].locator, "Z:\\Missing\\02.flac");
        assert_eq!(sources[0].entries[3].cue_locator.as_deref(), Some("2"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_before_entry_inserts_at_anchor_and_undoes_in_one_step() {
        let (mut tel, dir) = temp_telemetry();
        let path_index = HashMap::new();
        let mut no_ext = |_: &str| None;
        let created = create_playlist(&mut tel, "Paste").unwrap();
        let item = |l: &str| PlaylistItemInput { locator: l.into(), cue_locator: None, track_id_hint: None };
        let base = mutate_playlist(
            &mut tel, &created.id, 1, "req-base",
            PlaylistMutationOp::Append { items: vec![item("Z:\\a.flac"), item("Z:\\b.flac")], skip_existing: None, before_entry_id: None },
            &[], &path_index, &mut no_ext,
        )
        .unwrap();
        let b_id = base.entries[1].entry_id.clone();
        let pasted = mutate_playlist(
            &mut tel, &created.id, 2, "req-paste",
            PlaylistMutationOp::Append { items: vec![item("Z:\\x.flac"), item("Z:\\y.flac")], skip_existing: None, before_entry_id: Some(b_id.clone()) },
            &[], &path_index, &mut no_ext,
        )
        .unwrap();
        let locs: Vec<&str> = pasted.entries.iter().map(|e| e.locator.as_str()).collect();
        assert_eq!(locs, vec!["Z:\\a.flac", "Z:\\x.flac", "Z:\\y.flac", "Z:\\b.flac"]);
        assert_eq!(pasted.inserted_count, 2);
        let new_ids: Vec<&str> = pasted.entries[1..3].iter().map(|e| e.entry_id.as_str()).collect();
        assert_eq!(pasted.inserted_entry_ids, new_ids, "the result names exactly the new rows");

        // An anchor from another playlist is refused and nothing changes.
        let bad = mutate_playlist(
            &mut tel, &created.id, 3, "req-bad",
            PlaylistMutationOp::Append { items: vec![item("Z:\\z.flac")], skip_existing: None, before_entry_id: Some("nope".into()) },
            &[], &path_index, &mut no_ext,
        );
        assert!(bad.is_err());

        let undone = mutate_playlist(
            &mut tel, &created.id, 3, "req-undo",
            PlaylistMutationOp::Undo { operation_id: pasted.operation_id.clone().unwrap() },
            &[], &path_index, &mut no_ext,
        )
        .unwrap();
        let locs: Vec<&str> = undone.entries.iter().map(|e| e.locator.as_str()).collect();
        assert_eq!(locs, vec!["Z:\\a.flac", "Z:\\b.flac"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_mutate_idempotency_reorder_and_revision_checked_undo() {
        let (mut tel, dir) = temp_telemetry();
        let path_index = HashMap::new();
        let mut no_ext = |_: &str| None;

        let created = create_playlist(&mut tel, "Late Night").unwrap();
        assert_eq!(created.revision, 1);

        // Append 3 items (including a duplicate occurrence).
        let res1 = mutate_playlist(
            &mut tel,
            &created.id,
            1,
            "req-1",
            PlaylistMutationOp::Append {
                items: vec![
                    PlaylistItemInput { locator: "Z:\\a.flac".into(), cue_locator: None, track_id_hint: None },
                    PlaylistItemInput { locator: "Z:\\b.flac".into(), cue_locator: None, track_id_hint: None },
                    PlaylistItemInput { locator: "Z:\\a.flac".into(), cue_locator: None, track_id_hint: None },
                ],
                skip_existing: None,
                before_entry_id: None,
            },
            &[],
            &path_index,
            &mut no_ext,
        )
        .unwrap();
        assert_eq!(res1.revision, 2);
        assert_eq!(res1.inserted_count, 3);
        assert_eq!(res1.entries.len(), 3);

        // Idempotent retry with same request_id returns same receipt without duplicating.
        let retry = mutate_playlist(
            &mut tel,
            &created.id,
            1,
            "req-1",
            PlaylistMutationOp::Append {
                items: vec![
                    PlaylistItemInput { locator: "Z:\\a.flac".into(), cue_locator: None, track_id_hint: None },
                    PlaylistItemInput { locator: "Z:\\b.flac".into(), cue_locator: None, track_id_hint: None },
                    PlaylistItemInput { locator: "Z:\\a.flac".into(), cue_locator: None, track_id_hint: None },
                ],
                skip_existing: None,
                before_entry_id: None,
            },
            &[],
            &path_index,
            &mut no_ext,
        )
        .unwrap();
        assert_eq!(retry.revision, 2);
        assert_eq!(retry.entries.len(), 3);

        // Reorder: move entry[2] before entry[0].
        let e0 = res1.entries[0].entry_id.clone();
        let e1 = res1.entries[1].entry_id.clone();
        let e2 = res1.entries[2].entry_id.clone();
        let res2 = mutate_playlist(
            &mut tel,
            &created.id,
            2,
            "req-2",
            PlaylistMutationOp::Move {
                entry_ids: vec![e2.clone()],
                before_entry_id: Some(e0.clone()),
            },
            &[],
            &path_index,
            &mut no_ext,
        )
        .unwrap();
        assert_eq!(res2.revision, 3);
        assert_eq!(
            res2.entries.iter().map(|e| e.entry_id.as_str()).collect::<Vec<_>>(),
            vec![e2.as_str(), e0.as_str(), e1.as_str()]
        );

        // Undo op1 (resulting_revision=2) must FAIL with conflict because playlist is now at rev 3!
        let bad_undo = mutate_playlist(
            &mut tel,
            &created.id,
            3,
            "req-bad-undo",
            PlaylistMutationOp::Undo {
                operation_id: res1.operation_id.clone().unwrap(),
            },
            &[],
            &path_index,
            &mut no_ext,
        );
        assert!(bad_undo.is_err());
        assert!(bad_undo.unwrap_err().contains("CONFLICT"));

        // Undo op2 (resulting_revision=3) SUCCEEDS and restores exact order + entry_ids!
        let good_undo = mutate_playlist(
            &mut tel,
            &created.id,
            3,
            "req-good-undo",
            PlaylistMutationOp::Undo {
                operation_id: res2.operation_id.clone().unwrap(),
            },
            &[],
            &path_index,
            &mut no_ext,
        )
        .unwrap();
        assert_eq!(good_undo.revision, 4);
        assert_eq!(
            good_undo.entries.iter().map(|e| e.entry_id.as_str()).collect::<Vec<_>>(),
            vec![e0.as_str(), e1.as_str(), e2.as_str()]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_playlist_additions_migration_is_idempotent_and_recovers_orphans() {
        let (mut tel, dir) = temp_telemetry();
        tel.append_playlist_tracks("fb2k-guid-1", &[("t1".into(), "Z:\\added1.flac".into()), ("t2".into(), "Z:\\added2.flac".into())])
            .unwrap();
        tel.append_playlist_tracks("orphan-guid", &[("t3".into(), "Z:\\orphan.flac".into())])
            .unwrap();

        let src = SourcePlaylist {
            id: "fb2k-guid-1".into(),
            source_kind: "fb2k".into(),
            source_key: "fb2k-guid-1".into(),
            default_name: "Imported".into(),
            source_revision: "rev-abc".into(),
            entries: vec![RawImportEntry { locator: "Z:\\orig.flac".into(), cue_locator: None }],
        };

        let s1 = ensure_legacy_migration(&mut tel, &[src.clone()]).unwrap();
        assert_eq!(s1.playlists_migrated, 1);
        assert_eq!(s1.items_migrated, 2);
        assert_eq!(s1.orphan_playlists_created, 1);
        assert_eq!(s1.orphan_items_recovered, 1);

        // Second call is a no-op returning same summary.
        let s2 = ensure_legacy_migration(&mut tel, &[src.clone()]).unwrap();
        assert_eq!(s2.items_migrated, 2);

        // Verify order: original entry first, then legacy additions in id ASC order.
        let path_index = HashMap::new();
        let mut no_ext = |_: &str| None;
        let detail = get_playlist(&mut tel, "fb2k-guid-1", &[src], &path_index, &mut no_ext).unwrap();
        let locs: Vec<&str> = detail.entries.iter().map(|e| e.locator.as_str()).collect();
        assert_eq!(locs, vec!["Z:\\orig.flac", "Z:\\added1.flac", "Z:\\added2.flac"]);

        // Legacy table is still intact for rollback parity.
        let legacy = tel.list_playlist_additions().unwrap();
        assert_eq!(legacy.get("fb2k-guid-1").unwrap().len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_import_rename_does_not_freeze_and_first_edit_materializes_and_resets() {
        let (mut tel, dir) = temp_telemetry();
        let path_index = HashMap::new();
        let mut no_ext = |_: &str| None;

        let src = SourcePlaylist {
            id: "fb2k-live-1".into(),
            source_kind: "fb2k".into(),
            source_key: "fb2k-live-1".into(),
            default_name: "Original".into(),
            source_revision: "rev-1".into(),
            entries: vec![
                RawImportEntry { locator: "Z:\\1.flac".into(), cue_locator: None },
                RawImportEntry { locator: "Z:\\2.flac".into(), cue_locator: None },
            ],
        };

        // Rename on live_import must NOT freeze items into snapshot.
        let renamed = mutate_playlist(
            &mut tel,
            "fb2k-live-1",
            1,
            "req-ren",
            PlaylistMutationOp::Rename { name: "Renamed Live".into() },
            &[src.clone()],
            &path_index,
            &mut no_ext,
        )
        .unwrap();
        assert_eq!(renamed.summary.as_ref().unwrap().mode, "live_import");
        assert_eq!(renamed.summary.as_ref().unwrap().name, "Renamed Live");

        // First item edit materializes live:{id}:{ordinal} -> UUIDs and switches mode to snapshot.
        let moved = mutate_playlist(
            &mut tel,
            "fb2k-live-1",
            2,
            "req-mov",
            PlaylistMutationOp::Move {
                entry_ids: vec!["live:fb2k-live-1:1".into()],
                before_entry_id: Some("live:fb2k-live-1:0".into()),
            },
            &[src.clone()],
            &path_index,
            &mut no_ext,
        )
        .unwrap();
        assert_eq!(moved.summary.as_ref().unwrap().mode, "snapshot");
        assert_eq!(moved.entries[0].locator, "Z:\\2.flac");
        assert_eq!(moved.entries[1].locator, "Z:\\1.flac");

        // PermanentSort rejects invalid permutation.
        let bad_sort = mutate_playlist(
            &mut tel,
            "fb2k-live-1",
            3,
            "req-badsort",
            PlaylistMutationOp::PermanentSort {
                ordered_entry_ids: vec![moved.entries[0].entry_id.clone()],
            },
            &[src.clone()],
            &path_index,
            &mut no_ext,
        );
        assert!(bad_sort.is_err());

        // Reset reverts back to live_import in original file order.
        let reset = mutate_playlist(
            &mut tel,
            "fb2k-live-1",
            3,
            "req-reset",
            PlaylistMutationOp::Reset,
            &[src.clone()],
            &path_index,
            &mut no_ext,
        )
        .unwrap();
        assert_eq!(reset.summary.as_ref().unwrap().mode, "live_import");
        assert_eq!(reset.entries[0].locator, "Z:\\1.flac");
        assert_eq!(reset.entries[1].locator, "Z:\\2.flac");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relink_moved_locators_updates_matching_rows_and_clears_ext_hint() {
        let (mut tel, dir) = temp_telemetry();
        let path_index = HashMap::new();
        let mut no_ext = |_: &str| None;

        let created = create_playlist(&mut tel, "Incoming Test").unwrap();
        let appended = mutate_playlist(
            &mut tel,
            &created.id,
            created.revision,
            "req-append-ext",
            PlaylistMutationOp::Append {
                items: vec![
                    PlaylistItemInput {
                        locator: r"C:\Downloads\NewAlbum\01.flac".into(),
                        cue_locator: None,
                        track_id_hint: Some("ext:abc123".into()),
                    },
                    PlaylistItemInput {
                        locator: r"D:\Music\Existing\02.flac".into(),
                        cue_locator: None,
                        track_id_hint: Some("cat-track-2".into()),
                    },
                ],
                skip_existing: Some(false),
                before_entry_id: None,
            },
            &[],
            &path_index,
            &mut no_ext,
        )
        .unwrap();
        assert_eq!(appended.revision, 2);

        let moved = vec![(
            r"\\?\C:\Downloads\NewAlbum\01.flac".to_string(),
            r"\\?\D:\Music\Artist\[2026] NewAlbum\01.flac".to_string(),
        )];
        let count = relink_moved_locators(&mut tel, &moved).unwrap();
        assert_eq!(count, 1);

        let detail = get_playlist(&mut tel, &created.id, &[], &path_index, &mut no_ext).unwrap();
        assert_eq!(detail.summary.revision, 3);
        assert_eq!(detail.entries[0].locator, r"D:\Music\Artist\[2026] NewAlbum\01.flac");
        assert_eq!(detail.entries[1].locator, r"D:\Music\Existing\02.flac");

        let _ = fs::remove_dir_all(&dir);
    }
}
