//! Minimal, strict FLAC metadata editor for Vorbis comments (replaces lofty's FLAC writer, which
//! in 0.21.1 mis-places the "last block" flag and can write a stray byte into audio frames).
//!
//! * Every non-comment metadata block (STREAMINFO, SEEKTABLE, PICTURE, CUESHEET, APPLICATION…) is
//!   kept byte-for-byte and in order; only the VORBIS_COMMENT block is rebuilt, preserving the
//!   vendor string and every comment we do not touch (order and key case included).
//! * When the new metadata fits into the old metadata region (absorbing PADDING), only the
//!   metadata region is rewritten in place: audio frames are never moved or touched.
//! * Otherwise the caller rebuilds the file from its safety copy: new metadata + 8 KiB padding,
//!   then the original audio frames streamed unchanged.
//! * Writes always go through the caller's open handle, so NTFS hardlinks are preserved.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

const BLOCK_STREAMINFO: u8 = 0;
const BLOCK_PADDING: u8 = 1;
const BLOCK_VORBIS_COMMENT: u8 = 4;
const MAX_BLOCK_LEN: usize = 0x00FF_FFFF;
const GROW_PADDING: usize = 8192;

#[derive(Debug, Clone)]
struct RawBlock {
    ty: u8,
    data: Vec<u8>,
}

/// Parsed FLAC metadata: blocks (without PADDING) and where the audio frames start.
#[derive(Debug, Clone)]
pub struct FlacMeta {
    blocks: Vec<RawBlock>,
    pub audio_offset: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct VorbisBlock {
    pub vendor: Vec<u8>,
    /// Raw `KEY=value` entries in file order (bytes kept verbatim).
    pub entries: Vec<Vec<u8>>,
}

impl VorbisBlock {
    fn parse(data: &[u8]) -> Result<Self, String> {
        let mut p = 0usize;
        let mut take = |n: usize| -> Result<&[u8], String> {
            let end = p.checked_add(n).ok_or("VORBIS_COMMENT length overflows")?;
            let s = data.get(p..end).ok_or("VORBIS_COMMENT block is truncated")?;
            p += n;
            Ok(s)
        };
        let vlen = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
        let vendor = take(vlen)?.to_vec();
        let count = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
        let mut entries = Vec::with_capacity(count.min(4096));
        for _ in 0..count {
            let len = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
            entries.push(take(len)?.to_vec());
        }
        Ok(Self { vendor, entries })
    }

    fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(self.vendor.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.vendor);
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for e in &self.entries {
            out.extend_from_slice(&(e.len() as u32).to_le_bytes());
            out.extend_from_slice(e);
        }
        out
    }

    fn key_of(entry: &[u8]) -> Option<&[u8]> {
        entry.iter().position(|b| *b == b'=').map(|i| &entry[..i])
    }

    /// First value for `key` (case-insensitive), lossy UTF-8.
    #[cfg(test)]
    pub fn get(&self, key: &str) -> Option<String> {
        self.entries.iter().find_map(|e| {
            let k = Self::key_of(e)?;
            k.eq_ignore_ascii_case(key.as_bytes())
                .then(|| String::from_utf8_lossy(&e[k.len() + 1..]).into_owned())
        })
    }

    /// Every value for `key` (case-insensitive) in file order. `strict`: a value that is not
    /// valid UTF-8 is an error (it could not be journaled and restored byte-exactly); otherwise
    /// it is decoded lossily for display.
    pub fn get_all(&self, key: &str, strict: bool) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        for e in &self.entries {
            let Some(k) = Self::key_of(e) else { continue };
            if !k.eq_ignore_ascii_case(key.as_bytes()) {
                continue;
            }
            let raw = &e[k.len() + 1..];
            match std::str::from_utf8(raw) {
                Ok(v) => out.push(v.to_string()),
                Err(_) if strict => {
                    return Err(format!("{key} holds a value that is not UTF-8: left unchanged"))
                }
                Err(_) => out.push(String::from_utf8_lossy(raw).into_owned()),
            }
        }
        Ok(out)
    }

    /// Replaces every `key` entry with `values` (in order) at the position of the first one,
    /// else appends. Entries for other keys are untouched byte-for-byte.
    pub fn set_all(&mut self, key: &str, values: &[String]) {
        let first = self.entries.iter().position(|e| {
            Self::key_of(e).is_some_and(|k| k.eq_ignore_ascii_case(key.as_bytes()))
        });
        self.entries
            .retain(|e| !Self::key_of(e).is_some_and(|k| k.eq_ignore_ascii_case(key.as_bytes())));
        let at = first.unwrap_or(self.entries.len()).min(self.entries.len());
        for (j, v) in values.iter().enumerate() {
            self.entries.insert(at + j, format!("{key}={v}").into_bytes());
        }
    }

    /// Removes every `key` entry; inserts `value` (if any) where the first one was, else appends.
    #[cfg(test)]
    pub fn set(&mut self, key: &str, value: Option<&str>) {
        let first = self.entries.iter().position(|e| {
            Self::key_of(e).is_some_and(|k| k.eq_ignore_ascii_case(key.as_bytes()))
        });
        self.entries
            .retain(|e| !Self::key_of(e).is_some_and(|k| k.eq_ignore_ascii_case(key.as_bytes())));
        if let Some(v) = value {
            let entry = format!("{key}={v}").into_bytes();
            match first {
                Some(i) if i <= self.entries.len() => self.entries.insert(i, entry),
                _ => self.entries.push(entry),
            }
        }
    }
}

