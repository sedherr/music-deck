//! Dedicated non-RT `symphonia` decode worker pushing left-justified `i32` PCM into an `rtrb` ring.
//!
//! Keeps all file I/O, demuxing, and codec decoding completely off the audio actor's RT render loop.
//! On every track load or seek, a fresh SPSC `(Producer<i32>, Consumer<i32>)` pair is allocated on the
//! control plane so the RT consumer never observes stale samples from a prior track or pre-seek head.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rtrb::{Consumer, Producer, RingBuffer};

use super::decoder::TrackDecoder;

/// ~10.92 seconds of stereo PCM at 48 kHz (4 MB) baseline; scales up with sample rate
/// via [`decode_ring_samples_for`] so 7.8s neural stem lookahead never starves at 88.2–192 kHz.
pub const DECODE_RING_SAMPLES: usize = 1 << 20;
const DECODE_RING_MAX_SAMPLES: usize = 1 << 23; // 32 MB cap (192 kHz stereo = ~21.8 s)
const STEM_TEE_RING_MAX_SAMPLES: usize = 1 << 24; // 64 MB cap so stem tee always has >=12 s slack over master ring
const DECODE_CHUNK_FRAMES: usize = 2048;

/// Computes a ring capacity holding at least ~12 seconds of interleaved PCM at `sample_rate`
/// and `channels` (never smaller than [`DECODE_RING_SAMPLES`], capped at 32 MB).
pub fn decode_ring_samples_for(sample_rate: u32, channels: usize) -> usize {
    let sr = sample_rate.max(44_100) as usize;
    let ch = channels.max(1);
    let target = sr.saturating_mul(ch).saturating_mul(12);
    let rounded = (target.saturating_add(4095) / 4096).saturating_mul(4096);
    rounded.clamp(DECODE_RING_SAMPLES, DECODE_RING_MAX_SAMPLES)
}

/// Computes the stem-tee ring capacity: strictly 2x the master decode ring (up to 64 MB) so
/// cold-start ONNX model loading (~4 s) + first 7.8 s chunk inference never overflows the tee
/// while playback drains the master ring at 1x realtime.
pub fn stem_tee_ring_samples_for(sample_rate: u32, channels: usize) -> usize {
    decode_ring_samples_for(sample_rate, channels)
        .saturating_mul(2)
        .min(STEM_TEE_RING_MAX_SAMPLES)
}

pub struct DecodeStream {
    pub epoch: u64,
    pub start_frame: u64,
    pub cons: Consumer<i32>,
    pub stem_cons: Option<Consumer<i32>>,
    pub dropped_stem_frames: Arc<AtomicU64>,
    pub eof: Arc<AtomicBool>,
    err: Arc<Mutex<Option<String>>>,
}

impl DecodeStream {
    pub fn is_eof(&self) -> bool {
        self.eof.load(Ordering::Acquire)
    }

    pub fn take_error(&self) -> Option<String> {
        self.err.lock().ok().and_then(|mut g| g.take())
    }

