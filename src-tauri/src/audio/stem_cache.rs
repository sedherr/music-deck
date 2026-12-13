//! On-disk 4-stem cache (`MDST` v1) with atomic commit and LRU eviction.
//!
//! Format (`MDST` v1, fixed-stride random-access):
//! - 64-byte little-endian header:
//!   - `[0..4]`   magic `b"MDST"`
//!   - `[4..6]`   version `u16 = 1`
//!   - `[6..8]`   channels `u16` (`1` or `2`)
//!   - `[8..12]`  sample_rate `u32`
//!   - `[12..14]` stem_count `u16 = 4`
//!   - `[14..16]` encoding `u16 = 1` (`i24` LE @ `±2.0` headroom, ~143 dBFS SNR)
//!   - `[16..24]` total_frames `u64`
//!   - `[24..28]` flags `u32` (`FLAG_COMPLETE = 1`)
//!   - `[28..64]` reserved zeroes
//! - Payload: `total_frames * channels` interleaved `[i24; 4]` samples (`12` bytes/sample).
//!
//! Safety & concurrency invariants:
//! - All writes pass `paths::assert_writable(&paths::stems_root())` (refuses library/canonical roots).
//! - Streams write to `<key>.mdst.<pid>.<epoch>.tmp` and commit atomically under `STEM_PRUNE_LOCK`.
//! - Only neural HTDemucs streams starting at frame `0` that reach clean EOF without drops or
//!   COLA fallback are committed.
//! - Cache hits touch file `mtime` so oldest-`mtime` pruning acts as true LRU eviction.

use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::dsp_crossfade::STEM_COUNT;

const MAGIC: &[u8; 4] = b"MDST";
const FORMAT_VERSION: u16 = 1;
const ENCODING_I24_HEADROOM2: u16 = 1;
const HEADER_SIZE: usize = 64;
const FLAG_COMPLETE: u32 = 1;

/// `i24` headroom = `±2.0` (+6 dBFS): `1 LSB = 2.0 / 2^23 ≈ 2.38e-7` (~143 dBFS SNR).
const I24_SCALE: f32 = 4_194_304.0; // 2^22 => +2.0 maps to +2^23
const I24_INV_SCALE: f32 = 1.0 / I24_SCALE;
const I24_MIN: i32 = -8_388_608;
const I24_MAX: i32 = 8_388_607;
const BYTES_PER_SAMPLE: usize = STEM_COUNT * 3; // 4 stems * 3 bytes/i24 = 12 bytes
const STALE_TMP_AGE: Duration = Duration::from_secs(3600);

static STEM_PRUNE_LOCK: Mutex<()> = Mutex::new(());

/// Lightweight track identity pre-built off-RT so `Engine::try_gapless`, `seek`, and
/// `update_stem_warmth` can clone an `Arc<StemTrackKey>` with zero I/O or heap churn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StemTrackKey {
    pub track_id: String,
    pub path: String,
    pub cue_start: Option<u64>,
    pub cue_end: Option<u64>,
}

/// Snapshot of disk usage under `paths::stems_root()`.
#[derive(Debug, Clone)]
pub struct StemCacheDiskStats {
    pub path: String,
    pub bytes: u64,
    pub cap_bytes: u64,
    pub file_count: usize,
}

pub fn lock_stem_cache() -> MutexGuard<'static, ()> {
    STEM_PRUNE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn stem_cache_cap_bytes() -> u64 {
    let gb = crate::config::get()
        .stem_cache_cap_gb
        .clamp(crate::config::MIN_STEM_CACHE_CAP_GB, crate::config::MAX_STEM_CACHE_CAP_GB) as u64;
    gb.saturating_mul(1024 * 1024 * 1024)
}

fn is_tmp_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tmp"))
}