/// Reads and validates the metadata section.
pub fn read_meta(file: &mut File) -> Result<FlacMeta, String> {
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).map_err(|_| "not a FLAC file")?;
    if &magic != b"fLaC" {
        return Err("not a native FLAC stream (ID3-prefixed or Ogg FLAC is not supported)".into());
    }
    let file_len = file.metadata().map_err(|e| e.to_string())?.len();
    let mut blocks = Vec::new();
    let mut pos = 4u64;
    loop {
        let mut hdr = [0u8; 4];
        file.read_exact(&mut hdr).map_err(|_| "FLAC metadata is truncated")?;
        let last = hdr[0] & 0x80 != 0;
        let ty = hdr[0] & 0x7F;
        let len = u32::from_be_bytes([0, hdr[1], hdr[2], hdr[3]]) as usize;
        pos += 4 + len as u64;
        if pos > file_len {
            return Err("FLAC metadata block runs past end of file".into());
        }
        if ty == 127 {
            return Err("invalid FLAC metadata block type".into());
        }
        if blocks.is_empty() && ty != BLOCK_STREAMINFO {
            return Err("FLAC stream does not start with STREAMINFO".into());
        }
        if ty == BLOCK_PADDING {
            file.seek(SeekFrom::Current(len as i64)).map_err(|e| e.to_string())?;
        } else {
            let mut data = vec![0u8; len];
            file.read_exact(&mut data).map_err(|_| "FLAC metadata is truncated")?;
            blocks.push(RawBlock { ty, data });
        }
        if last {
            break;
        }
    }
    if blocks.iter().filter(|b| b.ty == BLOCK_VORBIS_COMMENT).count() > 1 {
        return Err("FLAC has more than one VORBIS_COMMENT block (left unchanged)".into());
    }
    Ok(FlacMeta { blocks, audio_offset: pos })
}

impl FlacMeta {
    pub fn comments(&self) -> Result<VorbisBlock, String> {
        match self.blocks.iter().find(|b| b.ty == BLOCK_VORBIS_COMMENT) {
            Some(b) => VorbisBlock::parse(&b.data),
            None => Ok(VorbisBlock { vendor: b"music-deck".to_vec(), entries: Vec::new() }),
        }
    }

    fn with_comments(&self, vc: &VorbisBlock) -> Result<Vec<RawBlock>, String> {
        let data = vc.serialize();
        if data.len() > MAX_BLOCK_LEN {
            return Err("tags too large for a FLAC metadata block".into());
        }
        let mut blocks = self.blocks.clone();
        match blocks.iter_mut().find(|b| b.ty == BLOCK_VORBIS_COMMENT) {
            Some(b) => b.data = data,
            None => blocks.insert(1, RawBlock { ty: BLOCK_VORBIS_COMMENT, data }),
        }
        Ok(blocks)
    }
}

/// Serializes `fLaC` + blocks + a final PADDING of `padding` bytes so the metadata region is
/// exactly `4 + Σ(4 + len) + 4 + padding` bytes. The last block carries the "last" flag.
fn serialize(blocks: &[RawBlock], padding: Option<usize>) -> Vec<u8> {
    let mut out = b"fLaC".to_vec();
    let n = blocks.len();
    for (i, b) in blocks.iter().enumerate() {
        let last = padding.is_none() && i + 1 == n;
        out.push(if last { 0x80 | b.ty } else { b.ty });
        out.extend_from_slice(&(b.data.len() as u32).to_be_bytes()[1..]);
        out.extend_from_slice(&b.data);
    }
    if let Some(p) = padding {
        out.push(0x80 | BLOCK_PADDING);
        out.extend_from_slice(&(p as u32).to_be_bytes()[1..]);
        out.resize(out.len() + p, 0);
    }
    out
}

