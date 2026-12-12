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
pub mod targets;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ts_rs::TS)]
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

/// All values of one field in file order (Vorbis comments and ID3v2.4 text frames may hold
/// several, e.g. `GENRE=Ambient`, `GENRE=IDM`). Empty = absent. Journaled as `null`, `"x"` or
/// `["a", "b"]`; v0.5.7 test journals (`null` / `"x"`) still parse.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Values(pub Vec<String>);

impl Values {
    pub fn none() -> Self {
        Self(Vec::new())
    }
    pub fn one(v: impl Into<String>) -> Self {
        Self(vec![v.into()])
    }
    /// Human-readable (`"Ambient; IDM"`), `None` if absent.
    pub fn display(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| self.0.join("; "))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum ValuesRepr {
    Many(Vec<String>),
    One(Option<String>),
}

impl Serialize for Values {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0.len() {
            0 => ValuesRepr::One(None).serialize(s),
            1 => ValuesRepr::One(Some(self.0[0].clone())).serialize(s),
            _ => ValuesRepr::Many(self.0.clone()).serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Values {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match ValuesRepr::deserialize(d)? {
            ValuesRepr::Many(v) => Values(v),
            ValuesRepr::One(v) => Values(v.into_iter().collect()),
        })
    }
}

/// Field values keyed by field; see [`Values`].
pub type FieldMap = BTreeMap<TagField, Values>;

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

/// Normalized, non-empty values for comparison (order kept).
pub fn norm_values(field: TagField, v: Option<&Values>) -> Vec<String> {
    v.map(|vals| vals.0.iter().filter_map(|x| norm_value(field, Some(x))).collect()).unwrap_or_default()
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
    // Library first: an uncatalogued library file is refused even when an (overlapping)
    // Incoming root also contains it.
    if in_library {
        return Err("Not in the catalog yet: wait for the library sync, then try again".into());
    }
    if in_incoming {
        return Ok(());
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
    fields
        .iter()
        .map(|f| (*f, Values(vc.get_all(f.vorbis_key()).map(str::to_string).collect())))
        .collect()
}

fn read_generic(tag: &Tag, fields: &[TagField]) -> FieldMap {
    fields
        .iter()
        .map(|f| {
            let vals = f.item_key().map(|k| tag.get_strings(&k).map(str::to_string).collect()).unwrap_or_default();
            (*f, Values(vals))
        })
        .collect()
}

/// Applies `changes` to a generic tag (every value kept; lofty joins several into one ID3v2.4
/// text frame); returns fields that have no mapping for this format.
fn write_generic(tag: &mut Tag, changes: &FieldMap) -> Vec<TagField> {
    use lofty::tag::{ItemValue, TagItem};
    let mut unsupported = Vec::new();
    for (f, v) in changes {
        let Some(key) = f.item_key() else {
            unsupported.push(*f);
            continue;
        };
        tag.remove_key(&key);
        for val in &v.0 {
            tag.push(TagItem::new(key.clone(), ItemValue::Text(val.clone())));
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

/// Reads `fields` from an open file using the format's concrete tag. `strict`: refuse FLAC
/// values that are not valid UTF-8 (they could not be journaled and restored byte-exactly).
fn read_fields_from(file: &mut File, fmt: Fmt, fields: &[TagField], strict: bool) -> Result<FieldMap, String> {
    let po = ParseOptions::new();
    let err = |e: lofty::error::LoftyError| format!("could not read tags: {e}");
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    Ok(match fmt {
        Fmt::Flac => {
            let vc = flac_meta::read_meta(file)?.comments()?;
            let mut out = FieldMap::new();
            for f in fields {
                out.insert(*f, Values(vc.get_all(f.vorbis_key(), strict)?));
            }
            out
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
    fields.iter().map(|f| (*f, Values::none())).collect()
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
                vc.set_all(f.vorbis_key(), &v.0);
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
    read_fields_from(&mut f, fmt, &TagField::ALL, false)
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

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct FieldChange {
    pub field: TagField,
    pub current: Option<String>,
    pub proposed: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct MatchedTrack {
    pub disc: u32,
    pub position: u32,
    pub title: String,
    pub length_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct TagPreviewFile {
    pub path: String,
    pub taggable: bool,
    pub reason: Option<String>,
    pub matched: Option<MatchedTrack>,
    pub duration_warning: bool,
    pub changes: Vec<FieldChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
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
            let cur = current.get(f);
            let want: Vec<String> = norm_value(*f, Some(p)).into_iter().collect();
            (norm_values(*f, cur) != want).then(|| FieldChange {
                field: *f,
                current: cur.and_then(Values::display),
                proposed: p.clone(),
            })
        })
        .collect()
}

/// Builds the per-file preview: gate, match, diff. `resolve` applies the stable-id gate and
/// maps each path to the file that would be written (see [`targets::TagTargets::resolve`]).
pub fn build_preview<G>(paths_in: &[String], release: ReleaseDetail, resolve: G) -> TagPreview
where
    G: Fn(&str) -> Result<String, String>,
{
    let locals: Vec<LocalTrackInfo> = paths_in.iter().map(|p| read_local_info(p)).collect();
    let assignment = matcher::assign_files(&locals, &release.tracks);
    let mut used = std::collections::HashSet::new();
    let mut files = Vec::with_capacity(paths_in.len());
    for (i, path) in paths_in.iter().enumerate() {
        let gate_res = resolve(path)
            .and_then(|target| paths::assert_tag_writable(&target).map(|_| target))
            .and_then(|target| {
                let mut f = File::open(paths::to_unc_path(&target)).map_err(|e| format!("could not open: {e}"))?;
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

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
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
    /// The file actually written (library original, never a canonical projection path).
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
    /// "Artist – Title" of the release, for the Find Tags undo banner (absent in older journals).
    #[serde(default)]
    pub release_label: Option<String>,
    pub entries: Vec<TagJournalEntry>,
}

/// Where a tag operation's values came from, recorded in its journal.
#[derive(Debug, Clone, Default)]
pub struct JournalMeta {
    pub source: Option<String>,
    pub release_id: Option<String>,
    pub release_label: Option<String>,
}

/// One earlier tag operation that can still be undone on some of the selected files.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct TagUndoCandidate {
    pub operation_id: String,
    pub created_at: String,
    pub source: Option<String>,
    pub release_label: Option<String>,
    /// The selected paths (as given) this operation can restore.
    pub paths: Vec<String>,
    /// Files of the whole operation still in the Applied phase.
    pub total_pending: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, ts_rs::TS)]
pub struct TagApplyResult {
    pub operation_id: String,
    pub applied: usize,
    pub skipped: usize,
    pub failed: usize,
    pub undo_available: bool,
    /// Files written: each resolved target, plus the caller's path for it when that differs
    /// (a canonical hardlink name), so the UI can match the paths it sent.
    pub changed_paths: Vec<String>,
    pub errors: Vec<String>,
    /// The batch stopped early because a file could not be restored after a failed write.
    #[serde(default)]
    pub halted: bool,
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

/// Refuses journal/safety-copy locations inside media roots; creates the folder.
fn prepare_journal_dir(dir: &Path) -> Result<(), String> {
    let disp = paths::display_path(&dir.to_string_lossy());
    paths::assert_writable(&disp)?;
    fs::create_dir_all(dir).map_err(|e| format!("create tag journal dir: {e}"))
}

fn persist(dir: &Path, j: &TagJournal) -> Result<(), String> {
    prepare_journal_dir(dir)?;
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

/// Byte range of the MP3 audio payload: after a (valid) ID3v2 tag, before trailing ID3v1
/// (`TAG`, 128 bytes) and APEv2 (`APETAGEX` footer) tags, which lofty may re-serialize.
fn mpeg_audio_range(file: &mut File) -> Result<(u64, u64), String> {
    use std::io::Read;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut h = [0u8; 10];
    let start = match file.read_exact(&mut h) {
        Ok(()) if &h[..3] == b"ID3" => {
            if h[6..10].iter().any(|b| b & 0x80 != 0) {
                return Err("corrupt ID3v2 header (size is not syncsafe)".into());
            }
            let size = h[6..10].iter().fold(0u64, |acc, b| (acc << 7) | u64::from(*b));
            10 + size + if h[5] & 0x10 != 0 { 10 } else { 0 }
        }
        _ => 0,
    };
    let mut end = len;
    if end >= start + 128 {
        let mut t = [0u8; 3];
        file.seek(SeekFrom::Start(end - 128)).map_err(|e| e.to_string())?;
        file.read_exact(&mut t).map_err(|e| e.to_string())?;
        if &t == b"TAG" {
            end -= 128;
        }
    }
    if end >= start + 32 {
        let mut footer = [0u8; 32];
        file.seek(SeekFrom::Start(end - 32)).map_err(|e| e.to_string())?;
        file.read_exact(&mut footer).map_err(|e| e.to_string())?;
        if &footer[..8] == b"APETAGEX" {
            let size = u64::from(u32::from_le_bytes(footer[12..16].try_into().unwrap()));
            let has_header = footer[23] & 0x80 != 0; // flags bit 31
            let total = size + if has_header { 32 } else { 0 };
            if total <= end - start {
                end -= total;
            }
        }
    }
    if start >= end {
        return Err("no MPEG audio after the ID3v2 tag (corrupt tag size?)".into());
    }
    Ok((start, end))
}

/// blake3 of the audio payload: FLAC frames after the metadata blocks, or MP3 frames between
/// the ID3v2 tag and any trailing ID3v1/APE tag. Detects any write that touches audio.
fn audio_hash(file: &mut File, fmt: Fmt) -> Result<String, String> {
    use std::io::Read;
    let (start, end) = match fmt {
        Fmt::Flac => (flac_meta::read_meta(file)?.audio_offset, file.metadata().map_err(|e| e.to_string())?.len()),
        Fmt::Mpeg => mpeg_audio_range(file)?,
        _ => return Err("audio check not available for this format".into()),
    };
    file.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    let mut hasher = blake3::Hasher::new();
    let mut take = (&mut *file).take(end - start);
    std::io::copy(&mut take, &mut hasher).map_err(|e| e.to_string())?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// Audio bytes checked around an in-place FLAC write, from each end of the audio frames.
const BOUNDARY_CHECK: u64 = 1 << 20;

/// What proves a write left the audio alone. Whole-file writes (rebuilds, other formats) hash
/// every audio byte. An in-place FLAC write is one contiguous write of exactly the metadata
/// region at offset 0, so the only audio it could ever reach is what directly follows that
/// region: hashing the first (and last) [`BOUNDARY_CHECK`] bytes of audio plus the file length
/// catches any overrun without reading hundreds of MB from disk.
fn audio_check(file: &mut File, fmt: Fmt, header_only: bool) -> Result<String, String> {
    if !header_only {
        return audio_hash(file, fmt);
    }
    use std::io::Read;
    let start = flac_meta::read_meta(file)?.audio_offset;
    let end = file.metadata().map_err(|e| e.to_string())?.len();
    let mut hasher = blake3::Hasher::new();
    hasher.update(&start.to_le_bytes());
    hasher.update(&end.to_le_bytes());
    let head_end = end.min(start.saturating_add(BOUNDARY_CHECK));
    let tail_start = end.saturating_sub(BOUNDARY_CHECK).max(head_end);
    for (a, b) in [(start, head_end), (tail_start, end)] {
        if b > a {
            file.seek(SeekFrom::Start(a)).map_err(|e| e.to_string())?;
            std::io::copy(&mut (&mut *file).take(b - a), &mut hasher).map_err(|e| e.to_string())?;
        }
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn whole_hash(file: &mut File) -> Result<String, String> {
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(file, &mut hasher).map_err(|e| e.to_string())?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// Copies the file aside before any write: all of it, or only its first `limit` bytes (the
/// FLAC metadata region, for an in-place tag write). The copy is a **new** file in the journal
/// folder (`create_new`: an existing copy, e.g. left by a failed restore or a crash, is never
/// truncated or reused). Returns the blake3 of the bytes copied.
fn backup_to(file: &mut File, backup: &Path, limit: Option<u64>) -> Result<String, String> {
    if let Some(parent) = backup.parent() {
        prepare_journal_dir(parent)?;
    }
    paths::assert_writable(&paths::display_path(&backup.to_string_lossy()))?;
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut out = OpenOptions::new().write(true).create_new(true).open(backup).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!(
                "an earlier safety copy is still at {} (from an interrupted tag write): restore or remove it first",
                paths::display_path(&backup.to_string_lossy())
            )
        } else {
            format!("create safety copy: {e}")
        }
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut tee = TeeWriter { out: &mut out, hasher: &mut hasher };
    use std::io::Read;
    let copied = std::io::copy(&mut (&mut *file).take(limit.unwrap_or(u64::MAX)), &mut tee)
        .map_err(|e| format!("write safety copy: {e}"))?;
    if limit.is_some_and(|n| n != copied) {
        // Nothing was written to the file yet, so this partial copy holds nothing worth keeping.
        drop(out);
        let _ = fs::remove_file(backup);
        return Err("safety copy came out short of the metadata region".into());
    }
    out.sync_all().map_err(|e| format!("flush safety copy: {e}"))?;
    Ok(hasher.finalize().to_hex().to_string())
}

struct TeeWriter<'a> {
    out: &'a mut File,
    hasher: &'a mut blake3::Hasher,
}

impl std::io::Write for TeeWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.out.write(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Restores the original bytes **through the same handle** (truncate + write) so hardlinks
/// stay, then proves it: the file must hash to exactly what was copied aside. Only then may
/// the caller delete the safety copy.
fn restore_from(file: &mut File, backup: &Path, original_hash: &str) -> Result<(), String> {
    let mut src = File::open(backup).map_err(|e| format!("open safety copy: {e}"))?;
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    file.set_len(0).map_err(|e| e.to_string())?;
    #[cfg(test)]
    if faults::hit(backup, faults::Fault::FailRestore) {
        return Err("simulated I/O error during restore".into());
    }
    std::io::copy(&mut src, file).map_err(|e| format!("restore from safety copy: {e}"))?;
    file.sync_all().map_err(|e| e.to_string())?;
    if whole_hash(file)? != original_hash {
        return Err("restored bytes do not match the safety copy".into());
    }
    Ok(())
}

/// What was copied aside before a write, and how a restore is proven.
enum SafetyCopy {
    /// The whole file: needed whenever audio frames are rewritten or moved (MP3, Ogg, MP4, and
    /// FLAC files whose new tags do not fit the existing metadata region).
    Whole { hash: String },
    /// Only the FLAC metadata region `[0, len)`. Used when the new tags fit that region exactly
    /// (absorbing padding): the write then covers `[0, len)` and nothing after it, so the audio
    /// frames are never written. Copying a few KB instead of the whole file is what makes these
    /// writes fast on long tracks.
    Header { len: u64, hash: String, file_len: u64 },
}

/// The in-place FLAC metadata bytes for `changes`, if they fit the current metadata region
/// exactly; `None` when the file needs a rebuild (or is not a plain `fLaC` stream).
fn flac_in_place_plan(file: &mut File, changes: &FieldMap) -> Result<Option<Vec<u8>>, String> {
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let meta = flac_meta::read_meta(file)?;
    let mut vc = meta.comments()?;
    for (f, v) in changes {
        vc.set_all(f.vorbis_key(), &v.0);
    }
    Ok(match flac_meta::plan_write(&meta, &vc)? {
        flac_meta::FlacWritePlan::InPlace(bytes) if bytes.len() as u64 == meta.audio_offset && bytes.starts_with(b"fLaC") => {
            Some(bytes)
        }
        _ => None,
    })
}

/// Writes the in-place metadata region. Refuses anything but exactly `region_len` bytes, so it
/// can never reach the audio frames that follow.
fn write_flac_header_in_place(file: &mut File, bytes: &[u8], region_len: u64) -> Result<(), String> {
    use std::io::Write;
    if bytes.len() as u64 != region_len {
        return Err("refusing in-place write: new metadata does not match the region size".into());
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| format!("write metadata: {e}"))?;
    file.flush().map_err(|e| e.to_string())
}

/// Restores a [`SafetyCopy::Header`] through the same handle, then proves it: the copy is
/// intact, the file has its original length, its first `len` bytes are the copy, and the audio
/// frames hash as before the write.
fn restore_header_from(
    file: &mut File,
    backup: &Path,
    (len, hash, file_len): (u64, &str, u64),
    fmt: Fmt,
    audio_before: &str,
) -> Result<(), String> {
    use std::io::{Read, Write};
    let data = fs::read(backup).map_err(|e| format!("open safety copy: {e}"))?;
    if data.len() as u64 != len || blake3::hash(&data).to_hex().as_str() != hash {
        return Err("safety copy does not match what was copied aside".into());
    }
    #[cfg(test)]
    if faults::hit(backup, faults::Fault::FailRestore) {
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        file.write_all(&vec![0u8; data.len()]).map_err(|e| e.to_string())?;
        return Err("simulated I/O error during restore".into());
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    file.write_all(&data).map_err(|e| format!("restore from safety copy: {e}"))?;
    file.sync_all().map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() != file_len {
        return Err("file length changed".into());
    }
    let mut back = vec![0u8; data.len()];
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    file.read_exact(&mut back).map_err(|e| e.to_string())?;
    if back != data {
        return Err("restored metadata does not match the safety copy".into());
    }
    if audio_check(file, fmt, true)? != audio_before {
        return Err("audio frames differ from before the write".into());
    }
    Ok(())
}

#[derive(Debug)]
enum WriteError {
    /// Another process has the file open; nothing was touched.
    Busy(String),
    /// Nothing written, or written and restored byte-exactly.
    Failed(String),
    /// The file may be damaged; the original bytes are only in the safety copy.
    RestoreFailed(String),
}

impl WriteError {
    fn message(&self) -> &str {
        match self {
            WriteError::Busy(m) | WriteError::Failed(m) | WriteError::RestoreFailed(m) => m,
        }
    }
}

/// Test-only fault injection (thread-local; apply/undo run on the test thread).
#[cfg(test)]
pub(crate) mod faults {
    use std::cell::RefCell;
    use std::path::Path;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Fault {
        /// Post-write verification fails (forces a restore).
        FailVerify,
        /// The restore truncates the file, then fails.
        FailRestore,
    }

    thread_local! {
        static FAULTS: RefCell<Vec<(String, Fault)>> = const { RefCell::new(Vec::new()) };
    }

    /// Faults trigger for paths (target files or safety copies) containing `needle`.
    pub fn inject(needle: &str, f: Fault) {
        FAULTS.with(|v| v.borrow_mut().push((needle.to_string(), f)));
    }

    pub fn clear() {
        FAULTS.with(|v| v.borrow_mut().clear());
    }

    pub fn hit(path: &Path, f: Fault) -> bool {
        let p = path.to_string_lossy();
        FAULTS.with(|v| v.borrow().iter().any(|(n, x)| *x == f && p.contains(n.as_str())))
    }
}

/// Writes `changes` to one file through an exclusive handle, then verifies the tags by
/// re-reading and that the audio payload is byte-identical. On any verification failure the
/// original bytes are restored from the safety copy at `backup` (and proven identical) before
/// the copy is removed; if that fails, the copy is kept and the error is fatal for the batch.
fn write_and_verify(path: &str, changes: &FieldMap, backup: &Path) -> Result<(FieldMap, Vec<TagField>), WriteError> {
    let unc = paths::assert_tag_writable(path).map_err(WriteError::Failed)?;
    let mut file = open_exclusive(&unc).map_err(|e| {
        if e.starts_with("File is in use") {
            WriteError::Busy(e)
        } else {
            WriteError::Failed(e)
        }
    })?;
    let fail = WriteError::Failed;
    let fmt = detect(&mut file).map_err(fail)?;
    ensure_writable_format(fmt).map_err(fail)?;
    let fields: Vec<TagField> = changes.keys().copied().collect();
    let before = read_fields_from(&mut file, fmt, &fields, true).map_err(fail)?;
    let in_place = if matches!(fmt, Fmt::Flac) { flac_in_place_plan(&mut file, changes).map_err(fail)? } else { None };
    let header_only = in_place.is_some();
    let audio_before = audio_check(&mut file, fmt, header_only).map_err(fail)?;
    let safety = match &in_place {
        Some(bytes) => {
            let len = bytes.len() as u64;
            let file_len = file.metadata().map_err(|e| fail(e.to_string()))?.len();
            SafetyCopy::Header { len, hash: backup_to(&mut file, backup, Some(len)).map_err(fail)?, file_len }
        }
        None => SafetyCopy::Whole { hash: backup_to(&mut file, backup, None).map_err(fail)? },
    };

    let outcome = (|| -> Result<Vec<TagField>, String> {
        let unsupported = match (&in_place, &safety) {
            (Some(bytes), SafetyCopy::Header { len, file_len, .. }) => {
                write_flac_header_in_place(&mut file, bytes, *len)?;
                file.sync_all().map_err(|e| format!("flush: {e}"))?;
                // The region reads back exactly as planned and the file did not grow or shrink.
                use std::io::Read;
                let mut back = vec![0u8; bytes.len()];
                file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
                file.read_exact(&mut back).map_err(|e| e.to_string())?;
                if back != *bytes {
                    return Err("metadata read back differs from what was written".into());
                }
                if file.metadata().map_err(|e| e.to_string())?.len() != *file_len {
                    return Err("file length changed during an in-place tag write".into());
                }
                Vec::new()
            }
            _ => write_fields_to(&mut file, fmt, changes, backup)?,
        };
        file.sync_all().map_err(|e| format!("flush: {e}"))?;
        #[cfg(test)]
        if faults::hit(&unc, faults::Fault::FailVerify) {
            return Err("simulated verification failure".into());
        }
        if audio_check(&mut file, fmt, header_only)? != audio_before {
            return Err("audio frames changed during the tag write".into());
        }
        let after = read_fields_from(&mut file, fmt, &fields, false)?;
        for (f, want) in changes {
            if unsupported.contains(f) {
                continue;
            }
            if norm_values(*f, after.get(f)) != norm_values(*f, Some(want)) {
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
        Err(e) => {
            let restored = match &safety {
                SafetyCopy::Whole { hash } => restore_from(&mut file, backup, hash),
                SafetyCopy::Header { len, hash, file_len } => {
                    restore_header_from(&mut file, backup, (*len, hash, *file_len), fmt, &audio_before)
                }
            };
            let kept = match &safety {
                SafetyCopy::Whole { .. } => "original kept at".to_string(),
                SafetyCopy::Header { len, .. } => {
                    format!("original metadata (first {len} bytes; the audio frames were not written) kept at")
                }
            };
            match restored {
                Ok(()) => {
                    let _ = fs::remove_file(backup);
                    Err(WriteError::Failed(format!("{e}; original restored")))
                }
                Err(re) => Err(WriteError::RestoreFailed(format!(
                    "{e}; RESTORE FAILED ({re}): {kept} {}",
                    paths::display_path(&backup.to_string_lossy())
                ))),
            }
        }
    }
}

/// One safety-copy slot per journal entry and direction, so a copy kept after a failed
/// restore is never touched by the next file or by Undo.
fn backup_path(journal_dir: &Path, op: &str, kind: &str, idx: usize) -> PathBuf {
    journal_dir.join(format!("{op}.{kind}-{idx}.safety-copy"))
}

/// Applies tag edits with a journal. `resolve` re-checks the stable-id gate at apply time and
/// returns the file to write (the library original for a canonical path).
#[cfg(test)]
pub fn apply_tags<G>(
    files: &[TagApplyFile],
    journal_dir: &Path,
    op_id: String,
    source: Option<String>,
    release_id: Option<String>,
    resolve: G,
) -> Result<TagApplyResult, String>
where
    G: Fn(&str) -> Result<String, String>,
{
    apply_tags_with(files, journal_dir, op_id, JournalMeta { source, release_id, release_label: None }, resolve)
}

pub fn apply_tags_with<G>(
    files: &[TagApplyFile],
    journal_dir: &Path,
    op_id: String,
    meta: JournalMeta,
    resolve: G,
) -> Result<TagApplyResult, String>
where
    G: Fn(&str) -> Result<String, String>,
{
    if !valid_op_id(&op_id) {
        return Err("invalid tag operation id".into());
    }
    prepare_journal_dir(journal_dir)?;
    let mut journal = TagJournal {
        version: 2,
        operation_id: op_id.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
        source: meta.source,
        release_id: meta.release_id,
        release_label: meta.release_label.filter(|s| !s.trim().is_empty()),
        entries: Vec::new(),
    };
    let mut res = TagApplyResult { operation_id: op_id, ..Default::default() };
    let mut written = std::collections::HashSet::new();

    for f in files {
        let changes: FieldMap = f.set.iter().map(|(k, v)| (*k, Values::one(v.clone()))).collect();
        if changes.is_empty() {
            continue;
        }
        let target = match resolve(&f.path).and_then(|t| paths::assert_tag_writable(&t).map(|_| t)) {
            Ok(t) => t,
            Err(e) => {
                res.skipped += 1;
                res.errors.push(format!("{}: {e}", f.path));
                continue;
            }
        };
        if !written.insert(paths::compare_key(&target)) {
            res.skipped += 1;
            res.errors.push(format!("{}: same file listed twice; tagged once", f.path));
            continue;
        }
        // Capture "before" and journal it BEFORE touching the file.
        let before = match read_current(&target) {
            Ok(all) => changes.keys().map(|k| (*k, all.get(k).cloned().unwrap_or_default())).collect::<FieldMap>(),
            Err(e) => {
                res.failed += 1;
                res.errors.push(format!("{}: {e}", f.path));
                continue;
            }
        };
        journal.entries.push(TagJournalEntry {
            path: target.clone(),
            before,
            after: changes.clone(),
            phase: TagEntryPhase::Planned,
            detail: None,
        });
        persist(journal_dir, &journal)?;
        let idx = journal.entries.len() - 1;
        let backup = backup_path(journal_dir, &journal.operation_id, "apply", idx);
        match write_and_verify(&target, &changes, &backup) {
            Ok((before_exact, unsupported)) => {
                let entry = &mut journal.entries[idx];
                entry.before = before_exact;
                for u in &unsupported {
                    entry.after.remove(u);
                    entry.before.remove(u);
                }
                if entry.after.is_empty() {
                    entry.phase = TagEntryPhase::Skipped;
                    entry.detail = Some("no field this format can hold".into());
                    res.skipped += 1;
                } else {
                    entry.phase = TagEntryPhase::Applied;
                    if !unsupported.is_empty() {
                        entry.detail = Some(format!("not supported by this format: {unsupported:?}"));
                    }
                    res.applied += 1;
                    res.changed_paths.push(target.clone());
                    if paths::compare_key(&f.path) != paths::compare_key(&target) {
                        res.changed_paths.push(f.path.clone());
                    }
                }
            }
            Err(err) => {
                let entry = &mut journal.entries[idx];
                let msg = err.message().to_string();
                entry.detail = Some(msg.clone());
                res.errors.push(format!("{}: {msg}", f.path));
                match err {
                    WriteError::Busy(_) => {
                        entry.phase = TagEntryPhase::Skipped;
                        res.skipped += 1;
                    }
                    WriteError::Failed(_) => {
                        entry.phase = TagEntryPhase::Failed;
                        res.failed += 1;
                    }
                    WriteError::RestoreFailed(_) => {
                        entry.phase = TagEntryPhase::Failed;
                        res.failed += 1;
                        res.halted = true;
                    }
                }
            }
        }
        persist(journal_dir, &journal)?;
        if res.halted {
            res.errors.push("Stopped: a file could not be restored after a failed write; nothing else was touched".into());
            break;
        }
    }
    res.undo_available = res.applied > 0;
    Ok(res)
}

/// Restores the journaled "before" values for files whose tags still match what we wrote.
/// Every entry passes the same `resolve` gate as Apply (a file re-indexed with a whole-file
/// id since, or a hand-edited journal path, is refused) and must resolve to itself.
#[cfg(test)]
pub fn undo_tags<G>(op_id: &str, journal_dir: &Path, resolve: G) -> Result<TagApplyResult, String>
where
    G: Fn(&str) -> Result<String, String>,
{
    undo_tags_scoped(op_id, journal_dir, None, resolve)
}

/// Current tags still hold every value this entry wrote (the only state Undo will restore from).
fn still_as_written(entry: &TagJournalEntry, current: &FieldMap) -> bool {
    entry.after.iter().all(|(f, want)| norm_values(*f, current.get(f)) == norm_values(*f, Some(want)))
}

/// Like [`undo_tags`], but with `only` set it restores just the entries for those files (given
/// as the user selected them; each passes `resolve` to its library original). Other entries stay
/// Applied and can be undone later.
pub fn undo_tags_scoped<G>(
    op_id: &str,
    journal_dir: &Path,
    only: Option<&[String]>,
    resolve: G,
) -> Result<TagApplyResult, String>
where
    G: Fn(&str) -> Result<String, String>,
{
    let mut journal = load_journal(journal_dir, op_id)?;
    prepare_journal_dir(journal_dir)?;
    // Target key → the caller's names for it (e.g. a canonical hardlink path), reported back in
    // `changed_paths` so the UI can match what it sent.
    let scope: Option<std::collections::HashMap<String, Vec<String>>> = only.map(|ps| {
        let mut m: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        for p in ps {
            if let Ok(t) = resolve(p) {
                m.entry(paths::compare_key(&t)).or_default().push(p.clone());
            }
        }
        m
    });
    let mut res = TagApplyResult { operation_id: op_id.to_string(), ..Default::default() };
    for i in 0..journal.entries.len() {
        if journal.entries[i].phase != TagEntryPhase::Applied {
            continue;
        }
        if let Some(s) = &scope {
            if !s.contains_key(&paths::compare_key(&journal.entries[i].path)) {
                continue;
            }
        }
        let entry = journal.entries[i].clone();
        let refuse = |res: &mut TagApplyResult, why: String| {
            res.skipped += 1;
            res.errors.push(format!("{}: {why}", entry.path));
        };
        if entry.after.is_empty() || entry.after.keys().any(|k| !entry.before.contains_key(k)) {
            refuse(&mut res, "journal entry is incomplete; left as is".into());
            continue;
        }
        match resolve(&entry.path) {
            Ok(t) if paths::compare_key(&t) == paths::compare_key(&entry.path) => {}
            Ok(_) => {
                refuse(&mut res, "journal path is not a library original; left as is".into());
                continue;
            }
            Err(e) => {
                refuse(&mut res, e);
                continue;
            }
        }
        let current = match read_current(&entry.path) {
            Ok(c) => c,
            Err(e) => {
                res.failed += 1;
                res.errors.push(format!("{}: {e}", entry.path));
                continue;
            }
        };
        if !still_as_written(&entry, &current) {
            refuse(&mut res, "tags changed since tagging; left as is".into());
            continue;
        }
        let restore: FieldMap = entry.after.keys().map(|k| (*k, entry.before[k].clone())).collect();
        match write_and_verify(&entry.path, &restore, &backup_path(journal_dir, op_id, "undo", i)) {
            Ok(_) => {
                journal.entries[i].phase = TagEntryPhase::Undone;
                res.applied += 1;
                res.changed_paths.push(entry.path.clone());
                let key = paths::compare_key(&entry.path);
                if let Some(names) = scope.as_ref().and_then(|s| s.get(&key)) {
                    res.changed_paths.extend(names.iter().filter(|n| paths::compare_key(n) != key).cloned());
                }
            }
            Err(err) => {
                let msg = err.message().to_string();
                res.errors.push(format!("{}: {msg}", entry.path));
                match err {
                    WriteError::Busy(_) => res.skipped += 1,
                    WriteError::Failed(_) => res.failed += 1,
                    WriteError::RestoreFailed(_) => {
                        res.failed += 1;
                        res.halted = true;
                        journal.entries[i].detail = Some(msg);
                    }
                }
            }
        }
        persist(journal_dir, &journal)?;
        if res.halted {
            res.errors.push("Stopped: a file could not be restored after a failed write; nothing else was touched".into());
            break;
        }
    }
    Ok(res)
}

/// Earlier tag operations that Undo would accept for the selected files, newest first.
/// Per file only the newest Applied journal entry counts, and only while the file still holds
/// what that entry wrote: an older operation buried under a newer one is offered once the newer
/// one is undone. Unreadable journals are ignored.
pub fn undo_candidates<G>(selected: &[String], journal_dir: &Path, resolve: G) -> Vec<TagUndoCandidate>
where
    G: Fn(&str) -> Result<String, String>,
{
    // compare key of the library original -> the path as the user selected it
    let mut pending: BTreeMap<String, String> = BTreeMap::new();
    for p in selected {
        if let Ok(t) = resolve(p) {
            pending.entry(paths::compare_key(&t)).or_insert_with(|| p.clone());
        }
    }
    if pending.is_empty() {
        return Vec::new();
    }
    let Ok(dir) = fs::read_dir(journal_dir) else { return Vec::new() };
    let mut journals: Vec<TagJournal> = dir
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let op = name.strip_suffix(".json")?;
            load_journal(journal_dir, op).ok()
        })
        .collect();
    let stamp = |j: &TagJournal| chrono::DateTime::parse_from_rfc3339(&j.created_at).map(|d| d.timestamp_micros()).unwrap_or(0);
    journals.sort_by(|a, b| stamp(b).cmp(&stamp(a)).then_with(|| b.operation_id.cmp(&a.operation_id)));

    let mut out = Vec::new();
    for j in &journals {
        if pending.is_empty() {
            break;
        }
        let mut hits = Vec::new();
        for e in j.entries.iter().filter(|e| e.phase == TagEntryPhase::Applied) {
            let Some(selected_path) = pending.remove(&paths::compare_key(&e.path)) else { continue };
            let restorable = !e.after.is_empty()
                && e.after.keys().all(|k| e.before.contains_key(k))
                && read_current(&e.path).map(|cur| still_as_written(e, &cur)).unwrap_or(false);
            if restorable {
                hits.push(selected_path);
            }
        }
        if !hits.is_empty() {
            out.push(TagUndoCandidate {
                operation_id: j.operation_id.clone(),
                created_at: j.created_at.clone(),
                source: j.source.clone(),
                release_label: j.release_label.clone(),
                paths: hits,
                total_pending: j.entries.iter().filter(|e| e.phase == TagEntryPhase::Applied).count(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests;
