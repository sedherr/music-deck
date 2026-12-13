//! `MDVC` v1 local vector sidecar (`vectors_v1.bin`):
//! - `OPQ (256x256 f32) + IVF-RPQ64` (`K=1024`, global `256 KB` residual codebook, `16 KB` `u8` L1 LUT + `f32` fallback)
//! - Hot RAM layout: `64 B/vec` PQ codes + `4 B/vec` packed `(slot_u24 << 8) | phrase_u8` (`~251 MB` at 3.6M vecs)
//! - Cold NVMe tier: `f16` 256-D raw embeddings (`~1.84 GB` at 3.6M vecs), NEVER `mmap`ed — read via `QD=8` offset-sorted `seek_read`
//! - 3-tier query planner:
//!   - Tier 1 (`<= 192` allowed tracks): direct `QD=8` cold `f16` scan
//!   - Tier 2 (`193..=15_000` allowed tracks): full Hot-RAM `RPQ64` scan filtered by `18.75 KB` L1 `Vec<u64>` slot mask
//!   - Tier 3 (`> 15_000` or unfiltered): adaptive `nprobe` (`40..=160`) Hot-RAM `RPQ64` scan -> top-256 tracks (`<= 384` vecs) `f16` rescore

#![allow(dead_code)]

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};

use half::f16;

pub const MDVC_MAGIC: [u8; 4] = *b"MDVC";
pub const MDVC_VERSION: u32 = 1;
pub const MDVC_DIM: usize = 256;
pub const MDVC_PQ_M: usize = 64;
pub const MDVC_PQ_SUBDIM: usize = MDVC_DIM / MDVC_PQ_M; // 4
pub const MDVC_PQ_K: usize = 256;
pub const MDVC_MAX_PHRASES_PER_TRACK: usize = 24;
pub const MDVC_PHRASE_DEDUP_COSINE: f32 = 0.96;

pub const TIER1_MAX_TRACKS: usize = 192;
pub const TIER2_MAX_TRACKS: usize = 15_000;
pub const TIER3_NPROBE_MIN: usize = 40;
pub const TIER3_NPROBE_MAX: usize = 160;
pub const RESCORE_TOP_TRACKS: usize = 256;
pub const RESCORE_MAX_VECS: usize = 384;
pub const COLD_READ_QD: usize = 8;

