//! Auto-tagger, Step 1 (v0.5.7): MusicBrainz + Discogs lookups, preview → confirm → in-place tag
//! writes with an undoable journal.
//!
//! Safety model (user decision 2026-12-11, revising "no retag"):
//! * Only **tags** change; files are never renamed, moved, recreated or deleted. Writes go through
//!   the already-open file handle (no temp file + rename), so NTFS hardlinks into
//!   `D:\Music_Canonical` keep pointing at the same, updated data.
//! * [`crate::paths::assert_tag_writable`] refuses canonical/index/device paths.
//! * [`gate`]: catalog tracks must have a **stable, audio-only `track_id`** (`flac_…`) so ratings,
//!   plays, playlists and embeddings survive the retag. Whole-file-hash ids (`b3_…`) wait for the
//!   Step 2 audio-only id migration (music-core). Files not yet in the catalog are taggable only in
//!   the configured Incoming folders. CUE-sheet images are refused.
//! * Edits use each format's concrete tag (Vorbis comments; ID3v2 / MP4 `ilst` via split/merge) so
//!   frames we do not touch survive byte-for-byte in meaning.
//! * The original values of every touched field are journaled before the write
//!   (`<index_root>\tag_journals\<op>.json`); Undo restores them if nobody changed them since.

pub mod commands;
pub mod flac_meta;
pub mod matcher;
pub mod secret;
pub mod sources;

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile, FileType, TaggedFileExt};

use lofty::id3::v2::Id3v2Tag;
use lofty::mp4::Mp4File;
use lofty::mpeg::MpegFile;
use lofty::ogg::{OpusFile, VorbisComments, VorbisFile};
use lofty::prelude::ItemKey;
use lofty::probe::Probe;
use lofty::tag::{MergeTag, SplitTag, Tag};
use serde::{Deserialize, Serialize};

use crate::paths;
use matcher::{LocalTrackInfo, ReleaseDetail};

/// `track_id` prefixes whose ids are derived from audio only and survive tag edits.
/// Step 2 (music-core audio-only ids for every format) appends its new prefix here.
pub const STABLE_ID_PREFIXES: &[&str] = &["flac_"];

pub const STEP2_REASON: &str = "Tagging needs an ID upgrade (Step 2): this track's ID is a whole-file hash that would change on retag";

