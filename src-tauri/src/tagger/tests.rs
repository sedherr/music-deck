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

fn ok(p: &str) -> Result<String, String> {
    Ok(p.to_string())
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
    cur.insert(TagField::TrackNumber, Values::one("03/12"));
    cur.insert(TagField::Title, Values::one("Old"));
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

    let preview = build_preview(&[p.clone()], release(), |p| Ok(p.to_string()));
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
        |p| Ok(p.to_string()),
    )
    .unwrap();
    assert_eq!((res.applied, res.failed, res.skipped), (1, 0, 0), "{:?}", res.errors);
    let cur = read_current(&p).unwrap();
    assert_eq!(cur[&TagField::Title].display().as_deref(), Some("New Title"));
    assert_eq!(cur[&TagField::Style].display().as_deref(), Some("IDM"));
    assert_eq!(flac_audio_tail(&f), audio, "audio frames untouched");
    assert_eq!(crate::db::indexer::extract_flac_streaminfo(&f).unwrap().0, id_before, "flac_ id stable");

    let j = load_journal(&jdir, &op).unwrap();
    assert_eq!(j.entries[0].phase, TagEntryPhase::Applied);
    assert_eq!(j.entries[0].before[&TagField::Title].display().as_deref(), Some("Old Title"));
    assert_eq!(j.entries[0].before[&TagField::Style], Values::none());

    let undone = undo_tags(&op, &jdir, ok).unwrap();
    assert_eq!(undone.applied, 1, "{:?}", undone.errors);
    let cur = read_current(&p).unwrap();
    assert_eq!(cur[&TagField::Title].display().as_deref(), Some("Old Title"));
    assert_eq!(cur[&TagField::Style], Values::none(), "fields absent before are removed again");
    assert_eq!(flac_audio_tail(&f), audio);
    // Second undo is a no-op.
    assert_eq!(undo_tags(&op, &jdir, ok).unwrap().applied, 0);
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
        |p| Ok(p.to_string()),
    )
    .unwrap();
    // Someone retags in foobar2000 afterwards.
    let mut other = FieldMap::new();
    other.insert(TagField::Title, Values::one("Theirs"));
    write_and_verify(&p, &other, &dir.join("scratch.safety-copy")).unwrap();
    let undone = undo_tags(&op, &jdir, ok).unwrap();
    assert_eq!((undone.applied, undone.skipped), (0, 1));
    assert_eq!(read_current(&p).unwrap()[&TagField::Title].display().as_deref(), Some("Theirs"));
    assert!(undo_tags("../../etc", &jdir, ok).is_err());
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
    assert_eq!(read_current(&p).unwrap()[&TagField::Title].display().as_deref(), Some("Keep"));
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
        |p| Ok(p.to_string()),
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
    assert_eq!(undo_tags(&op, &dir.join("journals"), ok).unwrap().applied, 1);
    assert_eq!(read_current(&p).unwrap()[&TagField::Title].display().as_deref(), Some("Old Title"));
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
        |p| Ok(p.to_string()),
    )
    .unwrap();
    assert_eq!(res.applied, 1, "{:?}", res.errors);
    let cp = canon.to_string_lossy().to_string();
    assert_eq!(
        read_current(&cp).unwrap()[&TagField::Title].display().as_deref(),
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
        |p| Ok(p.to_string()),
    )
    .unwrap();
    drop(held);
    assert_eq!((busy.applied, busy.skipped), (0, 1), "{:?}", busy.errors);
    assert_eq!(read_current(&rp).unwrap()[&TagField::Title].display().as_deref(), Some("Through Link"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn discogs_token_never_lands_in_config() {
    let cfg = serde_json::to_string(&crate::config::AppConfig::default()).unwrap().to_lowercase();
    assert!(!cfg.contains("discogs"), "token must live in the OS credential store only");
}

// ------------------------------------------------------------------ v0.5.7 red-team regressions

fn title_of(p: &Path) -> Option<String> {
    read_current(&p.to_string_lossy()).unwrap()[&TagField::Title].display()
}

/// Gemini #1: one shared `<op>.safety-copy` meant a failed restore on file 1 left the only good
/// copy where file 2 (or Undo) truncated it. Each slot is now private, created with
/// `create_new`, proven before deletion, and a failed restore halts the batch.
#[test]
fn safety_copies_are_per_file_never_reused_and_a_failed_restore_halts_the_batch() {
    let dir = temp_dir("safety");
    let jdir = dir.join("journals");
    let a = dir.join("a_first.flac");
    let b = dir.join("b_second.flac");
    write_flac(&a, "A old");
    write_flac(&b, "B old");
    let a_bytes = fs::read(&a).unwrap();
    let b_bytes = fs::read(&b).unwrap();
    let op = uuid::Uuid::new_v4().to_string();

    faults::inject("a_first.flac", faults::Fault::FailVerify);
    faults::inject(&format!("{op}.apply-0."), faults::Fault::FailRestore);
    let res = apply_tags(
        &[
            TagApplyFile { path: a.to_string_lossy().into(), set: set(&[(TagField::Title, "A new")]) },
            TagApplyFile { path: b.to_string_lossy().into(), set: set(&[(TagField::Title, "B new")]) },
        ],
        &jdir,
        op.clone(),
        None,
        None,
        ok,
    )
    .unwrap();
    faults::clear();
    assert!(res.halted, "{:?}", res.errors);
    assert_eq!((res.applied, res.failed), (0, 1));
    assert!(res.errors.iter().any(|e| e.contains("RESTORE FAILED")));
    assert_eq!(fs::read(&b).unwrap(), b_bytes, "file 2 is never touched after a failed restore");
    // Same-size tags fit the metadata region, so only that region was copied aside and
    // written; the simulated restore failure damaged it, but the audio frames were never touched.
    let kept = fs::read(jdir.join(format!("{op}.apply-0.safety-copy"))).unwrap();
    assert!(!kept.is_empty() && kept.len() < a_bytes.len(), "header-only copy: {} bytes", kept.len());
    assert_eq!(kept[..], a_bytes[..kept.len()], "the only good copy of file 1's metadata survives intact");
    assert!(res.errors.iter().any(|e| e.contains("audio frames were not written")), "{:?}", res.errors);
    assert_eq!(fs::read(&a).unwrap()[kept.len()..], a_bytes[kept.len()..], "audio frames untouched");
    assert!(!jdir.join(format!("{op}.apply-1.safety-copy")).exists());
    let j = load_journal(&jdir, &op).unwrap();
    assert_eq!(j.entries.len(), 1);
    assert_eq!(j.entries[0].phase, TagEntryPhase::Failed);

    // A verify failure with a good restore: file restored byte-exactly, copy removed, batch goes on.
    fs::write(&a, &a_bytes).unwrap();
    let op2 = uuid::Uuid::new_v4().to_string();
    faults::inject("a_first.flac", faults::Fault::FailVerify);
    let res = apply_tags(
        &[
            TagApplyFile { path: a.to_string_lossy().into(), set: set(&[(TagField::Title, "A new")]) },
            TagApplyFile { path: b.to_string_lossy().into(), set: set(&[(TagField::Title, "B new")]) },
        ],
        &jdir,
        op2.clone(),
        None,
        None,
        ok,
    )
    .unwrap();
    faults::clear();
    assert!(!res.halted);
    assert_eq!((res.applied, res.failed), (1, 1), "{:?}", res.errors);
    assert_eq!(fs::read(&a).unwrap(), a_bytes, "restored byte-for-byte");
    assert!(!jdir.join(format!("{op2}.apply-0.safety-copy")).exists());
    assert_eq!(title_of(&b).as_deref(), Some("B new"));

    // A copy left by a crash in the Undo slot is never truncated or reused by Undo.
    let crash = jdir.join(format!("{op2}.undo-1.safety-copy"));
    fs::write(&crash, b"CRASH COPY: original bytes of an interrupted write").unwrap();
    let undone = undo_tags(&op2, &jdir, ok).unwrap();
    assert_eq!(undone.applied, 0, "{:?}", undone.errors);
    assert!(undone.errors.iter().any(|e| e.contains("earlier safety copy")), "{:?}", undone.errors);
    assert_eq!(fs::read(&crash).unwrap(), b"CRASH COPY: original bytes of an interrupted write");
    assert_eq!(title_of(&b).as_deref(), Some("B new"), "left as is");
    fs::remove_file(&crash).unwrap();
    assert_eq!(undo_tags(&op2, &jdir, ok).unwrap().applied, 1, "works once the old copy is dealt with");
    assert_eq!(fs::read(&b).unwrap(), b_bytes);
    let _ = fs::remove_dir_all(&dir);
}

/// A FLAC whose new tags outgrow its metadata region is rebuilt (audio streamed from the safety
/// copy), so the copy must be the whole file, and a failed restore keeps all of it.
#[test]
fn rebuilt_flac_keeps_a_whole_file_safety_copy() {
    let dir = temp_dir("safety_rebuild");
    let jdir = dir.join("journals");
    let a = dir.join("grow.flac");
    write_flac(&a, "A old");
    let a_bytes = fs::read(&a).unwrap();
    let long = "A much longer title that cannot fit in the old metadata region at all";
    let op = uuid::Uuid::new_v4().to_string();
    faults::inject("grow.flac", faults::Fault::FailVerify);
    faults::inject(&format!("{op}.apply-0."), faults::Fault::FailRestore);
    let res = apply_tags(
        &[TagApplyFile { path: a.to_string_lossy().into(), set: set(&[(TagField::Title, long)]) }],
        &jdir,
        op.clone(),
        None,
        None,
        ok,
    )
    .unwrap();
    faults::clear();
    assert!(res.halted, "{:?}", res.errors);
    assert!(res.errors.iter().any(|e| e.contains("original kept at")), "{:?}", res.errors);
    assert_eq!(fs::read(jdir.join(format!("{op}.apply-0.safety-copy"))).unwrap(), a_bytes);

    // Without faults the rebuild succeeds, the audio is unchanged and the copy is removed.
    fs::write(&a, &a_bytes).unwrap();
    let tail = flac_audio_tail(&a);
    fs::remove_file(jdir.join(format!("{op}.apply-0.safety-copy"))).unwrap();
    let op2 = uuid::Uuid::new_v4().to_string();
    let res = apply_tags(
        &[TagApplyFile { path: a.to_string_lossy().into(), set: set(&[(TagField::Title, long)]) }],
        &jdir,
        op2.clone(),
        None,
        None,
        ok,
    )
    .unwrap();
    assert_eq!(res.applied, 1, "{:?}", res.errors);
    assert_eq!(title_of(&a).as_deref(), Some(long));
    assert_eq!(flac_audio_tail(&a), tail);
    assert!(!jdir.join(format!("{op2}.apply-0.safety-copy")).exists());
    let _ = fs::remove_dir_all(&dir);
}

/// In-place FLAC writes copy only the metadata region aside; a verify failure restores it and
/// the file is byte-identical, and a later successful write leaves no copy behind.
#[test]
fn in_place_flac_uses_a_header_only_copy_and_restores_exactly() {
    let dir = temp_dir("safety_header");
    let jdir = dir.join("journals");
    let a = dir.join("same.flac");
    write_flac(&a, "A old");
    let a_bytes = fs::read(&a).unwrap();
    let op = uuid::Uuid::new_v4().to_string();
    faults::inject("same.flac", faults::Fault::FailVerify);
    let res = apply_tags(
        &[TagApplyFile { path: a.to_string_lossy().into(), set: set(&[(TagField::Title, "A new")]) }],
        &jdir,
        op,
        None,
        None,
        ok,
    )
    .unwrap();
    faults::clear();
    assert_eq!((res.applied, res.failed, res.halted), (0, 1, false), "{:?}", res.errors);
    assert!(res.errors.iter().any(|e| e.contains("original restored")), "{:?}", res.errors);
    assert_eq!(fs::read(&a).unwrap(), a_bytes, "restored byte-for-byte");

    let op2 = uuid::Uuid::new_v4().to_string();
    let res = apply_tags(
        &[TagApplyFile { path: a.to_string_lossy().into(), set: set(&[(TagField::Title, "A new")]) }],
        &jdir,
        op2.clone(),
        None,
        None,
        ok,
    )
    .unwrap();
    assert_eq!(res.applied, 1, "{:?}", res.errors);
    let after = fs::read(&a).unwrap();
    assert_eq!(after.len(), a_bytes.len(), "in place: same length");
    assert_eq!(title_of(&a).as_deref(), Some("A new"));
    assert!(!jdir.join(format!("{op2}.apply-0.safety-copy")).exists());
    assert_eq!(undo_tags(&op2, &jdir, ok).unwrap().applied, 1);
    assert_eq!(fs::read(&a).unwrap(), a_bytes, "undo restores the original bytes");
    let _ = fs::remove_dir_all(&dir);
}

/// Gemini #3/#4: in ExternalCore mode the Library hands us `D:\Music_Canonical` paths. They must
/// be written through the catalog's `raw_path` original (same inode), never directly; `b3_`
/// files stay refused by Apply **and** Undo (also with a tampered journal), even when an
/// Incoming root overlaps the library.
#[test]
fn canonical_paths_resolve_to_raw_originals_and_whole_file_ids_stay_refused() {
    use crate::db::catalog::{tagger_index_rows, Schema};
    use targets::TagTargets;
    let dir = temp_dir("ext_core");
    let raw = dir.join("Raw");
    let canon = dir.join("Canonical");
    fs::create_dir_all(raw.join("Artist")).unwrap();
    fs::create_dir_all(canon.join("Artist - Album")).unwrap();
    let raw_ok = raw.join("Artist").join("ok.flac");
    let raw_mp3 = raw.join("Artist").join("lossy.mp3");
    let raw_cue = raw.join("Artist").join("image.flac");
    let raw_new = raw.join("Artist").join("new.flac");
    let can_ok = canon.join("Artist - Album").join("01 ok.flac");
    let can_mp3 = canon.join("Artist - Album").join("02 lossy.mp3");
    let can_stray = canon.join("Artist - Album").join("99 stray.flac");
    write_flac(&raw_ok, "Old Title");
    write_mp3(&raw_mp3);
    write_flac(&raw_cue, "Image");
    write_flac(&raw_new, "Fresh download");
    write_flac(&can_stray, "Stray");
    fs::hard_link(&raw_ok, &can_ok).unwrap();
    fs::hard_link(&raw_mp3, &can_mp3).unwrap();
    let s = |p: &Path| p.to_string_lossy().to_string();

    // Seed a catalog the way music-core lays it out and read it back through the real query.
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE tracks (track_id TEXT PRIMARY KEY, raw_path TEXT, canonical_path TEXT, is_cue_slice INTEGER);",
    )
    .unwrap();
    for (id, r, c, cue) in [
        ("flac_ab", s(&raw_ok), s(&can_ok), 0),
        ("b3_ff", s(&raw_mp3), s(&can_mp3), 0),
        ("flac_cd_cue_01", s(&raw_cue), s(&raw_cue), 1),
        ("flac_cd_cue_02", s(&raw_cue), s(&raw_cue), 1),
    ] {
        conn.execute("INSERT INTO tracks VALUES (?1, ?2, ?3, ?4)", rusqlite::params![id, r, c, cue]).unwrap();
    }
    let schema = Schema::load(&conn).unwrap();
    let rows = tagger_index_rows(&conn, &schema).unwrap();
    assert_eq!(rows.len(), 4);
    let targets = TagTargets::new(rows.clone(), vec![s(&dir)], vec![s(&raw)], vec![s(&canon)]);
    let resolve = |p: &str| targets.resolve(p);

    let to_raw = resolve(&s(&can_ok)).unwrap();
    assert_eq!(paths::compare_key(&to_raw), paths::compare_key(&s(&raw_ok)), "canonical → raw original");
    assert_eq!(paths::compare_key(&resolve(&s(&raw_ok)).unwrap()), paths::compare_key(&s(&raw_ok)));
    assert!(resolve(&s(&can_stray)).unwrap_err().contains("canonical"), "no direct canonical writes");
    assert!(resolve(&s(&raw_new)).unwrap_err().contains("catalog"), "library before overlapping Incoming");
    assert_eq!(resolve(&s(&raw_mp3)).unwrap_err(), STEP2_REASON);
    assert_eq!(resolve(&s(&can_mp3)).unwrap_err(), STEP2_REASON);
    assert!(resolve(&s(&raw_cue)).unwrap_err().contains("CUE"));
    let incoming_file = dir.join("download.flac");
    write_flac(&incoming_file, "Incoming");
    assert!(resolve(&s(&incoming_file)).is_ok(), "uncatalogued Incoming files outside the library stay taggable");

    // A tampered catalog cannot redirect writes outside the library roots.
    let outside = dir.join("outside.flac");
    write_flac(&outside, "Outside");
    let evil = TagTargets::new(
        vec![crate::db::catalog::TaggerPathRow {
            track_id: "flac_ee".into(),
            is_cue_slice: false,
            raw_path: s(&outside),
            canonical_path: s(&can_stray),
        }],
        vec![],
        vec![s(&raw)],
        vec![s(&canon)],
    );
    assert!(evil.resolve(&s(&can_stray)).unwrap_err().contains("outside your library"));

    // Apply through the canonical path: the original changes, the hardlink sees it.
    let jdir = dir.join("journals");
    let op = uuid::Uuid::new_v4().to_string();
    let mp3_bytes = fs::read(&raw_mp3).unwrap();
    let res = apply_tags(
        &[
            TagApplyFile { path: s(&can_ok), set: set(&[(TagField::Title, "Through Raw")]) },
            TagApplyFile { path: s(&raw_mp3), set: set(&[(TagField::Title, "Nope")]) },
            TagApplyFile { path: s(&can_mp3), set: set(&[(TagField::Title, "Nope")]) },
            TagApplyFile { path: s(&can_stray), set: set(&[(TagField::Title, "Nope")]) },
        ],
        &jdir,
        op.clone(),
        None,
        None,
        resolve,
    )
    .unwrap();
    assert_eq!((res.applied, res.skipped), (1, 3), "{:?}", res.errors);
    assert_eq!(title_of(&raw_ok).as_deref(), Some("Through Raw"));
    assert_eq!(title_of(&can_ok).as_deref(), Some("Through Raw"), "same inode: hardlink preserved");
    assert_eq!(fs::read(&raw_ok).unwrap(), fs::read(&can_ok).unwrap());
    assert_eq!(fs::read(&raw_mp3).unwrap(), mp3_bytes);
    assert_eq!(title_of(&can_stray).as_deref(), Some("Stray"));
    let j = load_journal(&jdir, &op).unwrap();
    assert_eq!(paths::compare_key(&j.entries[0].path), paths::compare_key(&s(&raw_ok)), "journal names the original");
    let changed: Vec<String> = res.changed_paths.iter().map(|p| paths::compare_key(p)).collect();
    assert!(changed.contains(&paths::compare_key(&s(&raw_ok))), "changed_paths has the written original");
    assert!(
        changed.contains(&paths::compare_key(&s(&can_ok))),
        "changed_paths also has the caller's (canonical) path, so a partial batch still updates the UI"
    );

    // Undo with tampered journals naming the b3_ file: refused either way.
    for (after, before) in [
        (FieldMap::new(), FieldMap::new()),
        (
            [(TagField::Title, Values::one("Old Title"))].into_iter().collect::<FieldMap>(),
            [(TagField::Title, Values::one("Hijacked"))].into_iter().collect::<FieldMap>(),
        ),
    ] {
        let bad_op = uuid::Uuid::new_v4().to_string();
        let journal = TagJournal {
            version: 2,
            operation_id: bad_op.clone(),
            created_at: String::new(),
            source: None,
            release_id: None,
            release_label: None,
            entries: vec![TagJournalEntry { path: s(&raw_mp3), before, after, phase: TagEntryPhase::Applied, detail: None }],
        };
        persist(&jdir, &journal).unwrap();
        let u = undo_tags(&bad_op, &jdir, resolve).unwrap();
        assert_eq!((u.applied, u.skipped), (0, 1), "{:?}", u.errors);
        assert_eq!(fs::read(&raw_mp3).unwrap(), mp3_bytes, "b3_ file untouched by Undo");
    }
    // A journal entry naming the canonical path (not an original) is refused too.
    let mut tampered = load_journal(&jdir, &op).unwrap();
    tampered.entries[0].path = s(&can_ok);
    tampered.operation_id = uuid::Uuid::new_v4().to_string();
    persist(&jdir, &tampered).unwrap();
    assert_eq!(undo_tags(&tampered.operation_id, &jdir, resolve).unwrap().applied, 0);

    // The real Undo (scoped by the canonical name, as the UI does) works and goes through the original.
    let u = undo_tags_scoped(&op, &jdir, Some(&[s(&can_ok)]), resolve).unwrap();
    assert_eq!(u.applied, 1, "{:?}", u.errors);
    assert_eq!(title_of(&can_ok).as_deref(), Some("Old Title"));
    let changed: Vec<String> = u.changed_paths.iter().map(|p| paths::compare_key(p)).collect();
    assert!(changed.contains(&paths::compare_key(&s(&raw_ok))) && changed.contains(&paths::compare_key(&s(&can_ok))));

    // The engine's current file is refused under any of its names.
    let busy = TagTargets::new(rows, vec![], vec![s(&raw)], vec![s(&canon)]);
    let playing = busy.paths_for_track_id("flac_ab");
    let busy = busy.with_busy(playing);
    assert!(busy.resolve(&s(&can_ok)).unwrap_err().contains("Playing"));
    assert!(busy.resolve(&s(&raw_ok)).unwrap_err().contains("Playing"));
    let _ = fs::remove_dir_all(&dir);
}

/// Gemini #2: multi-valued fields were journaled as their first value and lost on Undo.
#[test]
fn multi_valued_fields_are_journaled_whole_and_restored_by_undo() {
    let dir = temp_dir("multi");
    let jdir = dir.join("journals");
    let f = dir.join("m.flac");
    write_flac(&f, "T");
    let p = f.to_string_lossy().to_string();
    let mut two = FieldMap::new();
    two.insert(TagField::Genre, Values(vec!["Ambient".into(), "IDM".into()]));
    write_and_verify(&p, &two, &dir.join("seed.safety-copy")).unwrap();
    assert_eq!(read_current(&p).unwrap()[&TagField::Genre].0, vec!["Ambient", "IDM"]);

    let op = uuid::Uuid::new_v4().to_string();
    let res = apply_tags(&[TagApplyFile { path: p.clone(), set: set(&[(TagField::Genre, "Techno")]) }], &jdir, op.clone(), None, None, ok).unwrap();
    assert_eq!(res.applied, 1, "{:?}", res.errors);
    let raw = fs::read_to_string(jdir.join(format!("{op}.json"))).unwrap();
    assert!(raw.contains(r#""genre": ["#), "multi-value journaled as an array: {raw}");
    assert_eq!(undo_tags(&op, &jdir, ok).unwrap().applied, 1);
    assert_eq!(read_current(&p).unwrap()[&TagField::Genre].0, vec!["Ambient", "IDM"], "both values back");

    // MP3: ID3v2.4 multi-value text frames survive the same round trip.
    let m = dir.join("m.mp3");
    write_mp3(&m);
    let mp = m.to_string_lossy().to_string();
    write_and_verify(&mp, &two, &dir.join("seed2.safety-copy")).unwrap();
    let op = uuid::Uuid::new_v4().to_string();
    apply_tags(&[TagApplyFile { path: mp.clone(), set: set(&[(TagField::Genre, "Techno")]) }], &jdir, op.clone(), None, None, ok).unwrap();
    assert_eq!(undo_tags(&op, &jdir, ok).unwrap().applied, 1);
    assert_eq!(read_current(&mp).unwrap()[&TagField::Genre].0, vec!["Ambient", "IDM"]);

    // v0.5.7 journals (single string / null values) still load.
    let legacy: TagJournalEntry = serde_json::from_str(
        r#"{"path":"x","before":{"title":"Old","genre":null},"after":{"title":"New"},"phase":"applied","detail":null}"#,
    )
    .unwrap();
    assert_eq!(legacy.before[&TagField::Title], Values::one("Old"));
    assert_eq!(legacy.before[&TagField::Genre], Values::none());
    let _ = fs::remove_dir_all(&dir);
}

/// Gemini #7: the MP3 audio hash ran to EOF, so trailing ID3v1/APE tags counted as audio, and a
/// corrupt ID3v2 size pointing past EOF hashed nothing (vacuous check).
#[test]
fn mp3_audio_range_excludes_trailing_tags_and_rejects_bogus_sizes() {
    let dir = temp_dir("mp3range");
    let f = dir.join("v1.mp3");
    write_mp3(&f);
    let mut bytes = fs::read(&f).unwrap();
    let audio_end = bytes.len() as u64;
    let mut v1 = vec![0u8; 128];
    v1[..3].copy_from_slice(b"TAG");
    v1[3..8].copy_from_slice(b"Title");
    bytes.extend_from_slice(&v1);
    fs::write(&f, &bytes).unwrap();
    let mut fh = File::open(&f).unwrap();
    let (start, end) = mpeg_audio_range(&mut fh).unwrap();
    assert_eq!(end, audio_end, "ID3v1 trailer excluded");
    assert!(start > 10 && start < end);
    drop(fh);
    let mut ch = FieldMap::new();
    ch.insert(TagField::Title, Values::one("New"));
    write_and_verify(&f.to_string_lossy(), &ch, &dir.join("v1.safety-copy")).unwrap();

    let bad = dir.join("bad.mp3");
    let mut b = b"ID3\x04\x00\x00\x7f\x7f\x7f\x7f".to_vec();
    b.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x64, 0, 0, 0, 0]);
    fs::write(&bad, &b).unwrap();
    assert!(mpeg_audio_range(&mut File::open(&bad).unwrap()).is_err());
    let _ = fs::remove_dir_all(&dir);
}

fn tag_one(jdir: &Path, paths: &[&str], title: &str, label: &str) -> String {
    let op = uuid::Uuid::new_v4().to_string();
    let files: Vec<TagApplyFile> =
        paths.iter().map(|p| TagApplyFile { path: p.to_string(), set: set(&[(TagField::Title, title)]) }).collect();
    let meta = JournalMeta { source: Some("musicbrainz".into()), release_id: None, release_label: Some(label.into()) };
    let res = apply_tags_with(&files, jdir, op.clone(), meta, ok).unwrap();
    assert_eq!(res.applied, paths.len(), "{:?}", res.errors);
    op
}

#[test]
fn undo_candidates_offer_only_the_newest_restorable_operation_per_file() {
    let dir = temp_dir("undo_cands");
    let jdir = dir.join("journals");
    let (fa, fb) = (dir.join("a.flac"), dir.join("b.flac"));
    write_flac(&fa, "A0");
    write_flac(&fb, "B0");
    let (a, b) = (fa.to_string_lossy().to_string(), fb.to_string_lossy().to_string());

    assert!(undo_candidates(&[a.clone()], &jdir, ok).is_empty(), "no journals yet");
    let op1 = tag_one(&jdir, &[&a, &b], "One", "Artist – First");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let op2 = tag_one(&jdir, &[&a], "Two", "Artist – Second");

    let c = undo_candidates(&[a.clone(), b.clone()], &jdir, ok);
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!((c[0].operation_id.as_str(), c[0].paths.clone()), (op2.as_str(), vec![a.clone()]), "a: newest op only");
    assert_eq!(c[0].release_label.as_deref(), Some("Artist – Second"));
    assert_eq!((c[1].operation_id.as_str(), c[1].paths.clone(), c[1].total_pending), (op1.as_str(), vec![b.clone()], 2));

    // Undo op2 on a: op1 becomes offerable for a again.
    assert_eq!(undo_tags_scoped(&op2, &jdir, Some(&[a.clone()]), ok).unwrap().applied, 1);
    assert_eq!(read_current(&a).unwrap()[&TagField::Title].display().as_deref(), Some("One"));
    let c = undo_candidates(&[a.clone()], &jdir, ok);
    assert_eq!((c.len(), c[0].operation_id.as_str()), (1, op1.as_str()));

    // Edited elsewhere since: nothing is offered for that file.
    let mut other = FieldMap::new();
    other.insert(TagField::Title, Values::one("Theirs"));
    write_and_verify(&b, &other, &dir.join("scratch.safety-copy")).unwrap();
    let c = undo_candidates(&[b.clone()], &jdir, ok);
    assert!(c.is_empty(), "{c:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn scoped_undo_leaves_unselected_files_applied_and_undoable() {
    let dir = temp_dir("undo_scoped");
    let jdir = dir.join("journals");
    let (fa, fb) = (dir.join("a.flac"), dir.join("b.flac"));
    write_flac(&fa, "A0");
    write_flac(&fb, "B0");
    let (a, b) = (fa.to_string_lossy().to_string(), fb.to_string_lossy().to_string());
    let op = tag_one(&jdir, &[&a, &b], "New", "X – Y");

    let u = undo_tags_scoped(&op, &jdir, Some(&[b.clone()]), ok).unwrap();
    assert_eq!(u.applied, 1, "{:?}", u.errors);
    assert_eq!(read_current(&a).unwrap()[&TagField::Title].display().as_deref(), Some("New"));
    assert_eq!(read_current(&b).unwrap()[&TagField::Title].display().as_deref(), Some("B0"));
    let j = load_journal(&jdir, &op).unwrap();
    let phase = |p: &str| j.entries.iter().find(|e| e.path == p).unwrap().phase;
    assert_eq!((phase(&a), phase(&b)), (TagEntryPhase::Applied, TagEntryPhase::Undone));

    // An empty scope touches nothing; the remaining file is still undoable later.
    assert_eq!(undo_tags_scoped(&op, &jdir, Some(&[]), ok).unwrap().applied, 0);
    let c = undo_candidates(&[a.clone(), b.clone()], &jdir, ok);
    assert_eq!((c.len(), c[0].paths.clone(), c[0].total_pending), (1, vec![a.clone()], 1));
    assert_eq!(undo_tags(&op, &jdir, ok).unwrap().applied, 1);
    assert_eq!(read_current(&a).unwrap()[&TagField::Title].display().as_deref(), Some("A0"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn undo_candidates_map_canonical_paths_to_the_journaled_original_and_load_old_journals() {
    let dir = temp_dir("undo_canon");
    let jdir = dir.join("journals");
    let fa = dir.join("orig.flac");
    write_flac(&fa, "A0");
    let raw = fa.to_string_lossy().to_string();
    let canon = dir.join("canonical").join("view.flac").to_string_lossy().to_string();
    let resolve = |p: &str| -> Result<String, String> { Ok(if p == canon { raw.clone() } else { p.to_string() }) };
    let op = tag_one(&jdir, &[&raw], "New", "X – Y");

    let c = undo_candidates(&[canon.clone()], &jdir, resolve);
    assert_eq!((c.len(), c[0].paths.clone()), (1, vec![canon.clone()]), "returned as selected");
    let u = undo_tags_scoped(&op, &jdir, Some(&[canon.clone()]), resolve).unwrap();
    assert_eq!(u.applied, 1, "{:?}", u.errors);
    // A file the gate refuses (e.g. playing now) is neither offered nor undone.
    let refuse = |_: &str| -> Result<String, String> { Err("playing".into()) };
    assert!(undo_candidates(&[raw.clone()], &jdir, refuse).is_empty());

    // Journals written before release_label existed still load.
    let path = jdir.join(format!("{op}.json"));
    let mut v: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("release_label");
    fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    assert!(load_journal(&jdir, &op).unwrap().release_label.is_none());
    fs::write(jdir.join("garbage.json"), b"not json").unwrap();
    assert!(undo_candidates(&[raw.clone()], &jdir, ok).is_empty(), "already undone; garbage ignored");
    let _ = fs::remove_dir_all(&dir);
}

/// The in-place audio check covers the bytes an overrunning metadata write would hit first
/// (right after the region), the end of the file, and the file length.
#[test]
fn in_place_audio_check_catches_boundary_damage_and_length_changes() {
    use std::io::Write;
    let dir = temp_dir("boundary");
    let a = dir.join("long.flac");
    write_flac(&a, "A old");
    let mut f = fs::OpenOptions::new().append(true).open(&a).unwrap();
    f.write_all(&vec![0x5Au8; 3 << 20]).unwrap();
    drop(f);
    let ao = { let mut f = File::open(&a).unwrap(); flac_meta::read_meta(&mut f).unwrap().audio_offset as usize };
    let check = |p: &Path| audio_check(&mut File::open(p).unwrap(), Fmt::Flac, true).unwrap();
    let base = check(&a);
    let orig = fs::read(&a).unwrap();
    for (what, at) in [("first audio byte", ao), ("last byte", orig.len() - 1)] {
        let mut b = orig.clone();
        b[at] ^= 0xFF;
        fs::write(&a, &b).unwrap();
        assert_ne!(check(&a), base, "{what} change must be caught");
    }
    let mut longer = orig.clone();
    longer.push(0);
    fs::write(&a, &longer).unwrap();
    assert_ne!(check(&a), base, "length change must be caught");
    fs::write(&a, &orig).unwrap();
    assert_eq!(check(&a), base);
    let _ = fs::remove_dir_all(&dir);
}