/// Result of [`plan_write`]: either an in-place metadata rewrite, or a full rebuild.
pub enum FlacWritePlan {
    /// Same length as the old metadata region; audio offset unchanged.
    InPlace(Vec<u8>),
    /// New metadata region (with growth padding); audio must be streamed after it.
    Rebuild(Vec<u8>),
}

pub fn plan_write(meta: &FlacMeta, vc: &VorbisBlock) -> Result<FlacWritePlan, String> {
    let blocks = meta.with_comments(vc)?;
    let bare = serialize(&blocks, None).len() as u64;
    let region = meta.audio_offset;
    if bare == region {
        return Ok(FlacWritePlan::InPlace(serialize(&blocks, None)));
    }
    if bare + 4 <= region && (region - bare - 4) as usize <= MAX_BLOCK_LEN {
        let out = serialize(&blocks, Some((region - bare - 4) as usize));
        debug_assert_eq!(out.len() as u64, region);
        return Ok(FlacWritePlan::InPlace(out));
    }
    Ok(FlacWritePlan::Rebuild(serialize(&blocks, Some(GROW_PADDING))))
}

/// Applies a plan through `file`. `audio_source` must yield the original bytes (the safety
/// copy) for the rebuild case; `old_audio_offset` is where audio starts in it.
pub fn execute_plan(
    file: &mut File,
    plan: FlacWritePlan,
    audio_source: &mut File,
    old_audio_offset: u64,
) -> Result<(), String> {
    match plan {
        FlacWritePlan::InPlace(bytes) => {
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            file.write_all(&bytes).map_err(|e| format!("write metadata: {e}"))?;
        }
        FlacWritePlan::Rebuild(bytes) => {
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            file.set_len(0).map_err(|e| e.to_string())?;
            file.write_all(&bytes).map_err(|e| format!("write metadata: {e}"))?;
            audio_source.seek(SeekFrom::Start(old_audio_offset)).map_err(|e| e.to_string())?;
            std::io::copy(audio_source, file).map_err(|e| format!("copy audio frames: {e}"))?;
        }
    }
    file.flush().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flac_bytes(comment_last: bool, padding: Option<usize>) -> Vec<u8> {
        let mut si = vec![0u8; 34];
        si[18..34].copy_from_slice(&[0xab; 16]);
        let vc = VorbisBlock { vendor: b"ref".to_vec(), entries: vec![b"TITLE=x".to_vec(), b"Custom=keep".to_vec()] };
        let mut blocks = vec![RawBlock { ty: 0, data: si }, RawBlock { ty: 4, data: vc.serialize() }];
        if !comment_last {
            blocks.push(RawBlock { ty: 6, data: vec![7u8; 300] }); // PICTURE-like block after comments
        }
        let mut out = serialize(&blocks, padding);
        out.extend_from_slice(&[0xFF, 0xF8, 1, 2, 3, 4, 5]);
        out
    }

    fn roundtrip(bytes: Vec<u8>, title: &str) -> (Vec<u8>, bool) {
        let dir = std::env::temp_dir().join(format!("music_deck_flacmeta_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.flac");
        let backup = dir.join("t.bak");
        std::fs::write(&p, &bytes).unwrap();
        std::fs::write(&backup, &bytes).unwrap();
        let mut f = std::fs::OpenOptions::new().read(true).write(true).open(&p).unwrap();
        let meta = read_meta(&mut f).unwrap();
        let mut vc = meta.comments().unwrap();
        vc.set("TITLE", Some(title));
        let plan = plan_write(&meta, &vc).unwrap();
        let in_place = matches!(plan, FlacWritePlan::InPlace(_));
        let mut src = File::open(&backup).unwrap();
        execute_plan(&mut f, plan, &mut src, meta.audio_offset).unwrap();
        drop(f);
        let out = std::fs::read(&p).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        (out, in_place)
    }

    fn check(out: &[u8], title: &str) {
        let dir = std::env::temp_dir().join(format!("music_deck_flacchk_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("c.flac");
        std::fs::write(&p, out).unwrap();
        let mut f = File::open(&p).unwrap();
        let meta = read_meta(&mut f).unwrap();
        let vc = meta.comments().unwrap();
        assert_eq!(vc.get("title").as_deref(), Some(title));
        assert_eq!(vc.get("CUSTOM").as_deref(), Some("keep"));
        assert_eq!(vc.vendor, b"ref");
        assert_eq!(&out[meta.audio_offset as usize..], &[0xFF, 0xF8, 1, 2, 3, 4, 5]);
        drop(f);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grows_without_padding_by_rebuilding_with_correct_last_flag() {
        for comment_last in [true, false] {
            let (out, in_place) = roundtrip(flac_bytes(comment_last, None), "a much longer title than before");
            assert!(!in_place);
            check(&out, "a much longer title than before");
            // Exactly one block has the last flag and it is the final PADDING block.
            let meta_end = {
                let dir = std::env::temp_dir().join(format!("music_deck_flaclast_{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&dir).unwrap();
                let p = dir.join("l.flac");
                std::fs::write(&p, &out).unwrap();
                let m = read_meta(&mut File::open(&p).unwrap()).unwrap().audio_offset;
                let _ = std::fs::remove_dir_all(&dir);
                m
            };
            assert_eq!(out.len() as u64 - meta_end, 7);
        }
    }

    #[test]
    fn edits_in_place_when_padding_absorbs_the_change() {
        let original = flac_bytes(false, Some(1024));
        let (out, in_place) = roundtrip(original.clone(), "longer title");
        assert!(in_place);
        assert_eq!(out.len(), original.len(), "audio did not move");
        check(&out, "longer title");
        let (shrunk, in_place) = roundtrip(original.clone(), "");
        assert!(in_place);
        assert_eq!(shrunk.len(), original.len());
    }

    #[test]
    fn set_preserves_order_and_case_of_untouched_entries() {
        let mut vc = VorbisBlock {
            vendor: vec![],
            entries: vec![b"ARTIST=a".to_vec(), b"title=old".to_vec(), b"TITLE=dup".to_vec(), b"zz=1".to_vec()],
        };
        vc.set("TITLE", Some("new"));
        assert_eq!(vc.entries, vec![b"ARTIST=a".to_vec(), b"TITLE=new".to_vec(), b"zz=1".to_vec()]);
        vc.set("ARTIST", None);
        assert_eq!(vc.get("artist"), None);
        assert!(read_meta_from_bytes(b"ID3\x03").is_err());
    }

    #[test]
    fn multi_values_round_trip_and_non_utf8_is_refused_when_strict() {
        let mut vc = VorbisBlock {
            vendor: vec![],
            entries: vec![b"GENRE=Ambient".to_vec(), b"X=\xff\xfe".to_vec(), b"genre=IDM".to_vec(), b"Y=1".to_vec()],
        };
        assert_eq!(vc.get_all("GENRE", true).unwrap(), vec!["Ambient", "IDM"]);
        assert!(vc.get_all("X", true).is_err());
        assert_eq!(vc.get_all("X", false).unwrap().len(), 1);
        vc.set_all("GENRE", &["Techno".to_string()]);
        assert_eq!(vc.entries[1], b"X=\xff\xfe".to_vec(), "untouched non-UTF-8 entry kept byte-for-byte");
        vc.set_all("GENRE", &["Ambient".to_string(), "IDM".to_string()]);
        assert_eq!(vc.get_all("genre", true).unwrap(), vec!["Ambient", "IDM"]);
        assert_eq!(vc.entries.len(), 4);
    }

    #[test]
    fn duplicate_comment_blocks_are_refused_before_any_write() {
        let vc = VorbisBlock { vendor: b"v".to_vec(), entries: vec![b"TITLE=a".to_vec()] };
        let blocks = vec![
            RawBlock { ty: 0, data: vec![0u8; 34] },
            RawBlock { ty: 4, data: vc.serialize() },
            RawBlock { ty: 4, data: vc.serialize() },
        ];
        let mut bytes = serialize(&blocks, None);
        bytes.extend_from_slice(&[0xFF, 0xF8, 0]);
        assert!(read_meta_from_bytes(&bytes).unwrap_err().contains("more than one"));
        // A vendor length that runs past the block is a clean error, not a panic.
        let mut bad = vec![0xFF, 0xFF, 0xFF, 0x7F];
        bad.extend_from_slice(b"short");
        assert!(VorbisBlock::parse(&bad).is_err());
    }

    fn read_meta_from_bytes(b: &[u8]) -> Result<FlacMeta, String> {
        let dir = std::env::temp_dir().join(format!("music_deck_flacbad_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("bad.flac");
        std::fs::write(&p, b).unwrap();
        let r = read_meta(&mut File::open(&p).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
        r
    }
}
