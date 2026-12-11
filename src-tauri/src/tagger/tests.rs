use super::matcher::{ReleaseDetail, ReleaseTrack};
use super::*;
use lofty::prelude::{Accessor, TagExt};

fn temp_dir(label: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("music_deck_tag_{label}_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&d).unwrap();
    d
}

/// Minimal FLAC: STREAMINFO (non-zero MD5) + Vorbis comment, followed by fake "audio frames".
fn write_flac(path: &Path, title: &str) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"fLaC");
    b.extend_from_slice(&[0x00, 0x00, 0x00, 34]); // STREAMINFO, not last
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&4096u16.to_be_bytes());
    si[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let packed: u64 = (44_100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 441_000u64;
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    si[18..34].copy_from_slice(&[0xab; 16]);
    b.extend_from_slice(&si);
    let vendor = b"test";
    let comment = format!("TITLE={title}");
    let mut vc = Vec::new();
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&1u32.to_le_bytes());
    vc.extend_from_slice(&(comment.len() as u32).to_le_bytes());
    vc.extend_from_slice(comment.as_bytes());
    b.push(0x84); // last block, type 4 (VORBIS_COMMENT)
    b.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
    b.extend_from_slice(&vc);
    let audio: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
    b.extend_from_slice(&[0xFF, 0xF8]); // frame sync
    b.extend_from_slice(&audio);
    fs::write(path, &b).unwrap();
    audio
}

fn flac_audio_tail(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    let pos = bytes.windows(2).rposition(|w| w == [0xFF, 0xF8]).unwrap();
    bytes[pos + 2..].to_vec()
}