/// Scans `paths::stems_root()` for committed stem cache files (ignoring in-progress `*.tmp`).
pub fn get_stem_cache_disk_stats() -> StemCacheDiskStats {
    let cap_bytes = stem_cache_cap_bytes();
    let root = crate::paths::stems_root();
    let unc = crate::paths::to_unc_path(&root);
    let mut bytes = 0u64;
    let mut file_count = 0usize;
    if unc.is_dir() {
        let mut stack = vec![unc];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if let Ok(md) = fs::symlink_metadata(&p) {
                        if md.file_type().is_symlink() {
                            continue;
                        }
                        if md.is_dir() {
                            stack.push(p);
                        } else if md.is_file() && !is_tmp_file(&p) {
                            bytes = bytes.saturating_add(md.len());
                            file_count += 1;
                        }
                    }
                }
            }
        }
    }
    StemCacheDiskStats {
        path: root,
        bytes,
        cap_bytes,
        file_count,
    }
}

/// Evicts oldest-`mtime` files under `root_unc` until total committed bytes `<= target_bytes`.
///
/// Caller must hold [`lock_stem_cache`]. Active `*.tmp` files are preserved unless
/// `target_bytes == 0` (explicit Clear All) or older than [`STALE_TMP_AGE`].
/// If `protect` is provided (e.g. a freshly committed file), it is never evicted when
/// `target_bytes > 0`.
pub fn prune_stem_cache_dir(
    root_unc: &Path,
    target_bytes: u64,
    protect: Option<&Path>,
) -> Result<(), String> {
    let root_unc = crate::paths::assert_writable(&root_unc.to_string_lossy())?;
    if !root_unc.is_dir() {
        return Ok(());
    }
    let now = SystemTime::now();
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut stack = vec![root_unc.clone()];
    let mut total_bytes = 0u64;

    while let Some(dir) = stack.pop() {
        if let Ok(rd) = fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if let Ok(md) = fs::symlink_metadata(&p) {
                    if md.file_type().is_symlink() {
                        continue;
                    }
                    if md.is_dir() {
                        dirs.push(p.clone());
                        stack.push(p);
                    } else if md.is_file() {
                        let mtime = md.modified().unwrap_or(UNIX_EPOCH);
                        if is_tmp_file(&p) {
                            let is_stale = now
                                .duration_since(mtime)
                                .map(|age| age >= STALE_TMP_AGE)
                                .unwrap_or(false);
                            if target_bytes == 0 || is_stale {
                                let _ = fs::remove_file(&p);
                            }
                            continue;
                        }
                        let len = md.len();
                        total_bytes = total_bytes.saturating_add(len);
                        files.push((p, len, mtime));
                    }
                }
            }
        }
    }

    if total_bytes > target_bytes {
        files.sort_by_key(|(_, _, mtime)| *mtime);
        for (path, len, _) in files {
            if total_bytes <= target_bytes {
                break;
            }
            if target_bytes > 0 && protect.is_some_and(|pr| pr == path.as_path()) {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                total_bytes = total_bytes.saturating_sub(len);
            }
        }
        dirs.sort_by(|a, b| b.components().count().cmp(&a.components().count()));
        for d in dirs {
            if d != root_unc {
                let _ = fs::remove_dir(&d);
            }
        }
    }
    Ok(())
}

/// Computes a stable model signature for the active ONNX checkpoint (filename + byte length).
pub fn model_signature(model_path: &Path) -> Option<String> {
    let md = fs::metadata(model_path).ok()?;
    let name = model_path.file_name()?.to_string_lossy();
    Some(format!("htdemucs-v1:{name}:{}", md.len()))
}