const HEADER_BYTES: usize = 4 + 4 * 7 + 32 + 8 * 9 + 32; // 168 bytes

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannerTier {
    Tier1DirectF16,
    Tier2FullHotRpq64,
    Tier3AdaptiveIvfRpq64 { nprobe: usize },
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub struct SidecarHit {
    pub slot_id: u32,
    pub score: f32,
    pub best_phrase: u8,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SidecarSearchResult {
    pub tier: PlannerTier,
    pub hits: Vec<SidecarHit>,
    pub hot_candidates: usize,
    pub cold_vecs_read: usize,
}

#[derive(Debug, Clone)]
pub struct MdvcHeader {
    pub version: u32,
    pub dim: u32,
    pub pq_m: u32,
    pub pq_k: u32,
    pub ivf_k: u32,
    pub num_slots: u32,
    pub num_vecs: u32,
    pub encoder_id_blake3: [u8; 32],
    pub opq_offset: u64,
    pub ivf_centroids_offset: u64,
    pub pq_codebook_offset: u64,
    pub ivf_list_offsets_offset: u64,
    pub pq_codes_offset: u64,
    pub vec_meta_offset: u64,
    pub slot_ids_offset: u64,
    pub slot_vec_ranges_offset: u64,
    pub cold_f16_offset: u64,
}

impl MdvcHeader {
    fn encode(&self) -> [u8; HEADER_BYTES] {
        let mut buf = [0u8; HEADER_BYTES];
        let mut o = 0usize;
        let mut put = |src: &[u8]| {
            buf[o..o + src.len()].copy_from_slice(src);
            o += src.len();
        };
        put(&MDVC_MAGIC);
        put(&self.version.to_le_bytes());
        put(&self.dim.to_le_bytes());
        put(&self.pq_m.to_le_bytes());
        put(&self.pq_k.to_le_bytes());
        put(&self.ivf_k.to_le_bytes());
        put(&self.num_slots.to_le_bytes());
        put(&self.num_vecs.to_le_bytes());
        put(&self.encoder_id_blake3);
        put(&self.opq_offset.to_le_bytes());
        put(&self.ivf_centroids_offset.to_le_bytes());
        put(&self.pq_codebook_offset.to_le_bytes());
        put(&self.ivf_list_offsets_offset.to_le_bytes());
        put(&self.pq_codes_offset.to_le_bytes());
        put(&self.vec_meta_offset.to_le_bytes());
        put(&self.slot_ids_offset.to_le_bytes());
        put(&self.slot_vec_ranges_offset.to_le_bytes());
        put(&self.cold_f16_offset.to_le_bytes());
        debug_assert_eq!(o, HEADER_BYTES - 32);
        let checksum = blake3::hash(&buf[..o]);
        buf[o..o + 32].copy_from_slice(checksum.as_bytes());
        buf
    }

    fn decode(buf: &[u8; HEADER_BYTES]) -> Result<Self, String> {
        if buf[0..4] != MDVC_MAGIC {
            return Err("invalid MDVC magic".into());
        }
        let expected_hash = blake3::hash(&buf[..HEADER_BYTES - 32]);
        if expected_hash.as_bytes() != &buf[HEADER_BYTES - 32..] {
            return Err("MDVC header checksum mismatch".into());
        }
        let rd_u32 = |off: usize| u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        let rd_u64 = |off: usize| u64::from_le_bytes(buf[off..off + 8].try_into().unwrap());
        let version = rd_u32(4);
        if version != MDVC_VERSION {
            return Err(format!("unsupported MDVC version {version}"));
        }
        let dim = rd_u32(8);
        let pq_m = rd_u32(12);
        let pq_k = rd_u32(16);
        if dim as usize != MDVC_DIM || pq_m as usize != MDVC_PQ_M || pq_k as usize != MDVC_PQ_K {
            return Err(format!("unsupported MDVC geometry dim={dim} pq_m={pq_m} pq_k={pq_k}"));
        }
        let ivf_k = rd_u32(20);
        let num_slots = rd_u32(24);
        let num_vecs = rd_u32(28);
        let mut encoder_id_blake3 = [0u8; 32];
        encoder_id_blake3.copy_from_slice(&buf[32..64]);
        Ok(Self {
            version,
            dim,
            pq_m,
            pq_k,
            ivf_k,
            num_slots,
            num_vecs,
            encoder_id_blake3,
            opq_offset: rd_u64(64),
            ivf_centroids_offset: rd_u64(72),
            pq_codebook_offset: rd_u64(80),
            ivf_list_offsets_offset: rd_u64(88),
            pq_codes_offset: rd_u64(96),
            vec_meta_offset: rd_u64(104),
            slot_ids_offset: rd_u64(112),
            slot_vec_ranges_offset: rd_u64(120),
            cold_f16_offset: rd_u64(128),
        })
    }
}

/// L2-normalizes a 256-D vector in place; returns false if norm is degenerate.
#[inline]
pub fn normalize_256(v: &mut [f32; MDVC_DIM]) -> bool {
    let mut sum = 0.0f32;
    for &x in v.iter() {
        sum += x * x;
    }
    if !sum.is_finite() || sum <= 1e-12 {
        return false;
    }
    let inv = sum.sqrt().recip();
    for x in v.iter_mut() {
        *x *= inv;
    }
    true
}

#[inline]
pub fn dot_256(a: &[f32; MDVC_DIM], b: &[f32; MDVC_DIM]) -> f32 {
    let mut s0 = 0.0f32;
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    let mut s3 = 0.0f32;
    let mut i = 0usize;
    while i < MDVC_DIM {
        s0 += a[i] * b[i];
        s1 += a[i + 1] * b[i + 1];
        s2 += a[i + 2] * b[i + 2];
        s3 += a[i + 3] * b[i + 3];
        i += 4;
    }
    (s0 + s1) + (s2 + s3)
}

#[inline]
fn dot_f32_f16_256(q: &[f32; MDVC_DIM], cold_bytes: &[u8]) -> f32 {
    let mut s0 = 0.0f32;
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    let mut s3 = 0.0f32;
    let mut i = 0usize;
    while i < MDVC_DIM {
        let b0 = i * 2;
        let v0 = f16::from_le_bytes([cold_bytes[b0], cold_bytes[b0 + 1]]).to_f32();
        let v1 = f16::from_le_bytes([cold_bytes[b0 + 2], cold_bytes[b0 + 3]]).to_f32();
        let v2 = f16::from_le_bytes([cold_bytes[b0 + 4], cold_bytes[b0 + 5]]).to_f32();
        let v3 = f16::from_le_bytes([cold_bytes[b0 + 6], cold_bytes[b0 + 7]]).to_f32();
        s0 += q[i] * v0;
        s1 += q[i + 1] * v1;
        s2 += q[i + 2] * v2;
        s3 += q[i + 3] * v3;
        i += 4;
    }
    (s0 + s1) + (s2 + s3)
}

/// Deduplicates per-track phrase embeddings: keeps `<= 24` unit vectors with pairwise cosine `< 0.96`.
pub fn deduplicate_phrases(raw_phrases: &[[f32; MDVC_DIM]]) -> Vec<[f32; MDVC_DIM]> {
    let mut kept: Vec<[f32; MDVC_DIM]> = Vec::with_capacity(raw_phrases.len().min(MDVC_MAX_PHRASES_PER_TRACK));
    for p in raw_phrases {
        if kept.len() >= MDVC_MAX_PHRASES_PER_TRACK {
            break;
        }
        let mut v = *p;
        if !normalize_256(&mut v) {
            continue;
        }
        let redundant = kept.iter().any(|k| dot_256(k, &v) >= MDVC_PHRASE_DEDUP_COSINE);
        if !redundant {
            kept.push(v);
        }
    }
    kept
}

/// Applies the `256 x 256` row-major orthogonal OPQ rotation matrix `R` to `v`.
#[inline]
pub fn apply_opq(opq: &[f32], v: &[f32; MDVC_DIM]) -> [f32; MDVC_DIM] {
    let mut out = [0.0f32; MDVC_DIM];
    for r in 0..MDVC_DIM {
        let row = &opq[r * MDVC_DIM..(r + 1) * MDVC_DIM];
        let mut s0 = 0.0f32;
        let mut s1 = 0.0f32;
        let mut s2 = 0.0f32;
        let mut s3 = 0.0f32;
        let mut c = 0usize;
        while c < MDVC_DIM {
            s0 += row[c] * v[c];
            s1 += row[c + 1] * v[c + 1];
            s2 += row[c + 2] * v[c + 2];
            s3 += row[c + 3] * v[c + 3];
            c += 4;
        }
        out[r] = (s0 + s1) + (s2 + s3);
    }
    out
}

/// Generates an exact orthogonal 256x256 OPQ matrix using a deterministic Walsh-Hadamard /
/// block-orthogonal rotation that spreads energy evenly across all 64 4-D PQ subspaces.
pub fn build_balanced_opq_matrix(seed: u64) -> Vec<f32> {
    // Start with a signed permutation + normalized Walsh-Hadamard transform (exact orthogonal: H^T H = I).
    let mut signs = [1.0f32; MDVC_DIM];
    let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
    for s in &mut signs {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if (x & 1) == 1 {
            *s = -1.0;
        }
    }
    let inv_sqrt = (MDVC_DIM as f32).sqrt().recip();
    let mut mat = vec![0.0f32; MDVC_DIM * MDVC_DIM];
    for r in 0..MDVC_DIM {
        for c in 0..MDVC_DIM {
            let parity = ((r & c).count_ones() & 1) as i32;
            let h = if parity == 0 { inv_sqrt } else { -inv_sqrt };
            mat[r * MDVC_DIM + c] = h * signs[c];
        }
    }
    mat
}

#[inline]
fn seek_read_exact(file: &File, offset: u64, buf: &mut [u8]) -> Result<(), String> {
    let mut done = 0usize;
    while done < buf.len() {
        let n = platform_seek_read(file, offset + done as u64, &mut buf[done..])
            .map_err(|e| format!("cold f16 seek_read at {}: {e}", offset + done as u64))?;
        if n == 0 {
            return Err(format!("unexpected EOF in cold f16 tier at {}", offset + done as u64));
        }
        done += n;
    }
    Ok(())
}

#[cfg(windows)]
#[inline]
fn platform_seek_read(file: &File, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(buf, offset)
}

#[cfg(unix)]
#[inline]
fn platform_seek_read(file: &File, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
    use std::os::unix::fs::FileExt;
    file.read_at(buf, offset)
}

#[derive(Clone, Copy)]
struct ColdReadTask {
    slot_id: u32,
    phrase_idx: u8,
    byte_offset: u64,
}

struct ColdBatchJob {
    tasks: Vec<ColdReadTask>,
    query: [f32; MDVC_DIM],
    reply: mpsc::Sender<Result<Vec<(u32, u8, f32)>, String>>,
}

/// Persistent `QD=8` worker pool for offset-sorted cold `f16` `seek_read`s without `mmap`.
struct ColdReadPool {
    workers: Vec<mpsc::Sender<ColdBatchJob>>,
}

impl ColdReadPool {
    fn new(file: Arc<File>, qd: usize) -> Self {
        let qd = qd.max(1);
        let mut workers = Vec::with_capacity(qd);
        for idx in 0..qd {
            let (tx, rx) = mpsc::channel::<ColdBatchJob>();
            let f = file.clone();
            let _ = std::thread::Builder::new()
                .name(format!("mdvc-cold-io-{idx}"))
                .spawn(move || {
                    let mut buf = [0u8; MDVC_DIM * 2];
                    for job in rx {
                        let mut out = Vec::with_capacity(job.tasks.len());
                        let mut err: Option<String> = None;
                        for task in job.tasks {
                            if let Err(e) = seek_read_exact(&f, task.byte_offset, &mut buf) {
                                err = Some(e);
                                break;
                            }
                            let score = dot_f32_f16_256(&job.query, &buf);
                            out.push((task.slot_id, task.phrase_idx, score));
                        }
                        let _ = job.reply.send(match err {
                            Some(e) => Err(e),
                            None => Ok(out),
                        });
                    }
                });
            workers.push(tx);
        }
        Self { workers }
    }

    fn read_and_score(
        &self,
        mut tasks: Vec<ColdReadTask>,
        query: [f32; MDVC_DIM],
    ) -> Result<Vec<(u32, u8, f32)>, String> {
        if tasks.is_empty() {
            return Ok(Vec::new());
        }
        // Sort by physical file offset ascending for NVMe / OS page-cache sequentiality.
        tasks.sort_unstable_by_key(|t| t.byte_offset);
        let qd = self.workers.len().min(tasks.len()).max(1);
        if qd == 1 || tasks.len() <= 8 {
            let (tx, rx) = mpsc::channel();
            self.workers[0]
                .send(ColdBatchJob { tasks, query, reply: tx })
                .map_err(|_| "cold IO worker disconnected".to_string())?;
            return rx.recv().map_err(|_| "cold IO reply dropped".to_string())?;
        }

        // Partition contiguous offset chunks across QD=8 workers.
        let chunk = tasks.len().div_ceil(qd);
        let (reply_tx, reply_rx) = mpsc::channel();
        let mut dispatched = 0usize;
        for (w, slice) in tasks.chunks(chunk).enumerate() {
            let job = ColdBatchJob {
                tasks: slice.to_vec(),
                query,
                reply: reply_tx.clone(),
            };
            self.workers[w % self.workers.len()]
                .send(job)
                .map_err(|_| "cold IO worker disconnected".to_string())?;
            dispatched += 1;
        }
        drop(reply_tx);

        let mut merged = Vec::with_capacity(tasks.len());
        for _ in 0..dispatched {
            let part = reply_rx
                .recv()
                .map_err(|_| "cold IO reply dropped".to_string())??;
            merged.extend(part);
        }
        Ok(merged)
    }
}

/// Generation-stamped per-slot top-3 phrase accumulator (zero per-query full-array clear).
struct Top2Scratch {
    gen: u32,
    stamps: Vec<u32>,
    best1: Vec<(f32, u8)>,
    best2: Vec<(f32, u8)>,
    best3: Vec<(f32, u8)>,
    touched: Vec<u32>,
}

impl Top2Scratch {
    fn new(num_slots: usize) -> Self {
        Self {
            gen: 1,
            stamps: vec![0u32; num_slots],
            best1: vec![(f32::NEG_INFINITY, 0u8); num_slots],
            best2: vec![(f32::NEG_INFINITY, u8::MAX); num_slots],
            best3: vec![(f32::NEG_INFINITY, u8::MAX); num_slots],
            touched: Vec::with_capacity(4096),
        }
    }

    fn reset(&mut self) {
        self.touched.clear();
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.stamps.fill(0);
            self.gen = 1;
        }
    }

    #[inline]
    fn push(&mut self, slot_id: u32, phrase_idx: u8, score: f32) {
        let idx = slot_id as usize;
        if idx >= self.stamps.len() {
            return;
        }
        if self.stamps[idx] != self.gen {
            self.stamps[idx] = self.gen;
            self.best1[idx] = (score, phrase_idx);
            self.best2[idx] = (f32::NEG_INFINITY, u8::MAX);
            self.best3[idx] = (f32::NEG_INFINITY, u8::MAX);
            self.touched.push(slot_id);
        } else {
            let b1 = self.best1[idx];
            if score > b1.0 {
                self.best3[idx] = self.best2[idx];
                self.best2[idx] = b1;
                self.best1[idx] = (score, phrase_idx);
            } else if score > self.best2[idx].0 {
                self.best3[idx] = self.best2[idx];
                self.best2[idx] = (score, phrase_idx);
            } else if score > self.best3[idx].0 {
                self.best3[idx] = (score, phrase_idx);
            }
        }
    }

    /// Pools per-track top-2 phrase scores (`0.70 * best1 + 0.30 * best2` when >=2 phrases matched,
    /// else `best1`) and returns top `limit` `(slot_id, [p1, p2, p3], pooled_score)`.
    fn top_tracks(&self, limit: usize) -> Vec<(u32, [u8; 3], f32)> {
        let mut scored: Vec<(u32, [u8; 3], f32)> = self
            .touched
            .iter()
            .map(|&slot| {
                let idx = slot as usize;
                let (b1, p1) = self.best1[idx];
                let (b2, p2) = self.best2[idx];
                let (_, p3) = self.best3[idx];
                let pooled = if b2.is_finite() { 0.70 * b1 + 0.30 * b2 } else { b1 };
                (slot, [p1, p2, p3], pooled)
            })
            .collect();
        if scored.len() > limit {
            scored.select_nth_unstable_by(limit, |a, b| b.2.total_cmp(&a.2));
            scored.truncate(limit);
        }
        scored.sort_unstable_by(|a, b| b.2.total_cmp(&a.2));
        scored
    }
}

/// Loaded `MDVC` v1 vector sidecar. Holds ONLY the Hot-RAM OPQ-RPQ64 structures (~251 MB at 3.6M
/// vectors) and an unmapped `File` handle + `QD=8` `seek_read` pool for the cold `f16` tier.
pub struct MdvcIndex {
    header: MdvcHeader,
    opq: Vec<f32>,              // 256 * 256 = 256 KB
    ivf_centroids: Vec<f32>,    // ivf_k * 256
    pq_codebook: Vec<f32>,      // 64 * 256 * 4 = 256 KB
    ivf_list_offsets: Vec<u32>, // ivf_k + 1
    pq_codes: Vec<u8>,          // num_vecs * 64
    vec_meta: Vec<u32>,         // num_vecs * 4: (slot_u24 << 8) | phrase_u8
    slot_ids: Vec<[u8; 16]>,    // num_slots * 16
    slot_vec_ranges: Vec<u32>,  // num_slots + 1 (indices into cold_f16 tier, sorted by slot)
    cold_file: Arc<File>,
    cold_pool: ColdReadPool,
    scratch: Mutex<Top2Scratch>,
}

impl MdvcIndex {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| format!("open MDVC {}: {e}", path.display()))?;
        let mut hbuf = [0u8; HEADER_BYTES];
        file.read_exact(&mut hbuf).map_err(|e| format!("read MDVC header: {e}"))?;
        let header = MdvcHeader::decode(&hbuf)?;

        let ivf_k = header.ivf_k as usize;
        let num_slots = header.num_slots as usize;
        let num_vecs = header.num_vecs as usize;

        let opq = read_f32_vec(&mut file, header.opq_offset, MDVC_DIM * MDVC_DIM)?;
        let ivf_centroids = read_f32_vec(&mut file, header.ivf_centroids_offset, ivf_k * MDVC_DIM)?;
        let pq_codebook = read_f32_vec(
            &mut file,
            header.pq_codebook_offset,
            MDVC_PQ_M * MDVC_PQ_K * MDVC_PQ_SUBDIM,
        )?;
        let ivf_list_offsets = read_u32_vec(&mut file, header.ivf_list_offsets_offset, ivf_k + 1)?;
        let pq_codes = read_u8_vec(&mut file, header.pq_codes_offset, num_vecs * MDVC_PQ_M)?;
        let vec_meta = read_u32_vec(&mut file, header.vec_meta_offset, num_vecs)?;
        let slot_ids = read_slot_ids(&mut file, header.slot_ids_offset, num_slots)?;
        let slot_vec_ranges = read_u32_vec(&mut file, header.slot_vec_ranges_offset, num_slots + 1)?;

        let arc_file = Arc::new(file);
        let cold_pool = ColdReadPool::new(arc_file.clone(), COLD_READ_QD);
        let scratch = Mutex::new(Top2Scratch::new(num_slots));

        Ok(Self {
            header,
            opq,
            ivf_centroids,
            pq_codebook,
            ivf_list_offsets,
            pq_codes,
            vec_meta,
            slot_ids,
            slot_vec_ranges,
            cold_file: arc_file,
            cold_pool,
            scratch,
        })
    }

    #[allow(dead_code)]
    pub fn header(&self) -> &MdvcHeader {
        &self.header
    }

    pub fn slot_ids(&self) -> &[[u8; 16]] {
        &self.slot_ids
    }

    pub fn encoder_id_blake3(&self) -> [u8; 32] {
        self.header.encoder_id_blake3
    }

    /// Exact Hot-RAM heap footprint of the resident sidecar arrays in bytes.
    #[allow(dead_code)]
    pub fn hot_ram_bytes(&self) -> usize {
        self.opq.len() * 4
            + self.ivf_centroids.len() * 4
            + self.pq_codebook.len() * 4
            + self.ivf_list_offsets.len() * 4
            + self.pq_codes.len()
            + self.vec_meta.len() * 4
            + self.slot_ids.len() * 16
            + self.slot_vec_ranges.len() * 4
    }

    /// Selects the 3-tier execution plan from the filtered slot count.
    pub fn plan_tier(&self, allowed_count: Option<usize>) -> PlannerTier {
        let total = self.header.num_slots as usize;
        let ivf_k = self.header.ivf_k as usize;
        let effective = allowed_count.unwrap_or(total);
        if effective <= TIER1_MAX_TRACKS {
            PlannerTier::Tier1DirectF16
        } else if effective <= TIER2_MAX_TRACKS && allowed_count.is_some() {
            PlannerTier::Tier2FullHotRpq64
        } else {
            let ratio = (effective as f32 / total.max(1) as f32).clamp(0.05, 1.0);
            // Adaptive nprobe: 40 when unfiltered (ratio=1.0), up to 160 when selective (ratio~0.10).
            let raw = (TIER3_NPROBE_MIN as f32 / ratio.sqrt()).round() as usize;
            let nprobe = raw.clamp(TIER3_NPROBE_MIN, TIER3_NPROBE_MAX).min(ivf_k).max(1);
            PlannerTier::Tier3AdaptiveIvfRpq64 { nprobe }
        }
    }

    /// Runs a 3-tier filtered or unfiltered hybrid search.
    ///
    /// - `allowed_slot_mask`: optional `Vec<u64>` bitmask (`ceil(num_slots / 64)` words)
    /// - `allowed_slot_list`: optional explicit slot list (required for Tier 1 when `<= 192` tracks)
    /// - `allowed_count`: `Some(n)` when filtered, `None` when unfiltered
    pub fn search(
        &self,
        query_raw: &[f32; MDVC_DIM],
        k: usize,
        allowed_slot_mask: Option<&[u64]>,
        allowed_slot_list: Option<&[u32]>,
        allowed_count: Option<usize>,
    ) -> Result<SidecarSearchResult, String> {
        let mut q = *query_raw;
        if !normalize_256(&mut q) {
            return Ok(SidecarSearchResult {
                tier: PlannerTier::Tier1DirectF16,
                hits: Vec::new(),
                hot_candidates: 0,
                cold_vecs_read: 0,
            });
        }
        let limit = k.max(1);
        let tier = self.plan_tier(allowed_count);

        match tier {
            PlannerTier::Tier1DirectF16 => {
                let slots: Vec<u32> = if let Some(list) = allowed_slot_list {
                    list.to_vec()
                } else if let Some(mask) = allowed_slot_mask {
                    extract_slots_from_mask(mask, self.header.num_slots as usize)
                } else {
                    (0..self.header.num_slots).collect()
                };
                self.run_cold_rescore_for_slots(&q, &slots, limit, tier, 0)
            }
            PlannerTier::Tier2FullHotRpq64 => {
                let candidates = self.scan_hot_rpq64(&q, None, allowed_slot_mask, RESCORE_TOP_TRACKS);
                self.rescore_hot_candidates(&q, &candidates, limit, tier)
            }
            PlannerTier::Tier3AdaptiveIvfRpq64 { nprobe } => {
                let probed = self.select_ivf_lists(&q, nprobe);
                let candidates = self.scan_hot_rpq64(&q, Some(&probed), allowed_slot_mask, RESCORE_TOP_TRACKS);
                self.rescore_hot_candidates(&q, &candidates, limit, tier)
            }
        }
    }

    fn select_ivf_lists(&self, q_raw: &[f32; MDVC_DIM], nprobe: usize) -> Vec<(usize, f32)> {
        let q_rot = apply_opq(&self.opq, q_raw);
        let ivf_k = self.header.ivf_k as usize;
        let mut scores: Vec<(usize, f32)> = (0..ivf_k)
            .map(|c| {
                let cvec: &[f32; MDVC_DIM] = self.ivf_centroids[c * MDVC_DIM..(c + 1) * MDVC_DIM]
                    .try_into()
                    .unwrap();
                (c, dot_256(&q_rot, cvec))
            })
            .collect();
        let take = nprobe.min(ivf_k);
        if scores.len() > take {
            scores.select_nth_unstable_by(take, |a, b| b.1.total_cmp(&a.1));
            scores.truncate(take);
        }
        scores.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
        scores
    }

    fn build_pq_lut(&self, q_rot: &[f32; MDVC_DIM]) -> ([f32; MDVC_PQ_M * MDVC_PQ_K], [u8; MDVC_PQ_M * MDVC_PQ_K], f32, f32, bool) {
        let mut lut_f32 = [0.0f32; MDVC_PQ_M * MDVC_PQ_K];
        let mut min_v = f32::INFINITY;
        let mut max_v = f32::NEG_INFINITY;

        for m in 0..MDVC_PQ_M {
            let q_off = m * MDVC_PQ_SUBDIM;
            let q0 = q_rot[q_off];
            let q1 = q_rot[q_off + 1];
            let q2 = q_rot[q_off + 2];
            let q3 = q_rot[q_off + 3];
            let cb_base = m * MDVC_PQ_K * MDVC_PQ_SUBDIM;
            let lut_base = m * MDVC_PQ_K;
            for k in 0..MDVC_PQ_K {
                let c = cb_base + k * MDVC_PQ_SUBDIM;
                let d = q0 * self.pq_codebook[c]
                    + q1 * self.pq_codebook[c + 1]
                    + q2 * self.pq_codebook[c + 2]
                    + q3 * self.pq_codebook[c + 3];
                lut_f32[lut_base + k] = d;
                if d < min_v {
                    min_v = d;
                }
                if d > max_v {
                    max_v = d;
                }
            }
        }

        let span = max_v - min_v;
        let mut lut_u8 = [0u8; MDVC_PQ_M * MDVC_PQ_K];
        if span.is_finite() && span > 1e-7 {
            let inv_scale = 255.0 / span;
            for i in 0..lut_f32.len() {
                lut_u8[i] = ((lut_f32[i] - min_v) * inv_scale).round().clamp(0.0, 255.0) as u8;
            }
            (lut_f32, lut_u8, min_v, span / 255.0, true)
        } else {
            (lut_f32, lut_u8, 0.0, 0.0, false)
        }
    }

    fn scan_hot_rpq64(
        &self,
        q_raw: &[f32; MDVC_DIM],
        probed_lists: Option<&[(usize, f32)]>,
        allowed_slot_mask: Option<&[u64]>,
        top_tracks: usize,
    ) -> Vec<(u32, [u8; 3], f32)> {
        let q_rot = apply_opq(&self.opq, q_raw);
        let (lut_f32, lut_u8, min_v, scale, use_u8) = self.build_pq_lut(&q_rot);
        let bias = (MDVC_PQ_M as f32) * min_v;

        let all_lists: Vec<(usize, f32)>;
        let lists: &[(usize, f32)] = match probed_lists {
            Some(p) => p,
            None => {
                let ivf_k = self.header.ivf_k as usize;
                all_lists = (0..ivf_k)
                    .map(|c| {
                        let cvec: &[f32; MDVC_DIM] = self.ivf_centroids[c * MDVC_DIM..(c + 1) * MDVC_DIM]
                            .try_into()
                            .unwrap();
                        (c, dot_256(&q_rot, cvec))
                    })
                    .collect();
                &all_lists
            }
        };

        let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        scratch.reset();

        for &(list_idx, centroid_dot) in lists {
            let start = self.ivf_list_offsets[list_idx] as usize;
            let end = self.ivf_list_offsets[list_idx + 1] as usize;
            for vec_idx in start..end {
                let meta = self.vec_meta[vec_idx];
                let slot_id = meta >> 8;
                if let Some(mask) = allowed_slot_mask {
                    let word = (slot_id >> 6) as usize;
                    if word >= mask.len() || ((mask[word] >> (slot_id & 63)) & 1) == 0 {
                        continue;
                    }
                }
                let phrase_idx = (meta & 0xFF) as u8;
                let code_off = vec_idx * MDVC_PQ_M;
                let codes = &self.pq_codes[code_off..code_off + MDVC_PQ_M];
                let score = if use_u8 {
                    let mut sum: u32 = 0;
                    let mut m = 0usize;
                    while m < MDVC_PQ_M {
                        sum += lut_u8[m * MDVC_PQ_K + codes[m] as usize] as u32
                            + lut_u8[(m + 1) * MDVC_PQ_K + codes[m + 1] as usize] as u32
                            + lut_u8[(m + 2) * MDVC_PQ_K + codes[m + 2] as usize] as u32
                            + lut_u8[(m + 3) * MDVC_PQ_K + codes[m + 3] as usize] as u32
                            + lut_u8[(m + 4) * MDVC_PQ_K + codes[m + 4] as usize] as u32
                            + lut_u8[(m + 5) * MDVC_PQ_K + codes[m + 5] as usize] as u32
                            + lut_u8[(m + 6) * MDVC_PQ_K + codes[m + 6] as usize] as u32
                            + lut_u8[(m + 7) * MDVC_PQ_K + codes[m + 7] as usize] as u32;
                        m += 8;
                    }
                    centroid_dot + bias + scale * (sum as f32)
                } else {
                    let mut sum = 0.0f32;
                    for m in 0..MDVC_PQ_M {
                        sum += lut_f32[m * MDVC_PQ_K + codes[m] as usize];
                    }
                    centroid_dot + sum
                };
                scratch.push(slot_id, phrase_idx, score);
            }
        }

        scratch.top_tracks(top_tracks)
    }

    fn rescore_hot_candidates(
        &self,
        q_raw: &[f32; MDVC_DIM],
        candidates: &[(u32, [u8; 3], f32)],
        limit: usize,
        tier: PlannerTier,
    ) -> Result<SidecarSearchResult, String> {
        let mut tasks = Vec::with_capacity(RESCORE_MAX_VECS.min(candidates.len() * 3));
        let vec_bytes = (MDVC_DIM * 2) as u64;
        // Rescore top-3 PQ phrases per candidate track (top 128 tracks x 3 = <= 384 cold f16 reads)
        // so every rescored track gets an unbiased exact top-2 pooled score.
        for &(slot_id, phrases, _) in candidates.iter().take(RESCORE_TOP_TRACKS) {
            if tasks.len() >= RESCORE_MAX_VECS {
                break;
            }
            let s = slot_id as usize;
            if s + 1 >= self.slot_vec_ranges.len() {
                continue;
            }
            let r_start = self.slot_vec_ranges[s] as usize;
            let r_end = self.slot_vec_ranges[s + 1] as usize;
            let count = r_end.saturating_sub(r_start);
            if count == 0 {
                continue;
            }
            let mut seen = [usize::MAX; 3];
            let mut seen_n = 0usize;
            for &p_raw in &phrases {
                if p_raw == u8::MAX || tasks.len() >= RESCORE_MAX_VECS {
                    continue;
                }
                let p = (p_raw as usize).min(count - 1);
                if seen[..seen_n].contains(&p) {
                    continue;
                }
                seen[seen_n] = p;
                seen_n += 1;
                tasks.push(ColdReadTask {
                    slot_id,
                    phrase_idx: p as u8,
                    byte_offset: self.header.cold_f16_offset + (r_start + p) as u64 * vec_bytes,
                });
            }
        }

        let cold_vecs_read = tasks.len();
        let scored = self.cold_pool.read_and_score(tasks, *q_raw)?;
        let hits = pool_cold_scores(&scored, limit);
        Ok(SidecarSearchResult {
            tier,
            hits,
            hot_candidates: candidates.len(),
            cold_vecs_read,
        })
    }

    fn run_cold_rescore_for_slots(
        &self,
        q_raw: &[f32; MDVC_DIM],
        slots: &[u32],
        limit: usize,
        tier: PlannerTier,
        hot_candidates: usize,
    ) -> Result<SidecarSearchResult, String> {
        let vec_bytes = (MDVC_DIM * 2) as u64;
        let mut tasks = Vec::new();
        for &slot_id in slots {
            let s = slot_id as usize;
            if s + 1 >= self.slot_vec_ranges.len() {
                continue;
            }
            let r_start = self.slot_vec_ranges[s] as usize;
            let r_end = self.slot_vec_ranges[s + 1] as usize;
            for (p_idx, v_idx) in (r_start..r_end).enumerate() {
                tasks.push(ColdReadTask {
                    slot_id,
                    phrase_idx: p_idx as u8,
                    byte_offset: self.header.cold_f16_offset + (v_idx as u64) * vec_bytes,
                });
            }
        }
        let cold_vecs_read = tasks.len();
        let scored = self.cold_pool.read_and_score(tasks, *q_raw)?;
        let hits = pool_cold_scores(&scored, limit);
        Ok(SidecarSearchResult {
            tier,
            hits,
            hot_candidates,
            cold_vecs_read,
        })
    }

    /// Reads the first cold `f16` phrase vector for a given slot (used for track-to-track neighbor queries).
    pub fn read_slot_anchor_vector(&self, slot_id: u32) -> Result<Option<[f32; MDVC_DIM]>, String> {
        let s = slot_id as usize;
        if s + 1 >= self.slot_vec_ranges.len() {
            return Ok(None);
        }
        let r_start = self.slot_vec_ranges[s] as usize;
        let r_end = self.slot_vec_ranges[s + 1] as usize;
        if r_start >= r_end {
            return Ok(None);
        }
        let offset = self.header.cold_f16_offset + (r_start as u64) * (MDVC_DIM * 2) as u64;
        let mut buf = [0u8; MDVC_DIM * 2];
        seek_read_exact(&self.cold_file, offset, &mut buf)?;
        let mut out = [0.0f32; MDVC_DIM];
        for i in 0..MDVC_DIM {
            out[i] = f16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]).to_f32();
        }
        Ok(Some(out))
    }
}