pub fn is_stable_track_id(id: &str) -> bool {
    STABLE_ID_PREFIXES.iter().any(|p| id.starts_with(p))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagField {
    Artist,
    AlbumArtist,
    Album,
    Title,
    TrackNumber,
    TrackTotal,
    DiscNumber,
    DiscTotal,
    Date,
    Label,
    CatalogNumber,
    Genre,
    Style,
    MusicbrainzReleaseId,
    MusicbrainzRecordingId,
    MusicbrainzReleaseGroupId,
    DiscogsReleaseId,
}

impl TagField {
    pub const ALL: [TagField; 17] = [
        TagField::Artist,
        TagField::AlbumArtist,
        TagField::Album,
        TagField::Title,
        TagField::TrackNumber,
        TagField::TrackTotal,
        TagField::DiscNumber,
        TagField::DiscTotal,
        TagField::Date,
        TagField::Label,
        TagField::CatalogNumber,
        TagField::Genre,
        TagField::Style,
        TagField::MusicbrainzReleaseId,
        TagField::MusicbrainzRecordingId,
        TagField::MusicbrainzReleaseGroupId,
        TagField::DiscogsReleaseId,
    ];

    fn vorbis_key(self) -> &'static str {
        match self {
            TagField::Artist => "ARTIST",
            TagField::AlbumArtist => "ALBUMARTIST",
            TagField::Album => "ALBUM",
            TagField::Title => "TITLE",
            TagField::TrackNumber => "TRACKNUMBER",
            TagField::TrackTotal => "TRACKTOTAL",
            TagField::DiscNumber => "DISCNUMBER",
            TagField::DiscTotal => "DISCTOTAL",
            TagField::Date => "DATE",
            TagField::Label => "LABEL",
            TagField::CatalogNumber => "CATALOGNUMBER",
            TagField::Genre => "GENRE",
            TagField::Style => "STYLE",
            TagField::MusicbrainzReleaseId => "MUSICBRAINZ_ALBUMID",
            TagField::MusicbrainzRecordingId => "MUSICBRAINZ_TRACKID",
            TagField::MusicbrainzReleaseGroupId => "MUSICBRAINZ_RELEASEGROUPID",
            TagField::DiscogsReleaseId => "DISCOGS_RELEASE_ID",
        }
    }

    /// Generic key for ID3v2 / MP4. `None` = no portable mapping (Vorbis-only custom field).
    fn item_key(self) -> Option<ItemKey> {
        Some(match self {
            TagField::Artist => ItemKey::TrackArtist,
            TagField::AlbumArtist => ItemKey::AlbumArtist,
            TagField::Album => ItemKey::AlbumTitle,
            TagField::Title => ItemKey::TrackTitle,
            TagField::TrackNumber => ItemKey::TrackNumber,
            TagField::TrackTotal => ItemKey::TrackTotal,
            TagField::DiscNumber => ItemKey::DiscNumber,
            TagField::DiscTotal => ItemKey::DiscTotal,
            TagField::Date => ItemKey::RecordingDate,
            TagField::Label => ItemKey::Label,
            TagField::CatalogNumber => ItemKey::CatalogNumber,
            TagField::Genre => ItemKey::Genre,
            TagField::MusicbrainzReleaseId => ItemKey::MusicBrainzReleaseId,
            TagField::MusicbrainzRecordingId => ItemKey::MusicBrainzRecordingId,
            TagField::MusicbrainzReleaseGroupId => ItemKey::MusicBrainzReleaseGroupId,
            TagField::Style | TagField::DiscogsReleaseId => return None,
        })
    }

    fn is_numeric(self) -> bool {
        matches!(
            self,
            TagField::TrackNumber | TagField::TrackTotal | TagField::DiscNumber | TagField::DiscTotal
        )
    }
}

/// Field values; `None` means "absent" (journal "before" values and Undo removals).
pub type FieldMap = BTreeMap<TagField, Option<String>>;

/// Normalizes a value for comparison (`"01"` == `"1"` for numbers, `"3/12"` → `"3"`).
pub fn norm_value(field: TagField, v: Option<&str>) -> Option<String> {
    let t = v.map(str::trim).filter(|s| !s.is_empty())?;
    if field.is_numeric() {
        let head = t.split('/').next().unwrap_or(t).trim();
        if let Ok(n) = head.parse::<u32>() {
            return Some(n.to_string());
        }
    }
    Some(t.to_string())
}

// ------------------------------------------------------------------------------------- gate

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CatalogHit {
    pub track_id: String,
    pub is_cue_slice: bool,
}

/// Decides whether a file may be tagged (see module docs). Pure for testing.
pub fn gate(hits: &[CatalogHit], in_incoming: bool, in_library: bool) -> Result<(), String> {
    if !hits.is_empty() {
        if hits.iter().any(|h| h.is_cue_slice) {
            return Err("CUE image: one file holds several tracks, so it is not tagged per track".into());
        }
        if hits.iter().all(|h| is_stable_track_id(&h.track_id)) {
            return Ok(());
        }
        return Err(STEP2_REASON.into());
    }
    if in_incoming {
        return Ok(());
    }
    if in_library {
        return Err("Not in the catalog yet: wait for the library sync, then try again".into());
    }
    Err("Only library tracks and Incoming files can be tagged".into())
}

// ------------------------------------------------------------------------------ file access

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fmt {
    Flac,
    Vorbis,
    Opus,
    Mpeg,
    Mp4,
}