/// Computes the 64-hex-char BLAKE3 cache key for a track + format + model.
pub fn compute_cache_key(
    track: &StemTrackKey,
    sample_rate: u32,
    channels: usize,
    model_sig: &str,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"mdst-v1\0");
    h.update(model_sig.as_bytes());
    h.update(b"\0");
    h.update(&sample_rate.to_le_bytes());
    h.update(&(channels as u32).to_le_bytes());
    let path_key = crate::paths::compare_key(&track.path);
    h.update(path_key.as_bytes());
    h.update(b"\0");
    if let Some(s) = track.cue_start {
        h.update(b"cs:");
        h.update(&s.to_le_bytes());
    }
    if let Some(e) = track.cue_end {
        h.update(b"ce:");
        h.update(&e.to_le_bytes());
    }
    let src_unc = crate::paths::to_unc_path(&track.path);
    if let Ok(md) = fs::metadata(&src_unc) {
        h.update(b"\0f:");
        h.update(&md.len().to_le_bytes());
        if let Ok(mtime) = md.modified() {
            if let Ok(d) = mtime.duration_since(UNIX_EPOCH) {
                h.update(&d.as_nanos().to_le_bytes());
            }
        }
    } else {
        h.update(b"\0id:");
        h.update(track.track_id.as_bytes());
    }
    h.finalize().to_hex().to_string()
}

pub fn cache_file_path(root_unc: &Path, key: &str) -> PathBuf {
    let fanout = key.get(..2).unwrap_or("00");
    root_unc.join(fanout).join(format!("{key}.mdst"))
}

fn encode_header(channels: u16, sample_rate: u32, total_frames: u64, flags: u32) -> [u8; HEADER_SIZE] {
    let mut buf = [0u8; HEADER_SIZE];
    buf[0..4].copy_from_slice(MAGIC);
    buf[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    buf[6..8].copy_from_slice(&channels.to_le_bytes());
    buf[8..12].copy_from_slice(&sample_rate.to_le_bytes());
    buf[12..14].copy_from_slice(&(STEM_COUNT as u16).to_le_bytes());
    buf[14..16].copy_from_slice(&ENCODING_I24_HEADROOM2.to_le_bytes());
    buf[16..24].copy_from_slice(&total_frames.to_le_bytes());
    buf[24..28].copy_from_slice(&flags.to_le_bytes());
    buf
}

#[derive(Debug, Clone, Copy)]
struct ParsedHeader {
    channels: u16,
    sample_rate: u32,
    total_frames: u64,
}

fn parse_header(buf: &[u8; HEADER_SIZE]) -> Option<ParsedHeader> {
    if &buf[0..4] != MAGIC {
        return None;
    }
    let version = u16::from_le_bytes([buf[4], buf[5]]);
    let channels = u16::from_le_bytes([buf[6], buf[7]]);
    let sample_rate = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
    let stem_count = u16::from_le_bytes([buf[12], buf[13]]);
    let encoding = u16::from_le_bytes([buf[14], buf[15]]);
    let total_frames = u64::from_le_bytes(buf[16..24].try_into().ok()?);
    let flags = u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]]);

    if version != FORMAT_VERSION
        || stem_count != STEM_COUNT as u16
        || encoding != ENCODING_I24_HEADROOM2
        || (flags & FLAG_COMPLETE) == 0
        || channels == 0
        || channels > 2
        || sample_rate == 0
        || total_frames == 0
    {
        return None;
    }
    Some(ParsedHeader {
        channels,
        sample_rate,
        total_frames,
    })
}

#[inline]
fn f32_to_i24_le(v: f32) -> [u8; 3] {
    let finite = if v.is_finite() { v } else { 0.0 };
    let scaled = (finite * I24_SCALE).round();
    let clamped = (scaled as i64).clamp(I24_MIN as i64, I24_MAX as i64) as i32;
    let b = clamped.to_le_bytes();
    [b[0], b[1], b[2]]
}

#[inline]
fn i24_le_to_f32(b: [u8; 3]) -> f32 {
    // Sign-extend 24-bit little-endian signed integer to i32.
    let sign = if (b[2] & 0x80) != 0 { 0xFF } else { 0x00 };
    let val = i32::from_le_bytes([b[0], b[1], b[2], sign]);
    val as f32 * I24_INV_SCALE
}

/// Random-access streaming reader for a committed `.mdst` stem cache file.
pub struct StemCacheReader {
    reader: BufReader<File>,
    channels: usize,
    total_frames: u64,
    cur_frame: u64,
    raw_buf: Vec<u8>,
}