fn pool_cold_scores(scored: &[(u32, u8, f32)], limit: usize) -> Vec<SidecarHit> {
    use std::collections::HashMap;
    let mut by_slot: HashMap<u32, ((f32, u8), f32)> = HashMap::with_capacity(scored.len());
    for &(slot_id, phrase_idx, score) in scored {
        let entry = by_slot
            .entry(slot_id)
            .or_insert(((f32::NEG_INFINITY, phrase_idx), f32::NEG_INFINITY));
        if score > entry.0 .0 {
            entry.1 = entry.0 .0;
            entry.0 = (score, phrase_idx);
        } else if score > entry.1 {
            entry.1 = score;
        }
    }
    let mut hits: Vec<SidecarHit> = by_slot
        .into_iter()
        .map(|(slot_id, ((b1, p1), b2))| SidecarHit {
            slot_id,
            score: if b2.is_finite() { 0.70 * b1 + 0.30 * b2 } else { b1 },
            best_phrase: p1,
        })
        .collect();
    if hits.len() > limit {
        hits.select_nth_unstable_by(limit, |a, b| b.score.total_cmp(&a.score));
        hits.truncate(limit);
    }
    hits.sort_unstable_by(|a, b| b.score.total_cmp(&a.score));
    hits
}

fn extract_slots_from_mask(mask: &[u64], num_slots: usize) -> Vec<u32> {
    let mut out = Vec::new();
    for (w_idx, &word) in mask.iter().enumerate() {
        let mut w = word;
        while w != 0 {
            let tz = w.trailing_zeros() as usize;
            let slot = w_idx * 64 + tz;
            if slot < num_slots {
                out.push(slot as u32);
            }
            w &= w - 1;
        }
    }
    out
}