fn detect(file: &mut File) -> Result<Fmt, String> {
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let ft = Probe::new(std::io::BufReader::new(&mut *file))
        .guess_file_type()
        .map_err(|e| format!("could not probe file type: {e}"))?
        .file_type();
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    match ft {
        Some(FileType::Flac) => Ok(Fmt::Flac),
        Some(FileType::Vorbis) => Ok(Fmt::Vorbis),
        Some(FileType::Opus) => Ok(Fmt::Opus),
        Some(FileType::Mpeg) => Ok(Fmt::Mpeg),
        Some(FileType::Mp4) => Ok(Fmt::Mp4),
        Some(other) => Err(format!("{other:?} files are not supported by the tagger yet")),
        None => Err("unrecognised audio format".into()),
    }
}

/// Opens for in-place editing. On Windows with no sharing, so a file the audio engine (or any
/// other app) has open is reported as busy instead of being edited underneath it.
fn open_exclusive(unc: &Path) -> Result<File, String> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0);
    }
    opts.open(unc).map_err(|e| {
        if e.raw_os_error() == Some(32) || e.raw_os_error() == Some(33) {
            "File is in use (playing or open in another app): skipped".to_string()
        } else {
            format!("could not open for tagging: {e}")
        }
    })
}

fn read_vorbis(vc: &VorbisComments, fields: &[TagField]) -> FieldMap {
    fields.iter().map(|f| (*f, vc.get(f.vorbis_key()).map(str::to_string))).collect()
}

fn read_generic(tag: &Tag, fields: &[TagField]) -> FieldMap {
    fields
        .iter()
        .map(|f| (*f, f.item_key().and_then(|k| tag.get_string(&k).map(str::to_string))))
        .collect()
}

/// Applies `changes` to a generic tag; returns fields that have no mapping for this format.
fn write_generic(tag: &mut Tag, changes: &FieldMap) -> Vec<TagField> {
    let mut unsupported = Vec::new();
    for (f, v) in changes {
        let Some(key) = f.item_key() else {
            unsupported.push(*f);
            continue;
        };
        tag.remove_key(&key);
        if let Some(val) = v {
            tag.insert_text(key, val.clone());
        }
    }
    unsupported
}

fn edit_split<T>(tag: T, changes: &FieldMap) -> (T, Vec<TagField>)
where
    T: SplitTag,
    T::Remainder: MergeTag<Merged = T>,
{
    let (rest, mut generic) = tag.split_tag();
    let unsupported = write_generic(&mut generic, changes);
    (rest.merge_tag(generic), unsupported)
}

fn read_split<T>(tag: &T, fields: &[TagField]) -> FieldMap
where
    T: SplitTag + Clone,
{
    let (_, generic) = tag.clone().split_tag();
    read_generic(&generic, fields)
}

/// Reads `fields` from an open file using the format's concrete tag.
fn read_fields_from(file: &mut File, fmt: Fmt, fields: &[TagField]) -> Result<FieldMap, String> {
    let po = ParseOptions::new();
    let err = |e: lofty::error::LoftyError| format!("could not read tags: {e}");
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    Ok(match fmt {
        Fmt::Flac => {
            let vc = flac_meta::read_meta(file)?.comments()?;
            fields.iter().map(|f| (*f, vc.get(f.vorbis_key()))).collect()
        }
        Fmt::Vorbis => read_vorbis(VorbisFile::read_from(file, po).map_err(err)?.vorbis_comments(), fields),
        Fmt::Opus => read_vorbis(OpusFile::read_from(file, po).map_err(err)?.vorbis_comments(), fields),
        Fmt::Mpeg => {
            let f = MpegFile::read_from(file, po).map_err(err)?;
            f.id3v2().map(|t| read_split(t, fields)).unwrap_or_else(|| empty_map(fields))
        }
        Fmt::Mp4 => {
            let f = Mp4File::read_from(file, po).map_err(err)?;
            f.ilst().map(|t| read_split(t, fields)).unwrap_or_else(|| empty_map(fields))
        }
    })
}