impl StemCacheReader {
    /// Opens a committed `.mdst` cache entry if present, valid, and matching `sample_rate`,
    /// `channels`, and `start_frame < total_frames`. Touches `mtime` best-effort for LRU.
    pub fn open_at(
        root_unc: &Path,
        key: &str,
        sample_rate: u32,
        channels: usize,
        start_frame: u64,
    ) -> Option<Self> {
        let path = cache_file_path(root_unc, key);
        let mut file = File::open(&path).ok()?;
        let file_len = file.metadata().ok()?.len();
        if file_len < HEADER_SIZE as u64 {
            return None;
        }
        let mut hdr_buf = [0u8; HEADER_SIZE];
        file.read_exact(&mut hdr_buf).ok()?;
        let hdr = parse_header(&hdr_buf)?;
        if hdr.sample_rate != sample_rate || hdr.channels as usize != channels {
            return None;
        }
        let frame_bytes = (channels as u64).checked_mul(BYTES_PER_SAMPLE as u64)?;
        let expected_len = (HEADER_SIZE as u64).checked_add(hdr.total_frames.checked_mul(frame_bytes)?)?;
        if file_len != expected_len || start_frame >= hdr.total_frames {
            return None;
        }
        let seek_offset = (HEADER_SIZE as u64).checked_add(start_frame.checked_mul(frame_bytes)?)?;
        file.seek(SeekFrom::Start(seek_offset)).ok()?;

        // Touch mtime best-effort so oldest-mtime pruning acts as LRU.
        if let Ok(writable_path) = crate::paths::assert_writable(&path.to_string_lossy()) {
            if let Ok(touch) = OpenOptions::new().write(true).open(&writable_path) {
                let _ = touch.set_modified(SystemTime::now());
            }
        }

        Some(Self {
            reader: BufReader::with_capacity(64 * 1024, file),
            channels,
            total_frames: hdr.total_frames,
            cur_frame: start_frame,
            raw_buf: Vec::new(),
        })
    }

    pub fn is_eof(&self) -> bool {
        self.cur_frame >= self.total_frames
    }

    /// Reads up to `max_frames` frames and appends `frames * channels` `[f32; 4]` samples to `out`.
    pub fn read_frames(
        &mut self,
        max_frames: usize,
        out: &mut Vec<[f32; STEM_COUNT]>,
    ) -> std::io::Result<usize> {
        let remaining = self.total_frames.saturating_sub(self.cur_frame);
        let take_frames = (max_frames as u64).min(remaining) as usize;
        if take_frames == 0 {
            return Ok(0);
        }
        let sample_count = take_frames * self.channels;
        let byte_count = sample_count * BYTES_PER_SAMPLE;
        self.raw_buf.resize(byte_count, 0);
        self.reader.read_exact(&mut self.raw_buf)?;

        out.reserve(sample_count);
        for chunk in self.raw_buf.chunks_exact(BYTES_PER_SAMPLE) {
            let s0 = i24_le_to_f32([chunk[0], chunk[1], chunk[2]]);
            let s1 = i24_le_to_f32([chunk[3], chunk[4], chunk[5]]);
            let s2 = i24_le_to_f32([chunk[6], chunk[7], chunk[8]]);
            let s3 = i24_le_to_f32([chunk[9], chunk[10], chunk[11]]);
            out.push([s0, s1, s2, s3]);
        }
        self.cur_frame += take_frames as u64;
        Ok(take_frames)
    }
}

/// Streaming writer that writes into a sibling `.tmp` file and commits atomically on clean EOF.
pub struct StemCacheWriter {
    root_unc: PathBuf,
    tmp_path: PathBuf,
    final_path: PathBuf,
    writer: Option<BufWriter<File>>,
    channels: usize,
    sample_rate: u32,
    written_frames: u64,
    raw_buf: Vec<u8>,
    committed: bool,
    failed: bool,
}