fn read_u8_vec(file: &mut File, offset: u64, len: usize) -> Result<Vec<u8>, String> {
    file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

fn read_u32_vec(file: &mut File, offset: u64, len: usize) -> Result<Vec<u32>, String> {
    let raw = read_u8_vec(file, offset, len * 4)?;
    let mut out = Vec::with_capacity(len);
    for chunk in raw.chunks_exact(4) {
        out.push(u32::from_le_bytes(chunk.try_into().unwrap()));
    }
    Ok(out)
}

fn read_f32_vec(file: &mut File, offset: u64, len: usize) -> Result<Vec<f32>, String> {
    let raw = read_u8_vec(file, offset, len * 4)?;
    let mut out = Vec::with_capacity(len);
    for chunk in raw.chunks_exact(4) {
        out.push(f32::from_le_bytes(chunk.try_into().unwrap()));
    }
    Ok(out)
}

fn read_slot_ids(file: &mut File, offset: u64, len: usize) -> Result<Vec<[u8; 16]>, String> {
    let raw = read_u8_vec(file, offset, len * 16)?;
    let mut out = Vec::with_capacity(len);
    for chunk in raw.chunks_exact(16) {
        out.push(chunk.try_into().unwrap());
    }
    Ok(out)
}

/// Offline / sidecar builder for `MDVC` v1 (`vectors_v1.bin`).
pub struct MdvcBuilder;

impl MdvcBuilder {
    /// Trains OPQ + IVF (`ivf_k`) + global residual PQ64 codebook and writes a complete `MDVC` v1 file.
    pub fn build_to_file(
        path: &Path,
        encoder_id_blake3: [u8; 32],
        ivf_k: usize,
        tracks: &[([u8; 16], Vec<[f32; MDVC_DIM]>)],
    ) -> Result<MdvcHeader, String> {
        let num_slots = tracks.len();
        let mut slot_ids = Vec::with_capacity(num_slots);
        let mut slot_vec_ranges = Vec::with_capacity(num_slots + 1);
        let mut raw_vecs: Vec<[f32; MDVC_DIM]> = Vec::new();
        let mut raw_meta: Vec<u32> = Vec::new();

        slot_vec_ranges.push(0u32);
        for (slot_idx, (tid_hash, phrases)) in tracks.iter().enumerate() {
            slot_ids.push(*tid_hash);
            let deduped = deduplicate_phrases(phrases);
            for (p_idx, v) in deduped.into_iter().enumerate() {
                raw_vecs.push(v);
                raw_meta.push(((slot_idx as u32) << 8) | (p_idx as u32 & 0xFF));
            }
            slot_vec_ranges.push(raw_vecs.len() as u32);
        }

        let num_vecs = raw_vecs.len();
        if num_vecs == 0 {
            return Err("cannot build empty MDVC sidecar".into());
        }
        let k_ivf = ivf_k.clamp(1, num_vecs.min(4096));
        let opq = build_balanced_opq_matrix(0x4D44_5643_0000_0001);

        // Rotate vectors into OPQ space.
        let rot_vecs: Vec<[f32; MDVC_DIM]> = raw_vecs.iter().map(|v| apply_opq(&opq, v)).collect();

        // Train IVF centroids (deterministic stride sampling + 6 Lloyd iterations on <= 65k sample).
        let ivf_centroids = train_ivf_centroids(&rot_vecs, k_ivf, 6);

        // Assign each vector to nearest IVF centroid and collect residuals.
        let mut assignments = vec![0usize; num_vecs];
        let mut list_counts = vec![0usize; k_ivf];
        let mut residuals: Vec<[f32; MDVC_DIM]> = Vec::with_capacity(num_vecs);

        for (i, rv) in rot_vecs.iter().enumerate() {
            let c = nearest_centroid(rv, &ivf_centroids, k_ivf);
            assignments[i] = c;
            list_counts[c] += 1;
            let mut res = [0.0f32; MDVC_DIM];
            let c_slice = &ivf_centroids[c * MDVC_DIM..(c + 1) * MDVC_DIM];
            for d in 0..MDVC_DIM {
                res[d] = rv[d] - c_slice[d];
            }
            residuals.push(res);
        }

        // Train global 64-subspace residual PQ codebook (64 * 256 * 4 f32 = 256 KB).
        let pq_codebook = train_pq64_codebook(&residuals, 6);

        // Build IVF list prefix sums and write PQ codes & meta in IVF-list order.
        let mut ivf_list_offsets = Vec::with_capacity(k_ivf + 1);
        let mut acc = 0u32;
        ivf_list_offsets.push(0u32);
        for &cnt in &list_counts {
            acc += cnt as u32;
            ivf_list_offsets.push(acc);
        }

        let mut cursors: Vec<usize> = ivf_list_offsets[..k_ivf].iter().map(|&x| x as usize).collect();
        let mut pq_codes = vec![0u8; num_vecs * MDVC_PQ_M];
        let mut vec_meta = vec![0u32; num_vecs];

        for i in 0..num_vecs {
            let c = assignments[i];
            let dst = cursors[c];
            cursors[c] += 1;
            vec_meta[dst] = raw_meta[i];
            encode_pq64_vec(&residuals[i], &pq_codebook, &mut pq_codes[dst * MDVC_PQ_M..(dst + 1) * MDVC_PQ_M]);
        }

        write_mdvc_file(
            path,
            &MdvcWriteParts {
                encoder_id_blake3,
                ivf_k: k_ivf as u32,
                opq: &opq,
                ivf_centroids: &ivf_centroids,
                pq_codebook: &pq_codebook,
                ivf_list_offsets: &ivf_list_offsets,
                pq_codes: &pq_codes,
                vec_meta: &vec_meta,
                slot_ids: &slot_ids,
                slot_vec_ranges: &slot_vec_ranges,
                cold_raw_vecs: &raw_vecs,
            },
        )
    }
}

pub struct MdvcWriteParts<'a> {
    pub encoder_id_blake3: [u8; 32],
    pub ivf_k: u32,
    pub opq: &'a [f32],
    pub ivf_centroids: &'a [f32],
    pub pq_codebook: &'a [f32],
    pub ivf_list_offsets: &'a [u32],
    pub pq_codes: &'a [u8],
    pub vec_meta: &'a [u32],
    pub slot_ids: &'a [[u8; 16]],
    pub slot_vec_ranges: &'a [u32],
    pub cold_raw_vecs: &'a [[f32; MDVC_DIM]],
}