fn empty_map(fields: &[TagField]) -> FieldMap {
    fields.iter().map(|f| (*f, None)).collect()
}

/// Formats the tagger can write in this release. Ogg/Opus and MP4 are preview-only until their
/// writers have fixture-backed audio-integrity tests (lofty 0.21's FLAC writer did not pass).
fn ensure_writable_format(fmt: Fmt) -> Result<(), String> {
    match fmt {
        Fmt::Flac | Fmt::Mpeg => Ok(()),
        Fmt::Vorbis | Fmt::Opus => Err("Ogg/Opus tag writing is not available yet (preview only)".into()),
        Fmt::Mp4 => Err("MP4/M4A tag writing is not available yet (preview only)".into()),
    }
}

/// Writes `changes` through the same handle; returns fields this format cannot hold.
/// `original` is the safety copy (FLAC rebuilds stream the audio frames from it).
fn write_fields_to(
    file: &mut File,
    fmt: Fmt,
    changes: &FieldMap,
    original: &Path,
) -> Result<Vec<TagField>, String> {
    ensure_writable_format(fmt)?;
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    match fmt {
        Fmt::Flac => {
            let meta = flac_meta::read_meta(file)?;
            let mut vc = meta.comments()?;
            for (f, v) in changes {
                vc.set(f.vorbis_key(), v.as_deref());
            }
            let plan = flac_meta::plan_write(&meta, &vc)?;
            let mut src = File::open(original).map_err(|e| format!("open safety copy: {e}"))?;
            flac_meta::execute_plan(file, plan, &mut src, meta.audio_offset)?;
            Ok(Vec::new())
        }
        Fmt::Mpeg => {
            let po = ParseOptions::new();
            let mut f = MpegFile::read_from(file, po).map_err(|e| format!("could not read tags: {e}"))?;
            let tag = f.remove_id3v2().unwrap_or_default();
            let (tag, unsupported): (Id3v2Tag, _) = edit_split(tag, changes);
            f.set_id3v2(tag);
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            f.save_to(file, WriteOptions::default())
                .map_err(|e| format!("could not write tags: {e}"))?;
            Ok(unsupported)
        }
        _ => unreachable!("guarded by ensure_writable_format"),
    }
}

/// Reads the current values of every tagger field (shared read; used by the preview).
pub fn read_current(path: &str) -> Result<FieldMap, String> {
    let unc = paths::to_unc_path(path);
    let mut f = File::open(&unc).map_err(|e| format!("could not open: {e}"))?;
    let fmt = detect(&mut f)?;
    read_fields_from(&mut f, fmt, &TagField::ALL)
}

/// Basic local info (tags + duration) for matching.
pub fn read_local_info(path: &str) -> LocalTrackInfo {
    use lofty::prelude::{Accessor, AudioFile as _};
    let unc = paths::to_unc_path(path);
    let mut info = LocalTrackInfo { path: path.to_string(), ..Default::default() };
    if let Ok(tf) = lofty::read_from_path(&unc) {
        info.duration_ms = Some(tf.properties().duration().as_millis() as u64).filter(|d| *d > 0);
        if let Some(t) = tf.primary_tag().or_else(|| tf.first_tag()) {
            info.title = t.title().map(|s| s.to_string());
            info.artist = t.artist().map(|s| s.to_string());
            info.album = t.album().map(|s| s.to_string());
            info.track_no = t.track();
            info.disc_no = t.disk();
        }
    }
    info
}