impl StemCacheWriter {
    /// Creates a new temporary stem cache file after validating `root_str` via `assert_writable`.
    pub fn create_at(
        root_str: &str,
        key: &str,
        sample_rate: u32,
        channels: usize,
        epoch: u64,
    ) -> Option<Self> {
        if channels == 0 || channels > 2 || sample_rate == 0 {
            return None;
        }
        let root_unc = crate::paths::assert_writable(root_str).ok()?;
        let final_path = cache_file_path(&root_unc, key);
        let parent = final_path.parent()?;
        fs::create_dir_all(parent).ok()?;

        let pid = std::process::id();
        let tmp_path = parent.join(format!("{key}.mdst.{pid}.{epoch}.tmp"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp_path)
            .ok()?;

        let mut writer = BufWriter::with_capacity(128 * 1024, file);
        let placeholder = encode_header(channels as u16, sample_rate, 0, 0);
        if writer.write_all(&placeholder).is_err() {
            drop(writer);
            let _ = fs::remove_file(&tmp_path);
            return None;
        }

        Some(Self {
            root_unc,
            tmp_path,
            final_path,
            writer: Some(writer),
            channels,
            sample_rate,
            written_frames: 0,
            raw_buf: Vec::new(),
            committed: false,
            failed: false,
        })
    }

    /// Appends interleaved `[f32; 4]` stem samples (must be a multiple of `channels`).
    pub fn write_samples(&mut self, samples: &[[f32; STEM_COUNT]]) -> bool {
        if self.failed || samples.is_empty() {
            return !self.failed;
        }
        if samples.len() % self.channels != 0 {
            self.abort();
            return false;
        }
        let Some(writer) = self.writer.as_mut() else {
            self.failed = true;
            return false;
        };
        self.raw_buf.clear();
        self.raw_buf.reserve(samples.len() * BYTES_PER_SAMPLE);
        for s in samples {
            for &v in s {
                self.raw_buf.extend_from_slice(&f32_to_i24_le(v));
            }
        }
        if writer.write_all(&self.raw_buf).is_err() {
            self.abort();
            return false;
        }
        self.written_frames += (samples.len() / self.channels) as u64;
        true
    }

    /// Aborts and removes the temporary file immediately.
    pub fn abort(&mut self) {
        self.failed = true;
        self.writer.take();
        if let Ok(tmp) = crate::paths::assert_writable(&self.tmp_path.to_string_lossy()) {
            let _ = fs::remove_file(&tmp);
        }
    }

    /// Finalizes the header, syncs data, atomically publishes `.tmp` → `.mdst`, and enforces
    /// `cap_bytes` LRU eviction under `STEM_PRUNE_LOCK`.
    pub fn commit(mut self, cap_bytes: u64) -> Result<PathBuf, String> {
        if self.failed || self.written_frames == 0 {
            self.abort();
            return Err("stem cache write aborted or empty".into());
        }
        let mut writer = self
            .writer
            .take()
            .ok_or_else(|| "stem cache writer already closed".to_string())?;
        writer.flush().map_err(|e| format!("stem cache flush: {e}"))?;
        let mut file = writer
            .into_inner()
            .map_err(|e| format!("stem cache into_inner: {e}"))?;
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("stem cache seek header: {e}"))?;
        let hdr = encode_header(
            self.channels as u16,
            self.sample_rate,
            self.written_frames,
            FLAG_COMPLETE,
        );
        file.write_all(&hdr)
            .map_err(|e| format!("stem cache write header: {e}"))?;
        file.sync_data()
            .map_err(|e| format!("stem cache sync_data: {e}"))?;
        drop(file);

        let tmp = crate::paths::assert_writable(&self.tmp_path.to_string_lossy())?;
        let dst = crate::paths::assert_writable(&self.final_path.to_string_lossy())?;
        let _guard = lock_stem_cache();
        if fs::rename(&tmp, &dst).is_err() {
            // On Windows, rename fails if target already exists; replace under lock.
            let _ = fs::remove_file(&dst);
            fs::rename(&tmp, &dst)
                .map_err(|e| format!("stem cache rename: {e}"))?;
        }
        self.committed = true;
        let _ = prune_stem_cache_dir(&self.root_unc, cap_bytes, Some(&dst));
        Ok(dst)
    }
}