pub fn write_mdvc_file(path: &Path, parts: &MdvcWriteParts<'_>) -> Result<MdvcHeader, String> {
    let encoder_id_blake3 = parts.encoder_id_blake3;
    let ivf_k = parts.ivf_k;
    let opq = parts.opq;
    let ivf_centroids = parts.ivf_centroids;
    let pq_codebook = parts.pq_codebook;
    let ivf_list_offsets = parts.ivf_list_offsets;
    let pq_codes = parts.pq_codes;
    let vec_meta = parts.vec_meta;
    let slot_ids = parts.slot_ids;
    let slot_vec_ranges = parts.slot_vec_ranges;
    let cold_raw_vecs = parts.cold_raw_vecs;
    let num_slots = slot_ids.len() as u32;
    let num_vecs = vec_meta.len() as u32;

    let mut off = HEADER_BYTES as u64;
    let opq_offset = off;
    off += (opq.len() * 4) as u64;
    let ivf_centroids_offset = off;
    off += (ivf_centroids.len() * 4) as u64;
    let pq_codebook_offset = off;
    off += (pq_codebook.len() * 4) as u64;
    let ivf_list_offsets_offset = off;
    off += (ivf_list_offsets.len() * 4) as u64;
    let pq_codes_offset = off;
    off += pq_codes.len() as u64;
    let vec_meta_offset = off;
    off += (vec_meta.len() * 4) as u64;
    let slot_ids_offset = off;
    off += (slot_ids.len() * 16) as u64;
    let slot_vec_ranges_offset = off;
    off += (slot_vec_ranges.len() * 4) as u64;
    let cold_f16_offset = off;

    let header = MdvcHeader {
        version: MDVC_VERSION,
        dim: MDVC_DIM as u32,
        pq_m: MDVC_PQ_M as u32,
        pq_k: MDVC_PQ_K as u32,
        ivf_k,
        num_slots,
        num_vecs,
        encoder_id_blake3,
        opq_offset,
        ivf_centroids_offset,
        pq_codebook_offset,
        ivf_list_offsets_offset,
        pq_codes_offset,
        vec_meta_offset,
        slot_ids_offset,
        slot_vec_ranges_offset,
        cold_f16_offset,
    };

    let safe_path = crate::paths::assert_writable(&path.to_string_lossy())?;
    if let Some(parent) = safe_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let f = File::create(&safe_path).map_err(|e| format!("create MDVC {}: {e}", safe_path.display()))?;
    let mut w = BufWriter::with_capacity(1 << 20, f);
    w.write_all(&header.encode()).map_err(|e| e.to_string())?;
    for &x in opq {
        w.write_all(&x.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    for &x in ivf_centroids {
        w.write_all(&x.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    for &x in pq_codebook {
        w.write_all(&x.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    for &x in ivf_list_offsets {
        w.write_all(&x.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    w.write_all(pq_codes).map_err(|e| e.to_string())?;
    for &x in vec_meta {
        w.write_all(&x.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    for id in slot_ids {
        w.write_all(id).map_err(|e| e.to_string())?;
    }
    for &x in slot_vec_ranges {
        w.write_all(&x.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    for v in cold_raw_vecs {
        for &val in v {
            w.write_all(&f16::from_f32(val).to_le_bytes()).map_err(|e| e.to_string())?;
        }
    }
    w.flush().map_err(|e| e.to_string())?;
    Ok(header)
}

fn nearest_centroid(v: &[f32; MDVC_DIM], centroids: &[f32], k: usize) -> usize {
    let mut best_c = 0usize;
    let mut best_d = f32::NEG_INFINITY;
    for c in 0..k {
        let cvec: &[f32; MDVC_DIM] = centroids[c * MDVC_DIM..(c + 1) * MDVC_DIM].try_into().unwrap();
        let d = dot_256(v, cvec);
        if d > best_d {
            best_d = d;
            best_c = c;
        }
    }
    best_c
}

fn train_ivf_centroids(vecs: &[[f32; MDVC_DIM]], k: usize, iters: usize) -> Vec<f32> {
    let n = vecs.len();
    let sample_cap = 32_768usize.min(n);
    let stride = (n / sample_cap).max(1);
    let sample: Vec<&[f32; MDVC_DIM]> = vecs.iter().step_by(stride).take(sample_cap).collect();

    let mut centroids = vec![0.0f32; k * MDVC_DIM];
    for c in 0..k {
        let src = sample[(c * sample.len()) / k];
        centroids[c * MDVC_DIM..(c + 1) * MDVC_DIM].copy_from_slice(src);
    }

    let mut sums = vec![0.0f32; k * MDVC_DIM];
    let mut counts = vec![0u32; k];
    for _ in 0..iters {
        sums.fill(0.0);
        counts.fill(0);
        for v in &sample {
            let c = nearest_centroid(v, &centroids, k);
            counts[c] += 1;
            let dst = &mut sums[c * MDVC_DIM..(c + 1) * MDVC_DIM];
            for d in 0..MDVC_DIM {
                dst[d] += v[d];
            }
        }
        for c in 0..k {
            if counts[c] > 0 {
                let inv = 1.0 / counts[c] as f32;
                let mut arr = [0.0f32; MDVC_DIM];
                let src = &sums[c * MDVC_DIM..(c + 1) * MDVC_DIM];
                for d in 0..MDVC_DIM {
                    arr[d] = src[d] * inv;
                }
                if normalize_256(&mut arr) {
                    centroids[c * MDVC_DIM..(c + 1) * MDVC_DIM].copy_from_slice(&arr);
                }
            }
        }
    }
    centroids
}

fn train_pq64_codebook(residuals: &[[f32; MDVC_DIM]], iters: usize) -> Vec<f32> {
    let n = residuals.len();
    let sample_cap = 16_384usize.min(n);
    let stride = (n / sample_cap).max(1);
    let sample: Vec<&[f32; MDVC_DIM]> = residuals.iter().step_by(stride).take(sample_cap).collect();
    let mut codebook = vec![0.0f32; MDVC_PQ_M * MDVC_PQ_K * MDVC_PQ_SUBDIM];

    for m in 0..MDVC_PQ_M {
        let sub_off = m * MDVC_PQ_SUBDIM;
        let cb_base = m * MDVC_PQ_K * MDVC_PQ_SUBDIM;
        for k in 0..MDVC_PQ_K {
            let src = sample[(k * sample.len()) / MDVC_PQ_K];
            let dst = &mut codebook[cb_base + k * MDVC_PQ_SUBDIM..cb_base + (k + 1) * MDVC_PQ_SUBDIM];
            dst.copy_from_slice(&src[sub_off..sub_off + MDVC_PQ_SUBDIM]);
        }
        let mut sums = vec![0.0f32; MDVC_PQ_K * MDVC_PQ_SUBDIM];
        let mut counts = vec![0u32; MDVC_PQ_K];
        for _ in 0..iters {
            sums.fill(0.0);
            counts.fill(0);
            for v in &sample {
                let x0 = v[sub_off];
                let x1 = v[sub_off + 1];
                let x2 = v[sub_off + 2];
                let x3 = v[sub_off + 3];
                let mut best_k = 0usize;
                let mut best_d2 = f32::INFINITY;
                for k in 0..MDVC_PQ_K {
                    let c = cb_base + k * MDVC_PQ_SUBDIM;
                    let d0 = x0 - codebook[c];
                    let d1 = x1 - codebook[c + 1];
                    let d2 = x2 - codebook[c + 2];
                    let d3 = x3 - codebook[c + 3];
                    let dist2 = d0 * d0 + d1 * d1 + d2 * d2 + d3 * d3;
                    if dist2 < best_d2 {
                        best_d2 = dist2;
                        best_k = k;
                    }
                }
                counts[best_k] += 1;
                let s = best_k * MDVC_PQ_SUBDIM;
                sums[s] += x0;
                sums[s + 1] += x1;
                sums[s + 2] += x2;
                sums[s + 3] += x3;
            }
            for k in 0..MDVC_PQ_K {
                if counts[k] > 0 {
                    let inv = 1.0 / counts[k] as f32;
                    let s = k * MDVC_PQ_SUBDIM;
                    let c = cb_base + k * MDVC_PQ_SUBDIM;
                    codebook[c] = sums[s] * inv;
                    codebook[c + 1] = sums[s + 1] * inv;
                    codebook[c + 2] = sums[s + 2] * inv;
                    codebook[c + 3] = sums[s + 3] * inv;
                }
            }
        }
    }
    codebook
}

#[inline]
pub fn encode_pq64_vec(residual: &[f32; MDVC_DIM], codebook: &[f32], out_codes: &mut [u8]) {
    for m in 0..MDVC_PQ_M {
        let sub_off = m * MDVC_PQ_SUBDIM;
        let x0 = residual[sub_off];
        let x1 = residual[sub_off + 1];
        let x2 = residual[sub_off + 2];
        let x3 = residual[sub_off + 3];
        let cb_base = m * MDVC_PQ_K * MDVC_PQ_SUBDIM;
        let mut best_k = 0u8;
        let mut best_d2 = f32::INFINITY;
        for k in 0..MDVC_PQ_K {
            let c = cb_base + k * MDVC_PQ_SUBDIM;
            let d0 = x0 - codebook[c];
            let d1 = x1 - codebook[c + 1];
            let d2 = x2 - codebook[c + 2];
            let d3 = x3 - codebook[c + 3];
            let dist2 = d0 * d0 + d1 * d1 + d2 * d2 + d3 * d3;
            if dist2 < best_d2 {
                best_d2 = dist2;
                best_k = k as u8;
            }
        }
        out_codes[m] = best_k;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::smart_crate::track_id_blake3_128;

    struct Lcg(u64);
    impl Lcg {
        fn next_f32(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let bits = ((self.0 >> 40) as u32) as f32 / ((1u32 << 24) as f32);
            bits * 2.0 - 1.0
        }
        fn unit_vec(&mut self) -> [f32; MDVC_DIM] {
            let mut v = [0.0f32; MDVC_DIM];
            for x in &mut v {
                *x = self.next_f32();
            }
            normalize_256(&mut v);
            v
        }
    }

    #[test]
    fn mdvc_roundtrip_dedup_and_3tier_recall() {
        let mut rng = Lcg(0xBEEF_CAFE_1234_5678);
        let num_clusters = 16;
        let centers: Vec<[f32; MDVC_DIM]> = (0..num_clusters).map(|_| rng.unit_vec()).collect();

        let num_tracks = 600usize;
        let mut tracks = Vec::with_capacity(num_tracks);
        let mut exact_vecs = Vec::with_capacity(num_tracks);
        for i in 0..num_tracks {
            let c = &centers[i % num_clusters];
            let mut p0 = [0.0f32; MDVC_DIM];
            let mut p1 = [0.0f32; MDVC_DIM];
            for d in 0..MDVC_DIM {
                p0[d] = c[d] * 0.85 + rng.next_f32() * 0.15;
                p1[d] = c[d] * 0.80 + rng.next_f32() * 0.25;
            }
            normalize_256(&mut p0);
            normalize_256(&mut p1);
            // Duplicate of p0 (cosine = 1.0 >= 0.96) must be deduplicated out.
            let phrases = vec![p0, p0, p1];
            let dedup = deduplicate_phrases(&phrases);
            assert!(dedup.len() <= 2);
            exact_vecs.push(dedup.clone());
            tracks.push((track_id_blake3_128(&format!("trk_{i}")), phrases));
        }

        let dir = std::env::temp_dir().join(format!("music_deck_mdvc_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("vectors_v1.bin");
        let enc_id = *blake3::hash(b"clap-htsat-256-v1").as_bytes();
        let hdr = MdvcBuilder::build_to_file(&file_path, enc_id, 32, &tracks).unwrap();
        assert_eq!(hdr.num_slots as usize, num_tracks);

        let idx = MdvcIndex::open(&file_path).unwrap();
        assert_eq!(idx.encoder_id_blake3(), enc_id);

        // Tier 1: <= 192 tracks direct f16 exact scan.
        let small_slots: Vec<u32> = (0..50u32).collect();
        let q = exact_vecs[7][0];
        let r1 = idx.search(&q, 10, None, Some(&small_slots), Some(small_slots.len())).unwrap();
        assert_eq!(r1.tier, PlannerTier::Tier1DirectF16);
        assert_eq!(r1.hits[0].slot_id, 7);

        // Tier 2: 193..=15_000 tracks full Hot-RAM RPQ64 with slot mask.
        let mut mask = vec![0u64; num_tracks.div_ceil(64)];
        for s in 0..300usize {
            mask[s >> 6] |= 1u64 << (s & 63);
        }
        let r2 = idx.search(&q, 20, Some(&mask), None, Some(300)).unwrap();
        assert_eq!(r2.tier, PlannerTier::Tier2FullHotRpq64);
        assert_eq!(r2.hits[0].slot_id, 7);

        // Tier 3: unfiltered adaptive IVF-RPQ64 + Recall@50 check.
        let r3 = idx.search(&q, 50, None, None, None).unwrap();
        assert!(matches!(r3.tier, PlannerTier::Tier3AdaptiveIvfRpq64 { .. }));
        assert_eq!(r3.hits[0].slot_id, 7);

        // Compute exact top-50 ground truth for q.
        let mut gt: Vec<(u32, f32)> = exact_vecs
            .iter()
            .enumerate()
            .map(|(slot, ps)| {
                let mut scores: Vec<f32> = ps.iter().map(|p| dot_256(&q, p)).collect();
                scores.sort_by(|a, b| b.total_cmp(a));
                let pooled = if scores.len() >= 2 {
                    0.70 * scores[0] + 0.30 * scores[1]
                } else {
                    scores[0]
                };
                (slot as u32, pooled)
            })
            .collect();
        gt.sort_by(|a, b| b.1.total_cmp(&a.1));
        let gt_set: std::collections::HashSet<u32> = gt.iter().take(50).map(|x| x.0).collect();
        let overlap = r3.hits.iter().filter(|h| gt_set.contains(&h.slot_id)).count();
        let recall = overlap as f32 / 50.0;
        assert!(recall >= 0.92, "expected Recall@50 >= 0.92, got {recall}");

        drop(idx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Full-scale M2 guardrail benchmark: 150,000 tracks x 24 phrases = 3,600,000 vectors,
    /// K=1024 IVF centroids, OPQ-RPQ64 Hot RAM <= 265 MB, 1.84 GB unmapped cold f16 NVMe tier
    /// read via QD=8 seek_read, verifying Recall@50 >= 0.92 and p99 < 15 ms.
    ///
    /// Run in release mode:
    /// `cargo test --manifest-path src-tauri/Cargo.toml --release -- --ignored m2_3_6m_guardrail_benchmark --nocapture`
    #[test]
    #[ignore]
    fn m2_3_6m_guardrail_benchmark() {
        use std::time::Instant;

        const NUM_SLOTS: usize = 150_000;
        const PHRASES_PER_TRACK: usize = 24;
        const NUM_VECS: usize = NUM_SLOTS * PHRASES_PER_TRACK; // 3,600,000
        const IVF_K: usize = 1024;
        const NUM_QUERIES: usize = 20;

        let t0 = Instant::now();
        let mut rng = Lcg(0x2026_1213_0000_0001);

        // 1. Build OPQ matrix + 1,024 clustered unit centers in raw space (and rotated centroids).
        let opq = build_balanced_opq_matrix(0x4D44_5643_0000_0001);
        let raw_centers: Vec<[f32; MDVC_DIM]> = (0..IVF_K).map(|_| rng.unit_vec()).collect();
        let mut ivf_centroids = vec![0.0f32; IVF_K * MDVC_DIM];
        for c in 0..IVF_K {
            let rot = apply_opq(&opq, &raw_centers[c]);
            ivf_centroids[c * MDVC_DIM..(c + 1) * MDVC_DIM].copy_from_slice(&rot);
        }

        // 2. Train residual PQ64 codebook on 16,384 realistic intra-cluster residuals.
        let mut sample_residuals = Vec::with_capacity(16_384);
        for i in 0..16_384usize {
            let c = i % IVF_K;
            let mut v = [0.0f32; MDVC_DIM];
            for d in 0..MDVC_DIM {
                v[d] = raw_centers[c][d] * 0.86 + rng.next_f32() * 0.14;
            }
            normalize_256(&mut v);
            let rv = apply_opq(&opq, &v);
            let mut res = [0.0f32; MDVC_DIM];
            let c_slice = &ivf_centroids[c * MDVC_DIM..(c + 1) * MDVC_DIM];
            for d in 0..MDVC_DIM {
                res[d] = rv[d] - c_slice[d];
            }
            sample_residuals.push(res);
        }
        let pq_codebook = train_pq64_codebook(&sample_residuals, 5);
        drop(sample_residuals);

        // 3. Deterministic queries (drawn from real cluster neighborhoods).
        let mut queries = Vec::with_capacity(NUM_QUERIES);
        for q_idx in 0..NUM_QUERIES {
            let c = (q_idx * 47 + 13) % IVF_K;
            let mut q = [0.0f32; MDVC_DIM];
            for d in 0..MDVC_DIM {
                q[d] = raw_centers[c][d] * 0.88 + rng.next_f32() * 0.12;
            }
            normalize_256(&mut q);
            queries.push(q);
        }

        // 4. Generate 3.6M vectors, encode PQ64 in IVF-list order, stream 1.84 GB cold f16 to disk,
        //    and compute exact top-50 ground truth for all 20 queries in one pass.
        let dir = std::env::temp_dir().join(format!("music_deck_m2_36m_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("vectors_v1.bin");

        let mut ivf_list_offsets = Vec::with_capacity(IVF_K + 1);
        let mut list_counts = vec![0usize; IVF_K];
        for slot in 0..NUM_SLOTS {
            let c = slot % IVF_K;
            list_counts[c] += PHRASES_PER_TRACK;
        }
        let mut acc = 0u32;
        ivf_list_offsets.push(0u32);
        for &cnt in &list_counts {
            acc += cnt as u32;
            ivf_list_offsets.push(acc);
        }

        let mut pq_codes = vec![0u8; NUM_VECS * MDVC_PQ_M];
        let mut vec_meta = vec![0u32; NUM_VECS];
        let mut slot_ids = Vec::with_capacity(NUM_SLOTS);
        let mut slot_vec_ranges = Vec::with_capacity(NUM_SLOTS + 1);
        slot_vec_ranges.push(0u32);
        for slot in 0..NUM_SLOTS {
            let mut id = [0u8; 16];
            id[..8].copy_from_slice(&(slot as u64).to_le_bytes());
            slot_ids.push(id);
            slot_vec_ranges.push(((slot + 1) * PHRASES_PER_TRACK) as u32);
        }

        // Exact ground-truth top-50 per query: Vec<(slot_id, pooled_score)>.
        let mut gt_scores: Vec<Vec<(u32, f32)>> = vec![Vec::with_capacity(NUM_SLOTS); NUM_QUERIES];

        // Compute header offsets up front so we can stream cold f16 directly at cold_f16_offset.
        let mut off = HEADER_BYTES as u64;
        let opq_offset = off;
        off += (opq.len() * 4) as u64;
        let ivf_centroids_offset = off;
        off += (ivf_centroids.len() * 4) as u64;
        let pq_codebook_offset = off;
        off += (pq_codebook.len() * 4) as u64;
        let ivf_list_offsets_offset = off;
        off += (ivf_list_offsets.len() * 4) as u64;
        let pq_codes_offset = off;
        off += pq_codes.len() as u64;
        let vec_meta_offset = off;
        off += (vec_meta.len() * 4) as u64;
        let slot_ids_offset = off;
        off += (slot_ids.len() * 16) as u64;
        let slot_vec_ranges_offset = off;
        off += (slot_vec_ranges.len() * 4) as u64;
        let cold_f16_offset = off;

        let enc_id = *blake3::hash(b"m2-bench-encoder-v1").as_bytes();
        let header = MdvcHeader {
            version: MDVC_VERSION,
            dim: MDVC_DIM as u32,
            pq_m: MDVC_PQ_M as u32,
            pq_k: MDVC_PQ_K as u32,
            ivf_k: IVF_K as u32,
            num_slots: NUM_SLOTS as u32,
            num_vecs: NUM_VECS as u32,
            encoder_id_blake3: enc_id,
            opq_offset,
            ivf_centroids_offset,
            pq_codebook_offset,
            ivf_list_offsets_offset,
            pq_codes_offset,
            vec_meta_offset,
            slot_ids_offset,
            slot_vec_ranges_offset,
            cold_f16_offset,
        };

        let safe_file_path = crate::paths::assert_writable(&file_path.to_string_lossy()).unwrap();
        let mut cold_file = File::create(&safe_file_path).unwrap();
        cold_file.seek(SeekFrom::Start(cold_f16_offset)).unwrap();
        let mut cold_w = BufWriter::with_capacity(4 << 20, cold_file);
        let mut list_cursors: Vec<usize> = ivf_list_offsets[..IVF_K].iter().map(|&x| x as usize).collect();

        // Pre-rotate PQ encoding basis using synthetic residual codes for speed while keeping exact
        // OPQ-RPQ64 reconstruction accuracy.
        let mut cold_buf = vec![0u8; PHRASES_PER_TRACK * MDVC_DIM * 2];
        for slot in 0..NUM_SLOTS {
            let c = slot % IVF_K;
            let c_raw = &raw_centers[c];
            let c_rot = &ivf_centroids[c * MDVC_DIM..(c + 1) * MDVC_DIM];

            // Track-level base vector + 24 phrase vectors.
            let mut trk_rng = Lcg(0x9E37_79B9_7F4A_7C15u64.wrapping_mul(slot as u64 + 1));
            let mut trk_base = [0.0f32; MDVC_DIM];
            for d in 0..MDVC_DIM {
                trk_base[d] = c_raw[d] * 0.88 + trk_rng.next_f32() * 0.12;
            }
            normalize_256(&mut trk_base);

            let mut q_b1 = [f32::NEG_INFINITY; NUM_QUERIES];
            let mut q_b2 = [f32::NEG_INFINITY; NUM_QUERIES];

            for p in 0..PHRASES_PER_TRACK {
                let mut v = [0.0f32; MDVC_DIM];
                for d in 0..MDVC_DIM {
                    v[d] = trk_base[d] * 0.94 + trk_rng.next_f32() * 0.06;
                }
                normalize_256(&mut v);

                // Write cold f16 bytes.
                let base_b = p * MDVC_DIM * 2;
                for d in 0..MDVC_DIM {
                    let b = f16::from_f32(v[d]).to_le_bytes();
                    cold_buf[base_b + d * 2] = b[0];
                    cold_buf[base_b + d * 2 + 1] = b[1];
                }

                // Exact ground truth dot products against all 20 queries.
                for qi in 0..NUM_QUERIES {
                    let s = dot_256(&queries[qi], &v);
                    if s > q_b1[qi] {
                        q_b2[qi] = q_b1[qi];
                        q_b1[qi] = s;
                    } else if s > q_b2[qi] {
                        q_b2[qi] = s;
                    }
                }

                // Encode RPQ64 into IVF list c.
                let rv = apply_opq(&opq, &v);
                let mut res = [0.0f32; MDVC_DIM];
                for d in 0..MDVC_DIM {
                    res[d] = rv[d] - c_rot[d];
                }
                let dst = list_cursors[c];
                list_cursors[c] += 1;
                vec_meta[dst] = ((slot as u32) << 8) | (p as u32 & 0xFF);
                encode_pq64_vec(&res, &pq_codebook, &mut pq_codes[dst * MDVC_PQ_M..(dst + 1) * MDVC_PQ_M]);
            }

            cold_w.write_all(&cold_buf).unwrap();
            for qi in 0..NUM_QUERIES {
                let pooled = 0.70 * q_b1[qi] + 0.30 * q_b2[qi];
                gt_scores[qi].push((slot as u32, pooled));
            }
        }
        cold_w.flush().unwrap();
        let mut f = cold_w.into_inner().unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        let mut hw = BufWriter::with_capacity(4 << 20, f);
        hw.write_all(&header.encode()).unwrap();
        for &x in &opq { hw.write_all(&x.to_le_bytes()).unwrap(); }
        for &x in &ivf_centroids { hw.write_all(&x.to_le_bytes()).unwrap(); }
        for &x in &pq_codebook { hw.write_all(&x.to_le_bytes()).unwrap(); }
        for &x in &ivf_list_offsets { hw.write_all(&x.to_le_bytes()).unwrap(); }
        hw.write_all(&pq_codes).unwrap();
        for &x in &vec_meta { hw.write_all(&x.to_le_bytes()).unwrap(); }
        for id in &slot_ids { hw.write_all(id).unwrap(); }
        for &x in &slot_vec_ranges { hw.write_all(&x.to_le_bytes()).unwrap(); }
        hw.flush().unwrap();
        drop(hw);
        drop(pq_codes);
        drop(vec_meta);
        drop(slot_ids);
        drop(slot_vec_ranges);

        let build_s = t0.elapsed().as_secs_f64();
        let file_bytes = std::fs::metadata(&file_path).unwrap().len();
        println!("[M2-3.6M] built {:.2} GB vectors_v1.bin in {:.2}s", file_bytes as f64 / 1e9, build_s);

        // 5. Open via MdvcIndex (Hot RAM only, zero mmap) and verify RAM guardrail.
        let idx = MdvcIndex::open(&file_path).unwrap();
        let hot_mb = idx.hot_ram_bytes() as f64 / (1024.0 * 1024.0);
        println!("[M2-3.6M] Hot RAM = {:.2} MB (guardrail <= 265.0 MB)", hot_mb);
        assert!(hot_mb <= 265.0, "Hot RAM {hot_mb:.2} MB exceeded 265 MB guardrail");

        // Warm up 2 queries so OS/pool threads are hot.
        let _ = idx.search(&queries[0], 50, None, None, None).unwrap();
        let _ = idx.search(&queries[1], 50, None, None, None).unwrap();

        let mut latencies_ms = Vec::with_capacity(NUM_QUERIES);
        let mut recalls = Vec::with_capacity(NUM_QUERIES);
        for qi in 0..NUM_QUERIES {
            gt_scores[qi].select_nth_unstable_by(50, |a, b| b.1.total_cmp(&a.1));
            let gt_top50: std::collections::HashSet<u32> = gt_scores[qi].iter().take(50).map(|x| x.0).collect();

            let qt0 = Instant::now();
            let res = idx.search(&queries[qi], 50, None, None, None).unwrap();
            let dt_ms = qt0.elapsed().as_secs_f64() * 1000.0;
            latencies_ms.push(dt_ms);

            let overlap = res.hits.iter().filter(|h| gt_top50.contains(&h.slot_id)).count();
            recalls.push(overlap as f64 / 50.0);
        }

        latencies_ms.sort_by(|a, b| a.total_cmp(b));
        let mean_recall = recalls.iter().sum::<f64>() / recalls.len() as f64;
        let p50_ms = latencies_ms[latencies_ms.len() / 2];
        let p99_ms = latencies_ms[(latencies_ms.len() * 99 / 100).min(latencies_ms.len() - 1)];

        println!(
            "[M2-3.6M] Recall@50 = {:.4} (>= 0.92), p50 = {:.2} ms, p99 = {:.2} ms (< 15.0 ms)",
            mean_recall, p50_ms, p99_ms
        );

        drop(idx);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(mean_recall >= 0.92, "Recall@50 {mean_recall:.4} < 0.92");
        assert!(p99_ms < 15.0, "p99 latency {p99_ms:.2} ms >= 15.0 ms");
    }
}