// ---------------------------------------------------------------------------------- preview

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldChange {
    pub field: TagField,
    pub current: Option<String>,
    pub proposed: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchedTrack {
    pub disc: u32,
    pub position: u32,
    pub title: String,
    pub length_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagPreviewFile {
    pub path: String,
    pub taggable: bool,
    pub reason: Option<String>,
    pub matched: Option<MatchedTrack>,
    pub duration_warning: bool,
    pub changes: Vec<FieldChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagPreview {
    pub release: ReleaseDetail,
    pub files: Vec<TagPreviewFile>,
    pub unmatched_tracks: usize,
}

/// Proposed values for one release track (only fields the source actually provides).
pub fn proposed_fields(release: &ReleaseDetail, track_idx: usize) -> BTreeMap<TagField, String> {
    let t = &release.tracks[track_idx];
    let mut m = BTreeMap::new();
    let mut put = |f: TagField, v: Option<String>| {
        if let Some(v) = v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            m.insert(f, v);
        }
    };
    let disc_tracks = release.tracks.iter().filter(|x| x.disc == t.disc).count();
    put(TagField::Artist, t.artist.clone().or_else(|| Some(release.artist.clone())));
    put(TagField::AlbumArtist, Some(release.artist.clone()));
    put(TagField::Album, Some(release.title.clone()));
    put(TagField::Title, Some(t.title.clone()));
    put(TagField::TrackNumber, Some(t.position.to_string()));
    put(TagField::TrackTotal, Some(disc_tracks.to_string()));
    if release.disc_total > 1 {
        put(TagField::DiscNumber, Some(t.disc.to_string()));
        put(TagField::DiscTotal, Some(release.disc_total.to_string()));
    }
    put(TagField::Date, release.date.clone());
    put(TagField::Label, release.label.clone());
    put(TagField::CatalogNumber, release.catalog_no.clone());
    put(TagField::Genre, release.genre.clone());
    put(TagField::Style, release.style.clone());
    if release.source == "musicbrainz" {
        put(TagField::MusicbrainzReleaseId, Some(release.id.clone()));
        put(TagField::MusicbrainzRecordingId, t.recording_id.clone());
        put(TagField::MusicbrainzReleaseGroupId, release.release_group_id.clone());
    } else if release.source == "discogs" {
        put(TagField::DiscogsReleaseId, Some(release.id.clone()));
    }
    m
}

/// Diff of current → proposed, skipping fields that already match.
pub fn diff_fields(current: &FieldMap, proposed: &BTreeMap<TagField, String>) -> Vec<FieldChange> {
    proposed
        .iter()
        .filter_map(|(f, p)| {
            let cur = current.get(f).cloned().flatten();
            (norm_value(*f, cur.as_deref()) != norm_value(*f, Some(p))).then(|| FieldChange {
                field: *f,
                current: cur,
                proposed: p.clone(),
            })
        })
        .collect()
}

/// Builds the per-file preview: gate, match, diff. `gate_for` applies the stable-id gate.
pub fn build_preview<G>(paths_in: &[String], release: ReleaseDetail, gate_for: G) -> TagPreview
where
    G: Fn(&str) -> Result<(), String>,
{
    let locals: Vec<LocalTrackInfo> = paths_in.iter().map(|p| read_local_info(p)).collect();
    let assignment = matcher::assign_files(&locals, &release.tracks);
    let mut used = std::collections::HashSet::new();
    let mut files = Vec::with_capacity(paths_in.len());
    for (i, path) in paths_in.iter().enumerate() {
        let gate_res = gate_for(path)
            .and_then(|_| paths::assert_tag_writable(path).map(|_| ()))
            .and_then(|_| {
                let mut f = File::open(paths::to_unc_path(path)).map_err(|e| format!("could not open: {e}"))?;
                ensure_writable_format(detect(&mut f)?)
            });
        let matched_idx = assignment[i];
        if let Some(ti) = matched_idx {
            used.insert(ti);
        }
        let matched = matched_idx.map(|ti| {
            let t = &release.tracks[ti];
            MatchedTrack { disc: t.disc, position: t.position, title: t.title.clone(), length_ms: t.length_ms }
        });
        let duration_warning = matched
            .as_ref()
            .is_some_and(|m| matcher::duration_mismatch(locals[i].duration_ms, m.length_ms));
        let (changes, read_err) = match (matched_idx, read_current(path)) {
            (Some(ti), Ok(cur)) => (diff_fields(&cur, &proposed_fields(&release, ti)), None),
            (_, Err(e)) => (Vec::new(), Some(e)),
            (None, Ok(_)) => (Vec::new(), None),
        };
        let reason = gate_res
            .clone()
            .err()
            .or(read_err)
            .or_else(|| matched_idx.is_none().then(|| "No matching track on this release".to_string()));
        files.push(TagPreviewFile {
            path: path.clone(),
            taggable: reason.is_none(),
            reason,
            matched,
            duration_warning,
            changes,
        });
    }
    let unmatched_tracks = release.tracks.len().saturating_sub(used.len());
    TagPreview { release, files, unmatched_tracks }
}

// ---------------------------------------------------------------------------- apply / undo

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagApplyFile {
    pub path: String,
    /// Fields to set (the user's checked subset of the preview).
    pub set: BTreeMap<TagField, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagEntryPhase {
    Planned,
    Applied,
    Failed,
    Skipped,
    Undone,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagJournalEntry {
    pub path: String,
    pub before: FieldMap,
    pub after: FieldMap,
    pub phase: TagEntryPhase,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagJournal {
    pub version: u32,
    pub operation_id: String,
    pub created_at: String,
    pub source: Option<String>,
    pub release_id: Option<String>,
    pub entries: Vec<TagJournalEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TagApplyResult {
    pub operation_id: String,
    pub applied: usize,
    pub skipped: usize,
    pub failed: usize,
    pub undo_available: bool,
    pub changed_paths: Vec<String>,
    pub errors: Vec<String>,
}

fn valid_op_id(op: &str) -> bool {
    !op.is_empty() && op.len() <= 64 && op.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn journal_path(dir: &Path, op: &str) -> Result<PathBuf, String> {
    if !valid_op_id(op) {
        return Err("invalid tag operation id".into());
    }
    Ok(dir.join(format!("{op}.json")))
}

fn persist(dir: &Path, j: &TagJournal) -> Result<(), String> {
    let disp = paths::display_path(&dir.to_string_lossy());
    paths::assert_writable(&disp)?;
    fs::create_dir_all(dir).map_err(|e| format!("create tag journal dir: {e}"))?;
    let path = journal_path(dir, &j.operation_id)?;
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_vec_pretty(j).map_err(|e| e.to_string())?;
    fs::write(&tmp, body).map_err(|e| format!("write tag journal: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("commit tag journal: {e}"))
}

pub fn load_journal(dir: &Path, op: &str) -> Result<TagJournal, String> {
    let raw = fs::read(journal_path(dir, op)?).map_err(|e| format!("tag journal not found: {e}"))?;
    serde_json::from_slice(&raw).map_err(|e| format!("tag journal unreadable: {e}"))
}

/// blake3 of the audio payload: FLAC frames after the metadata blocks, or MP3 data after the
/// ID3v2 tag (to EOF; trailing ID3v1/APE are rewritten identically). Detects any write that
/// touches audio.
fn audio_hash(file: &mut File, fmt: Fmt) -> Result<String, String> {
    use std::io::Read;
    let start = match fmt {
        Fmt::Flac => flac_meta::read_meta(file)?.audio_offset,
        Fmt::Mpeg => {
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            let mut h = [0u8; 10];
            match file.read_exact(&mut h) {
                Ok(()) if &h[..3] == b"ID3" => {
                    let size = h[6..10].iter().fold(0u64, |acc, b| (acc << 7) | u64::from(b & 0x7F));
                    10 + size + if h[5] & 0x10 != 0 { 10 } else { 0 }
                }
                _ => 0,
            }
        }
        _ => return Err("audio check not available for this format".into()),
    };
    file.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Copies the whole file aside (lofty rewrites everything after STREAMINFO from memory, so a
/// crash mid-write must stay recoverable). Same handle = same inode; the copy is a new file.
fn backup_to(file: &mut File, backup: &Path) -> Result<(), String> {
    if let Some(parent) = backup.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create backup dir: {e}"))?;
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut out = File::create(backup).map_err(|e| format!("create safety copy: {e}"))?;
    std::io::copy(file, &mut out).map_err(|e| format!("write safety copy: {e}"))?;
    out.sync_all().map_err(|e| format!("flush safety copy: {e}"))
}

/// Restores the original bytes **through the same handle** (truncate + write) so hardlinks stay.
fn restore_from(file: &mut File, backup: &Path) -> Result<(), String> {
    let mut src = File::open(backup).map_err(|e| format!("open safety copy: {e}"))?;
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    file.set_len(0).map_err(|e| e.to_string())?;
    std::io::copy(&mut src, file).map_err(|e| format!("restore from safety copy: {e}"))?;
    file.sync_all().map_err(|e| e.to_string())
}

/// Writes `changes` to one file through an exclusive handle, then verifies the tags by
/// re-reading and (FLAC) that the audio frames are byte-identical. On any verification failure
/// the original bytes are restored from the safety copy at `backup`.
fn write_and_verify(path: &str, changes: &FieldMap, backup: &Path) -> Result<(FieldMap, Vec<TagField>), String> {
    let unc = paths::assert_tag_writable(path)?;
    let mut file = open_exclusive(&unc)?;
    let fmt = detect(&mut file)?;
    let fields: Vec<TagField> = changes.keys().copied().collect();
    ensure_writable_format(fmt)?;
    let before = read_fields_from(&mut file, fmt, &fields)?;
    let audio_before = audio_hash(&mut file, fmt)?;
    backup_to(&mut file, backup)?;

    let outcome = (|| -> Result<Vec<TagField>, String> {
        let unsupported = write_fields_to(&mut file, fmt, changes, backup)?;
        file.sync_all().map_err(|e| format!("flush: {e}"))?;
        if audio_hash(&mut file, fmt)? != audio_before {
            return Err("audio frames changed during the tag write".into());
        }
        let after = read_fields_from(&mut file, fmt, &fields)?;
        for (f, want) in changes {
            if unsupported.contains(f) {
                continue;
            }
            if norm_value(*f, after.get(f).cloned().flatten().as_deref()) != norm_value(*f, want.as_deref()) {
                return Err(format!("verification failed for {f:?} after writing"));
            }
        }
        Ok(unsupported)
    })();

    match outcome {
        Ok(unsupported) => {
            let _ = fs::remove_file(backup);
            Ok((before, unsupported))
        }
        Err(e) => match restore_from(&mut file, backup) {
            Ok(()) => {
                let _ = fs::remove_file(backup);
                Err(format!("{e}; original restored"))
            }
            Err(re) => Err(format!(
                "{e}; RESTORE FAILED ({re}): original kept at {}",
                paths::display_path(&backup.to_string_lossy())
            )),
        },
    }
}

fn backup_path(journal_dir: &Path, op: &str) -> PathBuf {
    journal_dir.join(format!("{op}.safety-copy"))
}

/// Applies tag edits with a journal. `gate_for` re-checks the stable-id gate at apply time.
pub fn apply_tags<G>(
    files: &[TagApplyFile],
    journal_dir: &Path,
    op_id: String,
    source: Option<String>,
    release_id: Option<String>,
    gate_for: G,
) -> Result<TagApplyResult, String>
where
    G: Fn(&str) -> Result<(), String>,
{
    let mut journal = TagJournal {
        version: 1,
        operation_id: op_id.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
        source,
        release_id,
        entries: Vec::new(),
    };
    let mut res = TagApplyResult { operation_id: op_id, ..Default::default() };

    for f in files {
        let changes: FieldMap = f.set.iter().map(|(k, v)| (*k, Some(v.clone()))).collect();
        if changes.is_empty() {
            continue;
        }
        if let Err(e) = gate_for(&f.path).and_then(|_| paths::assert_tag_writable(&f.path).map(|_| ())) {
            res.skipped += 1;
            res.errors.push(format!("{}: {e}", f.path));
            continue;
        }
        // Capture "before" and journal it BEFORE touching the file.
        let before = match read_current(&f.path) {
            Ok(all) => changes.keys().map(|k| (*k, all.get(k).cloned().flatten())).collect::<FieldMap>(),
            Err(e) => {
                res.failed += 1;
                res.errors.push(format!("{}: {e}", f.path));
                continue;
            }
        };
        journal.entries.push(TagJournalEntry {
            path: f.path.clone(),
            before,
            after: changes.clone(),
            phase: TagEntryPhase::Planned,
            detail: None,
        });
        persist(journal_dir, &journal)?;
        let idx = journal.entries.len() - 1;
        match write_and_verify(&f.path, &changes, &backup_path(journal_dir, &journal.operation_id)) {
            Ok((before_exact, unsupported)) => {
                let entry = &mut journal.entries[idx];
                entry.before = before_exact;
                for u in &unsupported {
                    entry.after.remove(u);
                    entry.before.remove(u);
                }
                entry.phase = TagEntryPhase::Applied;
                if !unsupported.is_empty() {
                    entry.detail = Some(format!("not supported by this format: {unsupported:?}"));
                }
                res.applied += 1;
                res.changed_paths.push(f.path.clone());
            }
            Err(e) => {
                let entry = &mut journal.entries[idx];
                let busy = e.starts_with("File is in use");
                entry.phase = if busy { TagEntryPhase::Skipped } else { TagEntryPhase::Failed };
                entry.detail = Some(e.clone());
                if busy {
                    res.skipped += 1;
                } else {
                    res.failed += 1;
                }
                res.errors.push(format!("{}: {e}", f.path));
            }
        }
        persist(journal_dir, &journal)?;
    }
    res.undo_available = res.applied > 0;
    Ok(res)
}

/// Restores the journaled "before" values for files whose tags still match what we wrote.
pub fn undo_tags(op_id: &str, journal_dir: &Path) -> Result<TagApplyResult, String> {
    let mut journal = load_journal(journal_dir, op_id)?;
    let mut res = TagApplyResult { operation_id: op_id.to_string(), ..Default::default() };
    for i in 0..journal.entries.len() {
        if journal.entries[i].phase != TagEntryPhase::Applied {
            continue;
        }
        let entry = journal.entries[i].clone();
        let fields: Vec<TagField> = entry.after.keys().copied().collect();
        let current = match read_current(&entry.path) {
            Ok(c) => c,
            Err(e) => {
                res.failed += 1;
                res.errors.push(format!("{}: {e}", entry.path));
                continue;
            }
        };
        let untouched = fields.iter().all(|f| {
            norm_value(*f, current.get(f).cloned().flatten().as_deref())
                == norm_value(*f, entry.after.get(f).cloned().flatten().as_deref())
        });
        if !untouched {
            res.skipped += 1;
            res.errors.push(format!("{}: tags changed since tagging; left as is", entry.path));
            continue;
        }
        match write_and_verify(&entry.path, &entry.before, &backup_path(journal_dir, op_id)) {
            Ok(_) => {
                journal.entries[i].phase = TagEntryPhase::Undone;
                res.applied += 1;
                res.changed_paths.push(entry.path.clone());
            }
            Err(e) => {
                res.failed += 1;
                res.errors.push(format!("{}: {e}", entry.path));
            }
        }
        persist(journal_dir, &journal)?;
    }
    Ok(res)
}

#[cfg(test)]
mod tests;