impl Drop for StemCacheWriter {
    fn drop(&mut self) {
        if !self.committed {
            self.writer.take();
            if let Ok(tmp) = crate::paths::assert_writable(&self.tmp_path.to_string_lossy()) {
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "music_deck_stem_cache_{tag}_{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn i24_round_trip_precision_clears_minus120_dbfs_and_handles_headroom() {
        let cases = [0.0f32, 1.0, -1.0, 1.75, -1.999, 0.000123, -0.54321, 3.5, f32::NAN];
        for &v in &cases {
            let enc = f32_to_i24_le(v);
            let dec = i24_le_to_f32(enc);
            if !v.is_finite() {
                assert_eq!(dec, 0.0);
            } else if v.abs() <= 1.999 {
                let err = (dec - v).abs();
                assert!(err < 1e-6, "v={v} dec={dec} err={err}");
            } else {
                assert!(dec <= 2.0 && dec >= 1.999, "clamped headroom: {dec}");
            }
        }
    }

    #[test]
    fn write_commit_read_and_seek_mid_track_exact_alignment() {
        let root = temp_root("roundtrip");
        let root_str = root.to_string_lossy().to_string();
        let root_unc = crate::paths::to_unc_path(&root_str);
        let key = "a1b2c3d4e5f60708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";
        let sr = 48_000u32;
        let ch = 2usize;
        let total_frames = 512usize;

        let mut expected = Vec::with_capacity(total_frames * ch);
        for f in 0..total_frames {
            for c in 0..ch {
                let t = (f * ch + c) as f32 / (total_frames * ch) as f32;
                expected.push([
                    (t * 2.0 - 1.0) * 0.8,
                    (t * 17.0).sin() * 0.6,
                    (t * 7.0).cos() * 1.2,
                    -t * 0.4,
                ]);
            }
        }

        let mut writer = StemCacheWriter::create_at(&root_str, key, sr, ch, 1).expect("create writer");
        assert!(writer.write_samples(&expected[..200 * ch]));
        assert!(writer.write_samples(&expected[200 * ch..]));
        let final_path = writer.commit(1024 * 1024 * 1024).expect("commit");
        assert!(final_path.is_file());

        // Read from frame 0.
        let mut r0 = StemCacheReader::open_at(&root_unc, key, sr, ch, 0).expect("open frame 0");
        let mut got0 = Vec::new();
        while !r0.is_eof() {
            let n = r0.read_frames(137, &mut got0).unwrap();
            if n == 0 {
                break;
            }
        }
        assert_eq!(got0.len(), expected.len());
        let max_err = got0
            .iter()
            .zip(expected.iter())
            .flat_map(|(a, b)| (0..STEM_COUNT).map(move |k| (a[k] - b[k]).abs()))
            .fold(0.0f32, f32::max);
        assert!(max_err < 1e-6, "max_err={max_err} (> -120 dBFS)");

        // Random-access seek to mid-track frame 311.
        let seek_frame = 311u64;
        let mut r_mid =
            StemCacheReader::open_at(&root_unc, key, sr, ch, seek_frame).expect("open mid-track");
        let mut got_mid = Vec::new();
        while !r_mid.is_eof() {
            r_mid.read_frames(64, &mut got_mid).unwrap();
        }
        let exp_mid = &expected[(seek_frame as usize) * ch..];
        assert_eq!(got_mid.len(), exp_mid.len());
        let mid_err = got_mid
            .iter()
            .zip(exp_mid.iter())
            .flat_map(|(a, b)| (0..STEM_COUNT).map(move |k| (a[k] - b[k]).abs()))
            .fold(0.0f32, f32::max);
        assert!(mid_err < 1e-6, "mid_err={mid_err}");

        // Sample-rate mismatch returns None.
        assert!(StemCacheReader::open_at(&root_unc, key, 44_100, ch, 0).is_none());
        // Out-of-bounds start_frame returns None.
        assert!(StemCacheReader::open_at(&root_unc, key, sr, ch, total_frames as u64).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dropped_writer_cleans_up_tmp_and_leaves_no_partial_cache() {
        let root = temp_root("drop_cleanup");
        let root_str = root.to_string_lossy().to_string();
        let root_unc = crate::paths::to_unc_path(&root_str);
        let key = "ff00112233445566778899aabbccddeeff00112233445566778899aabbccdde0";

        let tmp_path = {
            let mut writer = StemCacheWriter::create_at(&root_str, key, 44_100, 2, 7).unwrap();
            assert!(writer.write_samples(&[[0.1, 0.2, 0.3, 0.4]; 16]));
            writer.tmp_path.clone()
        };
        assert!(!tmp_path.exists(), "tmp file must be deleted on drop");
        assert!(StemCacheReader::open_at(&root_unc, key, 44_100, 2, 0).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_evicts_oldest_mtime_ignores_active_tmp_and_respects_lru_touch() {
        let root = temp_root("lru_prune");
        let root_str = root.to_string_lossy().to_string();
        let root_unc = crate::paths::to_unc_path(&root_str);

        let k1 = "1100000000000000000000000000000000000000000000000000000000000001";
        let k2 = "2200000000000000000000000000000000000000000000000000000000000002";
        let samples = vec![[0.25, -0.25, 0.1, -0.1]; 256 * 2]; // 256 stereo frames = 6144 + 64 bytes

        let mut w1 = StemCacheWriter::create_at(&root_str, k1, 44_100, 2, 1).unwrap();
        assert!(w1.write_samples(&samples));
        let p1 = w1.commit(u64::MAX).unwrap();

        let mut w2 = StemCacheWriter::create_at(&root_str, k2, 44_100, 2, 2).unwrap();
        assert!(w2.write_samples(&samples));
        let p2 = w2.commit(u64::MAX).unwrap();

        // Make p1 older than p2 explicitly.
        let t_old = SystemTime::now() - Duration::from_secs(600);
        let t_mid = SystemTime::now() - Duration::from_secs(300);
        OpenOptions::new().write(true).open(&p1).unwrap().set_modified(t_old).unwrap();
        OpenOptions::new().write(true).open(&p2).unwrap().set_modified(t_mid).unwrap();

        // Open an active tmp writer (must not be deleted by cap prune).
        let k3 = "3300000000000000000000000000000000000000000000000000000000000003";
        let w3 = StemCacheWriter::create_at(&root_str, k3, 44_100, 2, 3).unwrap();
        let active_tmp = w3.tmp_path.clone();

        // Reading k1 touches its mtime (making k1 newer than k2).
        let _r1 = StemCacheReader::open_at(&root_unc, k1, 44_100, 2, 0).expect("open k1");
        drop(_r1);

        let one_file_len = fs::metadata(&p1).unwrap().len();
        {
            let _g = lock_stem_cache();
            prune_stem_cache_dir(&root_unc, one_file_len, None).unwrap();
        }
        assert!(p1.exists(), "LRU-touched k1 should survive");
        assert!(!p2.exists(), "older untouched k2 should be evicted");
        assert!(active_tmp.exists(), "active tmp writer should not be deleted by cap prune");

        drop(w3);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refuses_write_inside_read_only_library_root() {
        let key = "aa00000000000000000000000000000000000000000000000000000000000001";
        assert!(StemCacheWriter::create_at(r"D:\Music", key, 44_100, 2, 1).is_none());
        assert!(StemCacheWriter::create_at(r"D:\Music_Canonical", key, 44_100, 2, 1).is_none());
    }
}