/// Minimal MPEG-1 Layer III stream (5 silent 128 kbps frames) with an ID3v2 tag holding an
/// unrelated user frame that must survive tagging.
fn write_mp3(path: &Path) {
    let mut b = Vec::new();
    for _ in 0..5 {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
        b.extend_from_slice(&frame);
    }
    fs::write(path, &b).unwrap();
    let mut tag = Id3v2Tag::default();
    tag.set_title("Old Title".into());
    tag.insert_user_text("MY_FIELD".into(), "keep me".into());
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

fn release() -> ReleaseDetail {
    ReleaseDetail {
        source: "musicbrainz".into(),
        id: "11111111-2222-3333-4444-555555555555".into(),
        title: "New Album".into(),
        artist: "New Artist".into(),
        date: Some("2001-10-22".into()),
        label: Some("Warp".into()),
        catalog_no: Some("WARP1".into()),
        genre: Some("idm".into()),
        style: None,
        release_group_id: Some("rg".into()),
        disc_total: 1,
        tracks: vec![ReleaseTrack {
            disc: 1,
            position: 3,
            title: "New Title".into(),
            artist: None,
            length_ms: None,
            recording_id: Some("rec".into()),
        }],
    }
}

fn set(pairs: &[(TagField, &str)]) -> BTreeMap<TagField, String> {
    pairs.iter().map(|(k, v)| (*k, v.to_string())).collect()
}

#[test]
fn gate_allows_stable_ids_and_incoming_only() {
    let hit = |id: &str, cue: bool| CatalogHit { track_id: id.into(), is_cue_slice: cue };
    assert!(gate(&[hit("flac_ab", false)], false, true).is_ok());
    assert_eq!(gate(&[hit("b3_ff", false)], false, true).unwrap_err(), STEP2_REASON);
    assert!(gate(&[hit("flac_ab", false), hit("b3_ff", false)], false, true).is_err());
    assert!(gate(&[hit("flac_ab", true)], false, true).unwrap_err().contains("CUE"));
    assert!(gate(&[], true, false).is_ok(), "Incoming files are always taggable");
    assert!(gate(&[], false, true).unwrap_err().contains("catalog"));
    assert!(gate(&[], false, false).is_err());
}

#[test]
fn proposed_fields_and_diff_skip_matching_values() {
    let r = release();
    let p = proposed_fields(&r, 0);
    assert_eq!(p.get(&TagField::TrackNumber).map(String::as_str), Some("3"));
    assert_eq!(p.get(&TagField::TrackTotal).map(String::as_str), Some("1"));
    assert!(!p.contains_key(&TagField::DiscNumber), "single-disc releases leave disc tags alone");
    assert!(!p.contains_key(&TagField::DiscogsReleaseId));
    assert_eq!(p.get(&TagField::MusicbrainzRecordingId).map(String::as_str), Some("rec"));

    let mut cur = FieldMap::new();
    cur.insert(TagField::TrackNumber, Some("03/12".into()));
    cur.insert(TagField::Title, Some("Old".into()));
    let d = diff_fields(&cur, &p);
    assert!(d.iter().all(|c| c.field != TagField::TrackNumber), "03/12 equals 3");
    assert!(d.iter().any(|c| c.field == TagField::Title && c.current.as_deref() == Some("Old")));
}

#[test]
fn flac_write_reread_undo_round_trip_keeps_audio_and_stable_id() {
    let dir = temp_dir("flac");
    let jdir = dir.join("journals");
    let f = dir.join("a.flac");
    let audio = write_flac(&f, "Old Title");
    let id_before = crate::db::indexer::extract_flac_streaminfo(&f).unwrap().0;
    let p = f.to_string_lossy().to_string();

    let preview = build_preview(&[p.clone()], release(), |_| Ok(()));
    assert!(preview.files[0].taggable, "{:?}", preview.files[0].reason);
    assert!(preview.files[0].changes.iter().any(|c| c.field == TagField::Title));

    let op = uuid::Uuid::new_v4().to_string();
    let res = apply_tags(
        &[TagApplyFile {
            path: p.clone(),
            set: set(&[(TagField::Title, "New Title"), (TagField::Style, "IDM"), (TagField::TrackNumber, "3")]),
        }],
        &jdir,
        op.clone(),
        Some("musicbrainz".into()),
        None,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!((res.applied, res.failed, res.skipped), (1, 0, 0), "{:?}", res.errors);
    let cur = read_current(&p).unwrap();
    assert_eq!(cur[&TagField::Title].as_deref(), Some("New Title"));
    assert_eq!(cur[&TagField::Style].as_deref(), Some("IDM"));
    assert_eq!(flac_audio_tail(&f), audio, "audio frames untouched");
    assert_eq!(crate::db::indexer::extract_flac_streaminfo(&f).unwrap().0, id_before, "flac_ id stable");

    let j = load_journal(&jdir, &op).unwrap();
    assert_eq!(j.entries[0].phase, TagEntryPhase::Applied);
    assert_eq!(j.entries[0].before[&TagField::Title].as_deref(), Some("Old Title"));
    assert_eq!(j.entries[0].before[&TagField::Style], None);

    let undone = undo_tags(&op, &jdir).unwrap();
    assert_eq!(undone.applied, 1, "{:?}", undone.errors);
    let cur = read_current(&p).unwrap();
    assert_eq!(cur[&TagField::Title].as_deref(), Some("Old Title"));
    assert_eq!(cur[&TagField::Style], None, "fields absent before are removed again");
    assert_eq!(flac_audio_tail(&f), audio);
    // Second undo is a no-op.
    assert_eq!(undo_tags(&op, &jdir).unwrap().applied, 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn undo_leaves_files_edited_since_and_rejects_bad_op_ids() {
    let dir = temp_dir("undo_guard");
    let jdir = dir.join("journals");
    let f = dir.join("b.flac");
    write_flac(&f, "Before");
    let p = f.to_string_lossy().to_string();
    let op = uuid::Uuid::new_v4().to_string();
    apply_tags(
        &[TagApplyFile { path: p.clone(), set: set(&[(TagField::Title, "Ours")]) }],
        &jdir,
        op.clone(),
        None,
        None,
        |_| Ok(()),
    )
    .unwrap();
    // Someone retags in foobar2000 afterwards.
    let mut other = FieldMap::new();
    other.insert(TagField::Title, Some("Theirs".into()));
    write_and_verify(&p, &other, &dir.join("scratch.safety-copy")).unwrap();
    let undone = undo_tags(&op, &jdir).unwrap();
    assert_eq!((undone.applied, undone.skipped), (0, 1));
    assert_eq!(read_current(&p).unwrap()[&TagField::Title].as_deref(), Some("Theirs"));
    assert!(undo_tags("../../etc", &jdir).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apply_rechecks_gate_and_skips_refused_files() {
    let dir = temp_dir("gate_apply");
    let f = dir.join("c.flac");
    write_flac(&f, "Keep");
    let p = f.to_string_lossy().to_string();
    let res = apply_tags(
        &[TagApplyFile { path: p.clone(), set: set(&[(TagField::Title, "Nope")]) }],
        &dir.join("journals"),
        uuid::Uuid::new_v4().to_string(),
        None,
        None,
        |_| Err(STEP2_REASON.to_string()),
    )
    .unwrap();
    assert_eq!((res.applied, res.skipped), (0, 1));
    assert!(!res.undo_available);
    assert_eq!(read_current(&p).unwrap()[&TagField::Title].as_deref(), Some("Keep"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mp3_edit_preserves_unrelated_id3_frames() {
    let dir = temp_dir("mp3");
    let f = dir.join("d.mp3");
    write_mp3(&f);
    let p = f.to_string_lossy().to_string();
    let op = uuid::Uuid::new_v4().to_string();
    let res = apply_tags(
        &[TagApplyFile {
            path: p.clone(),
            set: set(&[(TagField::Title, "Fresh"), (TagField::Album, "LP"), (TagField::DiscogsReleaseId, "42")]),
        }],
        &dir.join("journals"),
        op.clone(),
        None,
        None,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(res.applied, 1, "{:?}", res.errors);
    let mut fh = File::open(&f).unwrap();
    let mp3 = MpegFile::read_from(&mut fh, ParseOptions::new()).unwrap();
    let tag = mp3.id3v2().unwrap();
    assert_eq!(tag.title().as_deref(), Some("Fresh"));
    assert_eq!(tag.get_user_text("MY_FIELD"), Some("keep me"), "unrelated frames survive");
    drop(fh);
    let j = load_journal(&dir.join("journals"), &op).unwrap();
    assert!(!j.entries[0].after.contains_key(&TagField::DiscogsReleaseId), "unsupported field not journaled");
    assert_eq!(undo_tags(&op, &dir.join("journals")).unwrap().applied, 1);
    assert_eq!(read_current(&p).unwrap()[&TagField::Title].as_deref(), Some("Old Title"));
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn tag_write_preserves_ntfs_hardlink_and_skips_busy_files() {
    let dir = temp_dir("hardlink");
    let raw = dir.join("Raw").join("song.flac");
    let canon = dir.join("Canonical").join("Artist - song.flac");
    fs::create_dir_all(raw.parent().unwrap()).unwrap();
    fs::create_dir_all(canon.parent().unwrap()).unwrap();
    write_flac(&raw, "Linked");
    fs::hard_link(&raw, &canon).unwrap();
    let rp = raw.to_string_lossy().to_string();
    let res = apply_tags(
        &[TagApplyFile { path: rp.clone(), set: set(&[(TagField::Title, "Through Link")]) }],
        &dir.join("journals"),
        uuid::Uuid::new_v4().to_string(),
        None,
        None,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(res.applied, 1, "{:?}", res.errors);
    let cp = canon.to_string_lossy().to_string();
    assert_eq!(
        read_current(&cp).unwrap()[&TagField::Title].as_deref(),
        Some("Through Link"),
        "the canonical hardlink must see the in-place edit (same file, not a replaced copy)"
    );
    assert_eq!(fs::read(&raw).unwrap(), fs::read(&canon).unwrap());

    // A file held open elsewhere (e.g. the audio engine) is skipped, not edited underneath it.
    let held = File::open(&raw).unwrap();
    let busy = apply_tags(
        &[TagApplyFile { path: rp.clone(), set: set(&[(TagField::Title, "Busy")]) }],
        &dir.join("journals"),
        uuid::Uuid::new_v4().to_string(),
        None,
        None,
        |_| Ok(()),
    )
    .unwrap();
    drop(held);
    assert_eq!((busy.applied, busy.skipped), (0, 1), "{:?}", busy.errors);
    assert_eq!(read_current(&rp).unwrap()[&TagField::Title].as_deref(), Some("Through Link"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn discogs_token_never_lands_in_config() {
    let cfg = serde_json::to_string(&crate::config::AppConfig::default()).unwrap().to_lowercase();
    assert!(!cfg.contains("discogs"), "token must live in the OS credential store only");
}