    /// Control-plane prefill helper (called only on `Load`/`Seek`, never inside `render_step`).
    pub fn wait_prefill(&self, min_samples: usize, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.cons.slots() < min_samples && !self.is_eof() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

enum DecodeCmd {
    Attach {
        dec: TrackDecoder,
        out_channels: usize,
        prod: Producer<i32>,
        stem_prod: Option<Producer<i32>>,
        dropped_stem_frames: Arc<AtomicU64>,
        eof: Arc<AtomicBool>,
        err: Arc<Mutex<Option<String>>>,
    },
    Seek {
        frame: u64,
        out_channels: usize,
        prod: Producer<i32>,
        stem_prod: Option<Producer<i32>>,
        dropped_stem_frames: Arc<AtomicU64>,
        eof: Arc<AtomicBool>,
        err: Arc<Mutex<Option<String>>>,
    },
    Stop,
    Shutdown,
}

pub struct DecodeWorker {
    tx: Sender<DecodeCmd>,
    epoch: AtomicU64,
    handle: Option<JoinHandle<()>>,
}

impl DecodeWorker {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel::<DecodeCmd>();
        let handle = thread::Builder::new()
            .name("decode-worker".into())
            .spawn(move || worker_loop(rx))
            .expect("spawn decode worker");
        Self { tx, epoch: AtomicU64::new(0), handle: Some(handle) }
    }

    pub fn attach(&self, dec: TrackDecoder, out_channels: usize) -> DecodeStream {
        self.attach_with_tee(dec, out_channels, false)
    }

    pub fn attach_with_tee(&self, dec: TrackDecoder, out_channels: usize, enable_stem_tee: bool) -> DecodeStream {
        self.attach_with_tee_prefill(dec, out_channels, enable_stem_tee, &[])
    }

    pub fn attach_with_tee_prefill(
        &self,
        dec: TrackDecoder,
        out_channels: usize,
        enable_stem_tee: bool,
        prefill: &[i32],
    ) -> DecodeStream {
        let epoch = self.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let cap = decode_ring_samples_for(dec.sample_rate, out_channels);
        let (prod, cons) = RingBuffer::<i32>::new(cap);
        let dropped_stem_frames = Arc::new(AtomicU64::new(0));
        let (stem_prod, stem_cons) = if enable_stem_tee {
            let stem_cap = stem_tee_ring_samples_for(dec.sample_rate, out_channels);
            let (mut sp, sc) = RingBuffer::<i32>::new(stem_cap);
            if !prefill.is_empty() {
                let mut opt_sp = Some(sp);
                tee_to_stem(&mut opt_sp, &dropped_stem_frames, out_channels, prefill);
                sp = opt_sp.expect("stem producer");
            }
            (Some(sp), Some(sc))
        } else {
            (None, None)
        };
        let eof = Arc::new(AtomicBool::new(false));
        let err = Arc::new(Mutex::new(None));
        let _ = self.tx.send(DecodeCmd::Attach {
            dec,
            out_channels,
            prod,
            stem_prod,
            dropped_stem_frames: dropped_stem_frames.clone(),
            eof: eof.clone(),
            err: err.clone(),
        });
        DecodeStream { epoch, start_frame: 0, cons, stem_cons, dropped_stem_frames, eof, err }
    }

    #[cfg(test)]
    pub fn seek(&self, frame: u64, out_channels: usize) -> DecodeStream {
        self.seek_with_tee(frame, 48_000, out_channels, false)
    }

    pub fn seek_with_tee(
        &self,
        frame: u64,
        sample_rate: u32,
        out_channels: usize,
        enable_stem_tee: bool,
    ) -> DecodeStream {
        let epoch = self.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let cap = decode_ring_samples_for(sample_rate, out_channels);
        let (prod, cons) = RingBuffer::<i32>::new(cap);
        let (stem_prod, stem_cons) = if enable_stem_tee {
            let stem_cap = stem_tee_ring_samples_for(sample_rate, out_channels);
            let (sp, sc) = RingBuffer::<i32>::new(stem_cap);
            (Some(sp), Some(sc))
        } else {
            (None, None)
        };
        let dropped_stem_frames = Arc::new(AtomicU64::new(0));
        let eof = Arc::new(AtomicBool::new(false));
        let err = Arc::new(Mutex::new(None));
        let _ = self.tx.send(DecodeCmd::Seek {
            frame,
            out_channels,
            prod,
            stem_prod,
            dropped_stem_frames: dropped_stem_frames.clone(),
            eof: eof.clone(),
            err: err.clone(),
        });
        DecodeStream { epoch, start_frame: frame, cons, stem_cons, dropped_stem_frames, eof, err }
    }

    pub fn stop(&self) {
        let _ = self.tx.send(DecodeCmd::Stop);
    }

    #[cfg(test)]
    pub fn shutdown(mut self) {
        let _ = self.tx.send(DecodeCmd::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for DecodeWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(DecodeCmd::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct ActiveJob {
    dec: TrackDecoder,
    out_channels: usize,
    prod: Producer<i32>,
    stem_prod: Option<Producer<i32>>,
    dropped_stem_frames: Arc<AtomicU64>,
    eof: Arc<AtomicBool>,
    err: Arc<Mutex<Option<String>>>,
    finished: bool,
    pending: Vec<i32>,
    pending_off: usize,
}

#[inline]
fn tee_to_stem(
    stem_prod: &mut Option<Producer<i32>>,
    dropped_stem_frames: &Arc<AtomicU64>,
    out_channels: usize,
    samples: &[i32],
) {
    if let Some(sp) = stem_prod.as_mut() {
        // Non-blocking tee: never stall the master decode ring if stem_worker is dormant/lagging.
        // Record any dropped frames atomically so StemStream never mixes phase-shifted audio.
        if sp.slots() >= samples.len() {
            if let Ok(chunk) = sp.write_chunk_uninit(samples.len()) {
                chunk.fill_from_iter(samples.iter().copied());
                return;
            }
        }
        let dropped = (samples.len() / out_channels.max(1)) as u64;
        if dropped > 0 {
            dropped_stem_frames.fetch_add(dropped, Ordering::Release);
        }
    }
}

fn worker_loop(rx: Receiver<DecodeCmd>) {
    let mut job: Option<ActiveJob> = None;
    let mut scratch: Vec<i32> = Vec::with_capacity(DECODE_CHUNK_FRAMES * 2);

    loop {
        let active = job.as_ref().is_some_and(|j| !j.finished);
        let cmd = if active {
            let has_space = job.as_ref().is_some_and(|j| j.prod.slots() >= 256);
            if has_space {
                rx.try_recv().ok()
            } else {
                match rx.recv_timeout(Duration::from_millis(2)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        } else {
            match rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        };

        if let Some(c) = cmd {
            if !apply_cmd(c, &mut job) {
                break;
            }
            while let Ok(more) = rx.try_recv() {
                if !apply_cmd(more, &mut job) {
                    return;
                }
            }
        }

        let Some(j) = job.as_mut() else { continue };
        if j.finished {
            continue;
        }

        // First flush any previously decoded samples that didn't fit in the ring.
        if j.pending_off < j.pending.len() {
            let avail = j.prod.slots();
            let rem = j.pending.len() - j.pending_off;
            let n = avail.min(rem);
            if n > 0 {
                let slice = &j.pending[j.pending_off..j.pending_off + n];
                if let Ok(chunk) = j.prod.write_chunk_uninit(n) {
                    chunk.fill_from_iter(slice.iter().copied());
                    tee_to_stem(&mut j.stem_prod, &j.dropped_stem_frames, j.out_channels, slice);
                    j.pending_off += n;
                }
            }
            if j.pending_off < j.pending.len() {
                continue;
            }
            j.pending.clear();
            j.pending_off = 0;
        }

        let free_frames = j.prod.slots() / j.out_channels.max(1);
        if free_frames == 0 {
            continue;
        }
        let want = free_frames.min(DECODE_CHUNK_FRAMES);
        scratch.clear();
        match j.dec.read(&mut scratch, want) {
            Ok(0) => {
                j.eof.store(true, Ordering::Release);
                j.finished = true;
            }
            Ok(_got) => {
                let mono_upmix = j.dec.channels == 1 && j.out_channels == 2;
                if mono_upmix {
                    j.pending.clear();
                    j.pending.reserve(scratch.len() * 2);
                    for &s in &scratch {
                        j.pending.push(s);
                        j.pending.push(s);
                    }
                    j.pending_off = 0;
                    let n = j.prod.slots().min(j.pending.len());
                    if n > 0 {
                        let slice = &j.pending[..n];
                        if let Ok(chunk) = j.prod.write_chunk_uninit(n) {
                            chunk.fill_from_iter(slice.iter().copied());
                            tee_to_stem(&mut j.stem_prod, &j.dropped_stem_frames, j.out_channels, slice);
                            j.pending_off = n;
                        }
                    }
                    if j.pending_off == j.pending.len() {
                        j.pending.clear();
                        j.pending_off = 0;
                    }
                } else {
                    let n = j.prod.slots().min(scratch.len());
                    if n > 0 {
                        let slice = &scratch[..n];
                        if let Ok(chunk) = j.prod.write_chunk_uninit(n) {
                            chunk.fill_from_iter(slice.iter().copied());
                            tee_to_stem(&mut j.stem_prod, &j.dropped_stem_frames, j.out_channels, slice);
                        }
                    }
                    if n < scratch.len() {
                        j.pending.clear();
                        j.pending.extend_from_slice(&scratch[n..]);
                        j.pending_off = 0;
                    }
                }
            }
            Err(e) => {
                if let Ok(mut g) = j.err.lock() {
                    *g = Some(e);
                }
                j.eof.store(true, Ordering::Release);
                j.finished = true;
            }
        }
    }
}

fn apply_cmd(cmd: DecodeCmd, job: &mut Option<ActiveJob>) -> bool {
    match cmd {
        DecodeCmd::Attach { dec, out_channels, prod, stem_prod, dropped_stem_frames, eof, err } => {
            *job = Some(ActiveJob {
                dec,
                out_channels: out_channels.max(1),
                prod,
                stem_prod,
                dropped_stem_frames,
                eof,
                err,
                finished: false,
                pending: Vec::with_capacity(DECODE_CHUNK_FRAMES * 2),
                pending_off: 0,
            });
            true
        }
        DecodeCmd::Seek { frame, out_channels, prod, stem_prod, dropped_stem_frames, eof, err } => {
            if let Some(j) = job.as_mut() {
                j.out_channels = out_channels.max(1);
                j.prod = prod;
                j.stem_prod = stem_prod;
                j.dropped_stem_frames = dropped_stem_frames;
                j.eof = eof;
                j.err = err;
                j.pending.clear();
                j.pending_off = 0;
                match j.dec.seek_frame(frame) {
                    Ok(()) => {
                        j.finished = false;
                    }
                    Err(e) => {
                        if let Ok(mut g) = j.err.lock() {
                            *g = Some(e);
                        }
                        j.eof.store(true, Ordering::Release);
                        j.finished = true;
                    }
                }
            } else {
                eof.store(true, Ordering::Release);
            }
            true
        }
        DecodeCmd::Stop => {
            *job = None;
            true
        }
        DecodeCmd::Shutdown => {
            *job = None;
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_test_wav(path: &std::path::Path, sample_rate: u32, samples_i16: &[i16]) {
        let channels: u16 = 2;
        let bits_per_sample: u16 = 16;
        let byte_rate = sample_rate * channels as u32 * (bits_per_sample as u32 / 8);
        let block_align = channels * (bits_per_sample / 8);
        let data_size = (samples_i16.len() * 2) as u32;
        let riff_size = 36 + data_size;

        let mut f = std::fs::File::create(path).expect("create test wav");
        f.write_all(b"RIFF").unwrap();
        f.write_all(&riff_size.to_le_bytes()).unwrap();
        f.write_all(b"WAVE").unwrap();
        f.write_all(b"fmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap(); // PCM
        f.write_all(&channels.to_le_bytes()).unwrap();
        f.write_all(&sample_rate.to_le_bytes()).unwrap();
        f.write_all(&byte_rate.to_le_bytes()).unwrap();
        f.write_all(&block_align.to_le_bytes()).unwrap();
        f.write_all(&bits_per_sample.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_size.to_le_bytes()).unwrap();
        for &s in samples_i16 {
            f.write_all(&s.to_le_bytes()).unwrap();
        }
        f.flush().unwrap();
    }

    #[test]
    fn decode_worker_streams_bit_exact_pcm_over_rtrb_ring() {
        let path = std::env::temp_dir().join("music_deck_decode_worker_exact.wav");
        let frames = 2048usize;
        let mut raw_i16 = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let l = ((i as i32 * 13) % 30000 - 15000) as i16;
            let r = -l;
            raw_i16.push(l);
            raw_i16.push(r);
        }
        write_test_wav(&path, 48_000, &raw_i16);

        let dec = TrackDecoder::open(&path.to_string_lossy(), None, None, Some(16)).unwrap();
        let worker = DecodeWorker::spawn();
        let mut stream = worker.attach(dec, 2);

        let mut collected = Vec::with_capacity(raw_i16.len());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            while let Ok(s) = stream.cons.pop() {
                collected.push(s);
            }
            if stream.is_eof() && stream.cons.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        let _ = std::fs::remove_file(&path);
        worker.shutdown();

        assert!(stream.is_eof(), "decode worker must set eof flag when track finishes");
        assert_eq!(collected.len(), raw_i16.len());
        for (idx, (&got, &orig)) in collected.iter().zip(raw_i16.iter()).enumerate() {
            let expected = (orig as i32) << 16;
            assert_eq!(got, expected, "bit-exact mismatch at sample {idx}");
        }
    }

    #[test]
    fn decode_worker_seek_replaces_ring_without_stale_samples() {
        let path = std::env::temp_dir().join("music_deck_decode_worker_seek.wav");
        let half_frames = 4096usize;
        let mut raw_i16 = Vec::with_capacity(half_frames * 4);
        for _ in 0..half_frames {
            raw_i16.push(1000);
            raw_i16.push(1000);
        }
        for _ in 0..half_frames {
            raw_i16.push(20000);
            raw_i16.push(-20000);
        }
        write_test_wav(&path, 48_000, &raw_i16);

        let dec = TrackDecoder::open(&path.to_string_lossy(), None, None, Some(16)).unwrap();
        let worker = DecodeWorker::spawn();
        let mut stream1 = worker.attach(dec, 2);

        let deadline = Instant::now() + Duration::from_secs(2);
        while stream1.cons.slots() < 64 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        let first_sample = stream1.cons.pop().expect("first half sample");
        assert_eq!(first_sample, 1000i32 << 16);

        let mut stream2 = worker.seek(half_frames as u64, 2);
        let mut after_seek = Vec::new();
        let deadline2 = Instant::now() + Duration::from_secs(2);
        while after_seek.len() < 128 && Instant::now() < deadline2 {
            while let Ok(s) = stream2.cons.pop() {
                after_seek.push(s);
            }
            if stream2.is_eof() && stream2.cons.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        let _ = std::fs::remove_file(&path);
        worker.shutdown();

        assert!(after_seek.len() >= 128, "expected samples after seek, got {}", after_seek.len());
        assert_eq!(after_seek[0], 20000i32 << 16, "first sample after seek must be from second half");
        assert_eq!(after_seek[1], -20000i32 << 16, "right channel after seek must be from second half");
    }
}
