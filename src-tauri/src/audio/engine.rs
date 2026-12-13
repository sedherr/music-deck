//! The audio actor: the single owner of the hardware DAC.
//!
//! One dedicated OS thread calls `wasapi::initialize_mta()` and owns every COM object
//! (endpoint, audio client, render client, SMTC host). The rest of the app talks to it
//! only through [`EngineCmd`] messages and receives [`EngineEvent`]s back.
//!
//! Output paths:
//! * **SharedFloat DSP** (default, `dac_locked == false`): left-justified `i32` -> `f32`,
//!   varispeed (Catmull-Rom fractional resampler, ratio `1 + pitch%/100`), 20 Hz subsonic
//!   high-pass while pitched, ReplayGain (peak-protected) and volume.
//! * **WasapiExclusive** (`dac_locked == true`): source-rate exclusive stream, integer
//!   container negotiated by `wasapi_out::open_exclusive`, samples packed bit-exactly. No
//!   gain, no pitch, no float conversion touches the output samples.
//!
//! A 12-band spectrum is computed off-thread: the render loop pushes a mono tap into an
//! `rtrb` SPSC ring and the analyzer thread runs `rustfft` on it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use biquad::{Biquad, Coefficients, DirectForm2Transposed, ToHertz, Type, Q_BUTTERWORTH_F32};
use rtrb::{Consumer, Producer, RingBuffer};
use rustfft::num_complex::Complex;
use rustfft::FftPlanner;
use serde::Serialize;

use super::decode_worker::{DecodeStream, DecodeWorker};
use super::decoder::TrackDecoder;
use super::dsp_crossfade::{ExclusiveDspCrossfade, STEM_COUNT};
use super::stem_cache::StemTrackKey;
use super::stem_worker::{StemStream, StemWorker};
use super::radio::{DeckId, 
    shift_camelot, PreparedDeckTrack, RadioArcItem, RadioBus, RadioDeckAction, RadioDeckSnapshot,
    RadioParams, RadioStatePayload, RADIO_PITCH_MAX, RADIO_PITCH_MIN, RADIO_SR,
};
use super::media_controls::MediaControls;
use super::output::{self as wasapi_out, AudioOutput, Endpoint, OutKind};
use super::rt_metrics::{self, RtDeadlineMonitor, RtMetricsSnapshot};

pub const PITCH_MIN: f32 = -16.0;
pub const PITCH_MAX: f32 = 8.0;
pub const SPECTRUM_BANDS: usize = 12;

#[derive(Debug, Clone)]
pub struct PlayableTrack {
    pub id: String,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cue_start: Option<u64>,
    pub cue_end: Option<u64>,
    pub rg_gain_db: Option<f64>,
    pub rg_peak: Option<f64>,
    pub catalog_bit_depth: Option<u32>,
    pub omakase_session: Option<String>,
    pub listen_mode: Option<String>,
}

pub enum EngineCmd {
    Load { track: PlayableTrack, autoplay: bool },
    QueueNext(Option<PlayableTrack>),
    PreparedNextReady(Box<PreparedNext>),
    Play,
    Pause,
    Toggle,
    Stop,
    Seek { ms: u64 },
    SetVolume(f32),
    SetPitch(f32),
    SetStemGains([f32; STEM_COUNT]),
    SetStemStripOpen(bool),
    SetDacLock(bool),
    SetDevice(Option<String>),
    DefaultDeviceChanged,
    SetPreviewClip { req_id: u64, samples: Arc<Vec<f32>>, sample_rate: u32 },
    StopPreview,
    RadioStart {
        params: RadioParams,
        planner: String,
        arc: Vec<RadioArcItem>,
        deck_a: Option<PreparedDeckTrack>,
        deck_b: Option<PreparedDeckTrack>,
    },
    RadioStop,
    RadioSetArc { params: RadioParams, planner: String, arc: Vec<RadioArcItem> },
    RadioDeckLoaded { gen: u64, slot: char, track: Box<PreparedDeckTrack> },
    RadioDeckLoadFailed { gen: u64, slot: char },
    RadioAppendArc { gen: u64, replace: bool, planner: String, arc: Vec<RadioArcItem> },
    RadioReplenishFailed { gen: u64 },
    RadioDeckAction(RadioDeckAction),
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Default, ts_rs::TS)]
pub struct EngineStatus {
    pub playing: bool,
    pub track_id: Option<String>,
    /// `Shared` | `Bit-Perfect` | `DSP Active` | `DSP Pitch` | `32f DJ` (see `ipc_bindings::NARROWED`)
    #[ts(type = "\"Shared\" | \"Bit-Perfect\" | \"DSP Active\" | \"DSP Pitch\" | \"32f DJ\"")]
    pub mode: String,
    pub codec: Option<String>,
    pub lossless: bool,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub channels: Option<usize>,
    /// Negotiated exclusive container, e.g. `"32/24"`.
    pub container: Option<String>,
    pub device: Option<String>,
    pub preferred_device: Option<String>,
    pub dac_locked: bool,
    pub volume: f32,
    pub pitch: f32,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub note: Option<String>,
    pub omakase_session: Option<String>,
    pub stem_status: Option<String>,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Status(EngineStatus),
    Position { track_id: String, position_ms: u64, duration_ms: Option<u64> },
    TrackStarted {
        playback_seq: u64,
        track_id: String,
        title: Option<String>,
        artist: Option<String>,
        output_mode: String,
        listen_mode: Option<String>,
        omakase_session: Option<String>,
        varispeed_ratio: f64,
    },
    TrackEnded {
        playback_seq: u64,
        track_id: String,
        listened_ms: u64,
        duration_ms: u64,
        completed: bool,
        seek_count: u32,
    },
    Spectrum(Vec<f32>),
    RadioState(RadioStatePayload),
    RadioNeedReplenish {
        gen: u64,
        params: RadioParams,
        tail_track_id: Option<String>,
        tail_pitch_pct: f32,
        tail_half_time: bool,
        exclude_ids: Vec<String>,
        disliked_track_id: Option<String>,
    },
    MediaKey(String),
    Error(String),
}

struct PreviewReq {
    req_id: u64,
    track: PlayableTrack,
    start_ratio: f32,
    target_sr: u32,
}

struct NextLoadReq {
    seq: u64,
    track: PlayableTrack,
}

pub struct PreparedNext {
    seq: u64,
    track: PlayableTrack,
    stem_key: Arc<StemTrackKey>,
    meta: TrackMeta,
    dec: TrackDecoder,
    prefill: Vec<i32>,
    prefill_ch: usize,
}

/// Lock-free atomic position state read by the non-RT telemetry bridge thread at 10 Hz
/// so the RT render thread never clones `String`s or locks mutexes to emit `Position` events.
#[derive(Default)]
struct RtPositionAtomics {
    cursor_frames: AtomicU64,
    sample_rate: AtomicU32,
    duration_ms: AtomicU64,
    active: AtomicBool,
}

const DURATION_NONE: u64 = u64::MAX;

/// Pre-allocated lock-free message passed from the RT thread to the non-RT telemetry bridge
/// on gapless transitions or status changes (zero locks/WinRT IPC on the RT thread).
enum RtBridgeMsg {
    SetCurrentTrackId(Option<String>),
    GaplessSwapped {
        ended: Option<TrackEndedData>,
        started: TrackStartedData,
        status: Box<EngineStatus>,
    },
    StatusSnapshot(Box<EngineStatus>),
}

struct TrackEndedData {
    playback_seq: u64,
    track_id: String,
    listened_ms: u64,
    duration_ms: u64,
    completed: bool,
    seek_count: u32,
}

struct TrackStartedData {
    playback_seq: u64,
    track_id: String,
    title: String,
    artist: String,
    album: String,
    output_mode: String,
    listen_mode: Option<String>,
    omakase_session: Option<String>,
    varispeed_ratio: f64,
}

const SRC_FIFO_CAP: usize = 1 << 18; // 262,144 i32 samples (power-of-two, zero alloc/memmove)
const SRC_FIFO_MASK: usize = SRC_FIFO_CAP - 1;

struct AudioFifo {
    buf: Vec<i32>,
    head: usize,
    len: usize,
    prev_frame: [i32; 8],
    has_prev: bool,
}

impl AudioFifo {
    fn new() -> Self {
        Self {
            buf: vec![0i32; SRC_FIFO_CAP],
            head: 0,
            len: 0,
            prev_frame: [0i32; 8],
            has_prev: false,
        }
    }

    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.has_prev = false;
    }

    #[inline]
    fn free_samples(&self) -> usize {
        SRC_FIFO_CAP - self.len
    }

    #[inline]
    fn avail_frames(&self, ch: usize) -> usize {
        self.len / ch.max(1)
    }

    fn push_slice(&mut self, data: &[i32]) -> usize {
        let take = data.len().min(self.free_samples());
        if take == 0 {
            return 0;
        }
        let tail = (self.head + self.len) & SRC_FIFO_MASK;
        let first = take.min(SRC_FIFO_CAP - tail);
        self.buf[tail..tail + first].copy_from_slice(&data[..first]);
        let rem = take - first;
        if rem > 0 {
            self.buf[..rem].copy_from_slice(&data[first..take]);
        }
        self.len += take;
        take
    }

    #[inline]
    fn peek_sample(&self, sample_offset: usize) -> i32 {
        self.buf[(self.head + sample_offset) & SRC_FIFO_MASK]
    }

    #[inline]
    fn peek_prev_sample(&self, c: usize) -> i32 {
        if self.has_prev && c < self.prev_frame.len() {
            self.prev_frame[c]
        } else {
            self.peek_sample(c)
        }
    }

    fn consume_frames(&mut self, frames: usize, ch: usize) {
        let ch = ch.max(1);
        let samples = (frames * ch).min(self.len);
        if samples == 0 {
            return;
        }
        let last_frame_off = samples - ch;
        let copy_ch = ch.min(self.prev_frame.len());
        for c in 0..copy_ch {
            self.prev_frame[c] = self.peek_sample(last_frame_off + c);
        }
        self.has_prev = true;
        self.head = (self.head + samples) & SRC_FIFO_MASK;
        self.len -= samples;
    }

    fn read_frames_into(&mut self, frames: usize, ch: usize, dst: &mut [i32]) -> usize {
        let ch = ch.max(1);
        let take_frames = frames.min(self.avail_frames(ch));
        let samples = take_frames * ch;
        if samples == 0 {
            return 0;
        }
        let first = samples.min(SRC_FIFO_CAP - self.head);
        dst[..first].copy_from_slice(&self.buf[self.head..self.head + first]);
        let rem = samples - first;
        if rem > 0 {
            dst[first..samples].copy_from_slice(&self.buf[..rem]);
        }
        self.consume_frames(take_frames, ch);
        take_frames
    }
}

struct RadioLoadReq {
    gen: u64,
    slot: char,
    meta: RadioArcItem,
}

#[derive(Clone)]
pub struct EngineHandle {
    tx: Sender<EngineCmd>,
    status: Arc<Mutex<EngineStatus>>,
    preview_tx: Sender<PreviewReq>,
    preview_seq: Arc<AtomicU64>,
    spec_rate: Arc<AtomicU32>,
    last_radio_state: Arc<Mutex<RadioStatePayload>>,
    deck_peaks: Arc<Mutex<(VecDeque<String>, HashMap<String, Arc<Vec<u8>>>)>>,
    #[allow(dead_code)]
    rt_metrics: Arc<RtDeadlineMonitor>,
}

impl EngineHandle {
    pub fn send(&self, cmd: EngineCmd) -> Result<(), String> {
        self.tx.send(cmd).map_err(|_| "audio engine is not running".to_string())
    }

    #[allow(dead_code)]
    pub fn rt_metrics(&self) -> RtMetricsSnapshot {
        self.rt_metrics.snapshot()
    }

    pub fn status(&self) -> EngineStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn radio_status(&self) -> RadioStatePayload {
        self.last_radio_state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn deck_peaks(&self, track_id: &str) -> Option<Arc<Vec<u8>>> {
        self.deck_peaks.lock().ok()?.1.get(track_id).cloned()
    }

    pub fn start_preview(&self, track: PlayableTrack, start_ratio: f32) -> Result<(), String> {
        let req_id = self.preview_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let sr = self.spec_rate.load(Ordering::Relaxed);
        let target_sr = if sr > 0 { sr } else { 48_000 };
        self.preview_tx
            .send(PreviewReq {
                req_id,
                track,
                start_ratio: start_ratio.clamp(0.05, 0.85),
                target_sr,
            })
            .map_err(|_| "preview loader is not running".to_string())
    }

    pub fn stop_preview(&self) -> Result<(), String> {
        self.preview_seq.fetch_add(1, Ordering::Relaxed);
        self.send(EngineCmd::StopPreview)
    }
}

/// Spawns the audio actor (and its spectrum analyzer). Events are delivered on `evt_tx`.
pub fn spawn(evt_tx: Sender<EngineEvent>) -> EngineHandle {
    let (tx, rx) = mpsc::channel::<EngineCmd>();
    let (preview_tx, preview_rx) = mpsc::channel::<PreviewReq>();
    let (radio_load_tx, radio_load_rx) = mpsc::channel::<RadioLoadReq>();
    let status = Arc::new(Mutex::new(EngineStatus { volume: 0.8, mode: "Shared".into(), ..Default::default() }));
    let (prod, cons) = RingBuffer::<f32>::new(1 << 15);
    let rate = Arc::new(AtomicU32::new(44_100));
    let playing = Arc::new(AtomicBool::new(false));
    let preview_seq = Arc::new(AtomicU64::new(0));
    let next_seq = Arc::new(AtomicU64::new(0));
    let (next_load_tx, next_load_rx) = mpsc::channel::<NextLoadReq>();
    let rt_pos = Arc::new(RtPositionAtomics::default());
    rt_pos.duration_ms.store(DURATION_NONE, Ordering::Relaxed);
    let (rt_bridge_tx, rt_bridge_rx) = RingBuffer::<RtBridgeMsg>::new(32);
    let handoff_requested_qpc = Arc::new(AtomicU64::new(0));
    let handoff_pending = Arc::new(AtomicBool::new(false));
    let last_radio_state = Arc::new(Mutex::new(RadioStatePayload::default()));
    let deck_peaks = Arc::new(Mutex::new((VecDeque::<String>::with_capacity(32), HashMap::<String, Arc<Vec<u8>>>::new())));
    let rt_metrics = Arc::new(RtDeadlineMonitor::new());

    {
        let (rate, playing, evt) = (rate.clone(), playing.clone(), evt_tx.clone());
        thread::Builder::new()
            .name("spectrum".into())
            .spawn(move || spectrum_thread(cons, rate, playing, evt))
            .expect("spawn spectrum thread");
    }
    {
        let (cmd_tx, seq, evt) = (tx.clone(), preview_seq.clone(), evt_tx.clone());
        thread::Builder::new()
            .name("preview-loader".into())
            .spawn(move || preview_loader_thread(preview_rx, cmd_tx, seq, evt))
            .expect("spawn preview loader");
    }
    {
        let (cmd_tx, seq) = (tx.clone(), next_seq.clone());
        thread::Builder::new()
            .name("next-loader".into())
            .spawn(move || next_loader_thread(next_load_rx, cmd_tx, seq))
            .expect("spawn next loader");
    }
    {
        let (evt, shared_status, pos) = (evt_tx.clone(), status.clone(), rt_pos.clone());
        thread::Builder::new()
            .name("telemetry-bridge".into())
            .spawn(move || telemetry_bridge_thread(rt_bridge_rx, pos, shared_status, evt))
            .expect("spawn telemetry bridge");
    }
    {
        let (cmd_tx, peaks_map) = (tx.clone(), deck_peaks.clone());
        thread::Builder::new()
            .name("radio-loader".into())
            .spawn(move || radio_loader_thread(radio_load_rx, cmd_tx, peaks_map))
            .expect("spawn radio loader");
    }
    {
        let (status, cmd_tx, seq, last_radio_for_actor, r_tx, r_peaks, rt_for_actor) = (
            status.clone(),
            tx.clone(),
            preview_seq.clone(),
            last_radio_state.clone(),
            radio_load_tx.clone(),
            deck_peaks.clone(),
            rt_metrics.clone(),
        );
        let rate_actor = rate.clone();
        let next_seq_actor = next_seq.clone();
        let rt_pos_actor = rt_pos.clone();
        let h_qpc_actor = handoff_requested_qpc.clone();
        let h_pend_actor = handoff_pending.clone();
        thread::Builder::new()
            .name("audio-actor".into())
            .spawn(move || {
                wasapi_out::init_thread();
                let _mmcss_guard = wasapi_out::MmcssProAudioGuard::enter();
                #[cfg(windows)]
                let _device_watcher = {
                    let dev_tx = cmd_tx.clone();
                    let h_qpc = handoff_requested_qpc.clone();
                    let h_pend = handoff_pending.clone();
                    wasapi_out::DeviceWatcher::new(move || {
                        // Latch t0 on the first notification in a burst and coalesce duplicates.
                        let _ = h_qpc.compare_exchange(
                            0,
                            rt_metrics::qpc_now_ticks(),
                            Ordering::AcqRel,
                            Ordering::Relaxed,
                        );
                        if !h_pend.swap(true, Ordering::AcqRel) {
                            let _ = dev_tx.send(EngineCmd::DefaultDeviceChanged);
                        }
                    })
                    .ok()
                };
                let smtc = MediaControls::new(cmd_tx, evt_tx.clone())
                    .map_err(|e| {
                        let _ = evt_tx.send(EngineEvent::Error(format!("Media controls unavailable: {e}")));
                    })
                    .ok();
                let engine = Engine::new(
                    evt_tx,
                    status,
                    smtc,
                    prod,
                    rate_actor,
                    playing,
                    seq,
                    last_radio_for_actor,
                    r_tx,
                    r_peaks,
                    rt_for_actor,
                    next_load_tx,
                    next_seq_actor,
                    rt_pos_actor,
                    rt_bridge_tx,
                    h_qpc_actor,
                    h_pend_actor,
                );
                engine.run(rx);
            })
            .expect("spawn audio actor");
    }
    EngineHandle { tx, status, preview_tx, preview_seq, spec_rate: rate, last_radio_state, deck_peaks, rt_metrics }
}

fn next_loader_thread(rx: Receiver<NextLoadReq>, cmd_tx: Sender<EngineCmd>, next_seq: Arc<AtomicU64>) {
    const PREFILL_FRAMES: usize = 8192;
    while let Ok(req) = rx.recv() {
        // Coalesce rapid queue edits: only open the latest requested successor.
        let mut latest = req;
        while let Ok(newer) = rx.try_recv() {
            latest = newer;
        }
        if latest.seq != next_seq.load(Ordering::Acquire) {
            continue;
        }
        let Ok(mut dec) = TrackDecoder::open(
            &latest.track.path,
            latest.track.cue_start,
            latest.track.cue_end,
            latest.track.catalog_bit_depth,
        ) else {
            continue;
        };
        if latest.seq != next_seq.load(Ordering::Acquire) {
            continue;
        }
        let meta = TrackMeta::from_decoder(&dec);
        let prefill_ch = out_channels(meta.channels);
        let mut raw = Vec::with_capacity(PREFILL_FRAMES * dec.channels);
        let mut prefill = Vec::with_capacity(PREFILL_FRAMES * prefill_ch);
        let mut got_frames = 0usize;
        while got_frames < PREFILL_FRAMES {
            raw.clear();
            match dec.read(&mut raw, (PREFILL_FRAMES - got_frames).min(2048)) {
                Ok(0) => break,
                Ok(n) => {
                    got_frames += n;
                    if dec.channels == 1 && prefill_ch == 2 {
                        for &s in &raw {
                            prefill.push(s);
                            prefill.push(s);
                        }
                    } else {
                        prefill.extend_from_slice(&raw);
                    }
                }
                Err(_) => break,
            }
        }
        if latest.seq != next_seq.load(Ordering::Acquire) {
            continue;
        }
        let stem_key = Arc::new(StemTrackKey {
            track_id: latest.track.id.clone(),
            path: latest.track.path.clone(),
            cue_start: latest.track.cue_start,
            cue_end: latest.track.cue_end,
        });
        let _ = cmd_tx.send(EngineCmd::PreparedNextReady(Box::new(PreparedNext {
            seq: latest.seq,
            track: latest.track,
            stem_key,
            meta,
            dec,
            prefill,
            prefill_ch,
        })));
    }
}

fn telemetry_bridge_thread(
    mut rx: Consumer<RtBridgeMsg>,
    rt_pos: Arc<RtPositionAtomics>,
    shared_status: Arc<Mutex<EngineStatus>>,
    evt: Sender<EngineEvent>,
) {
    let mut current_track_id: Option<String> = None;
    let mut last_pos_emit = Instant::now();
    loop {
        while let Ok(msg) = rx.pop() {
            match msg {
                RtBridgeMsg::SetCurrentTrackId(id) => {
                    current_track_id = id;
                }
                RtBridgeMsg::GaplessSwapped { ended, started, status } => {
                    if let Some(e) = ended {
                        let _ = evt.send(EngineEvent::TrackEnded {
                            playback_seq: e.playback_seq,
                            track_id: e.track_id,
                            listened_ms: e.listened_ms,
                            duration_ms: e.duration_ms,
                            completed: e.completed,
                            seek_count: e.seek_count,
                        });
                    }
                    current_track_id = Some(started.track_id.clone());
                    let _ = evt.send(EngineEvent::TrackStarted {
                        playback_seq: started.playback_seq,
                        track_id: started.track_id,
                        title: Some(started.title),
                        artist: Some(started.artist),
                        output_mode: started.output_mode,
                        listen_mode: started.listen_mode,
                        omakase_session: started.omakase_session,
                        varispeed_ratio: started.varispeed_ratio,
                    });
                    let _ = started.album;
                    if let Ok(mut g) = shared_status.lock() {
                        *g = (*status).clone();
                    }
                    let _ = evt.send(EngineEvent::Status(*status));
                }
                RtBridgeMsg::StatusSnapshot(status) => {
                    if let Ok(mut g) = shared_status.lock() {
                        *g = (*status).clone();
                    }
                    let _ = evt.send(EngineEvent::Status(*status));
                }
            }
        }
        if rt_pos.active.load(Ordering::Acquire) && last_pos_emit.elapsed() >= Duration::from_millis(100) {
            last_pos_emit = Instant::now();
            if let Some(ref tid) = current_track_id {
                let sr = rt_pos.sample_rate.load(Ordering::Relaxed).max(1) as u64;
                let frames = rt_pos.cursor_frames.load(Ordering::Acquire);
                let dur_raw = rt_pos.duration_ms.load(Ordering::Relaxed);
                let duration_ms = if dur_raw == DURATION_NONE { None } else { Some(dur_raw) };
                let _ = evt.send(EngineEvent::Position {
                    track_id: tid.clone(),
                    position_ms: frames * 1000 / sr,
                    duration_ms,
                });
            }
        }
        if rx.is_abandoned() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[derive(Debug, Clone)]
struct TrackMeta {
    sample_rate: u32,
    channels: usize,
    bit_depth: u32,
    codec_name: String,
    lossless: bool,
    total_frames: Option<u64>,
}

impl TrackMeta {
    fn from_decoder(dec: &TrackDecoder) -> Self {
        Self {
            sample_rate: dec.sample_rate,
            channels: dec.channels,
            bit_depth: dec.bit_depth,
            codec_name: dec.codec_name.clone(),
            lossless: dec.lossless,
            total_frames: dec.total_frames(),
        }
    }
}

struct Current {
    playback_seq: u64,
    track: PlayableTrack,
    stem_key: Arc<StemTrackKey>,
    meta: TrackMeta,
    stream: DecodeStream,
    stem_stream: Option<StemStream>,
    cursor_frames: u64,
    listened_frames: u64,
    seek_count: u32,
}

struct PreviewVoice {
    samples: Arc<Vec<f32>>,
    pos_frames: f64,
    step: f64,
    env: f32,
    releasing: bool,
}

struct Engine {
    evt: Sender<EngineEvent>,
    shared_status: Arc<Mutex<EngineStatus>>,
    smtc: Option<MediaControls>,
    endpoint: Option<Endpoint>,
    endpoint_hw_pref: bool,
    preferred_device: Option<String>,
    endpoint_device_pref: Option<String>,
    out: Option<AudioOutput>,
    cur: Option<Current>,
    next: Option<PlayableTrack>,
    prepared_next: Option<PreparedNext>,
    next_load_tx: Sender<NextLoadReq>,
    next_seq: Arc<AtomicU64>,
    pending_switch: Option<(PlayableTrack, TrackDecoder)>,
    playing: bool,
    volume: f32,
    pitch: f32,
    dac_locked: bool,
    note: Option<String>,
    // Fixed-capacity circular FIFO of interleaved left-justified i32 at `fifo_ch` channels.
    src_fifo: AudioFifo,
    fifo_ch: usize,
    decode_worker: DecodeWorker,
    stem_worker: StemWorker,
    stem_strip_open: bool,
    stem_scratch: Vec<[f32; STEM_COUNT]>,
    rt_metrics: Arc<RtDeadlineMonitor>,
    rt_pos: Arc<RtPositionAtomics>,
    rt_bridge_tx: Producer<RtBridgeMsg>,
    handoff_requested_qpc: Arc<AtomicU64>,
    handoff_pending: Arc<AtomicBool>,
    last_wakeup_qpc: u64,
    rfrac: f64,
    draining: bool,
    tail_cycles: u8,
    hpf: Vec<DirectForm2Transposed<f32>>,
    dsp_crossfade: ExclusiveDspCrossfade,
    exclusive_pcm: Vec<i32>,
    dsp_scratch: Vec<i32>,
    audition_scratch: Vec<f32>,
    bytes: Vec<u8>,
    spec_tx: Producer<f32>,
    spec_rate: Arc<AtomicU32>,
    spec_playing: Arc<AtomicBool>,
    last_pos_emit: Instant,
    preview_seq: Arc<AtomicU64>,
    preview: Option<PreviewVoice>,
    fading_preview: Option<PreviewVoice>,
    duck_gain: f32,
    radio_bus: Option<RadioBus>,
    radio_params: RadioParams,
    radio_planner: String,
    radio_queue: Vec<RadioArcItem>,
    prior_dac_locked: Option<bool>,
    last_radio_state: Arc<Mutex<RadioStatePayload>>,
    radio_load_tx: Sender<RadioLoadReq>,
    deck_peaks: Arc<Mutex<(VecDeque<String>, HashMap<String, Arc<Vec<u8>>>)>>,
    radio_gen: u64,
    deck_a_loading: Option<RadioArcItem>,
    deck_b_loading: Option<RadioArcItem>,
    pending_drop: Option<bool>,
    radio_replenishing: bool,
    radio_history: VecDeque<String>,
    radio_played: Vec<super::radio::RadioPlayedItem>,
    peaks_seq: u64,
    bottom_bar_deck: char,
    playback_seq_counter: u64,
    radio_active_seq: u64,
}

pub fn is_ephemeral_pack_id(track_id: &str) -> bool {
    track_id.starts_with("pack:")
        || track_id.starts_with("scout_preview:")
        || track_id.starts_with("ext:")
}

fn out_channels(src: usize) -> usize {
    if src == 1 {
        2
    } else {
        src
    }
}

fn catmull(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
    let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
    let c = -0.5 * p0 + 0.5 * p2;
    ((a * t + b) * t + c) * t + p1
}

impl Engine {
    fn new(
        evt: Sender<EngineEvent>,
        shared_status: Arc<Mutex<EngineStatus>>,
        smtc: Option<MediaControls>,
        spec_tx: Producer<f32>,
        spec_rate: Arc<AtomicU32>,
        spec_playing: Arc<AtomicBool>,
        preview_seq: Arc<AtomicU64>,
        last_radio_state: Arc<Mutex<RadioStatePayload>>,
        radio_load_tx: Sender<RadioLoadReq>,
        deck_peaks: Arc<Mutex<(VecDeque<String>, HashMap<String, Arc<Vec<u8>>>)>>,
        rt_metrics: Arc<RtDeadlineMonitor>,
        next_load_tx: Sender<NextLoadReq>,
        next_seq: Arc<AtomicU64>,
        rt_pos: Arc<RtPositionAtomics>,
        rt_bridge_tx: Producer<RtBridgeMsg>,
        handoff_requested_qpc: Arc<AtomicU64>,
        handoff_pending: Arc<AtomicBool>,
    ) -> Self {
        Self {
            evt,
            shared_status,
            smtc,
            endpoint: None,
            endpoint_hw_pref: false,
            preferred_device: None,
            endpoint_device_pref: None,
            out: None,
            cur: None,
            next: None,
            prepared_next: None,
            next_load_tx,
            next_seq,
            pending_switch: None,
            playing: false,
            volume: 0.8,
            pitch: 0.0,
            dac_locked: false,
            note: None,
            src_fifo: AudioFifo::new(),
            fifo_ch: 2,
            decode_worker: DecodeWorker::spawn(),
            stem_worker: StemWorker::spawn(),
            stem_strip_open: false,
            stem_scratch: Vec::with_capacity(1 << 15),
            rt_metrics,
            rt_pos,
            rt_bridge_tx,
            handoff_requested_qpc,
            handoff_pending,
            last_wakeup_qpc: 0,
            rfrac: 0.0,
            draining: false,
            tail_cycles: 0,
            hpf: Vec::new(),
            dsp_crossfade: ExclusiveDspCrossfade::new(),
            exclusive_pcm: Vec::with_capacity(1 << 15),
            dsp_scratch: Vec::with_capacity(1 << 15),
            audition_scratch: Vec::with_capacity(1 << 15),
            bytes: Vec::with_capacity(1 << 17),
            spec_tx,
            spec_rate,
            spec_playing,
            last_pos_emit: Instant::now(),
            preview_seq,
            preview: None,
            fading_preview: None,
            duck_gain: 1.0,
            radio_bus: None,
            radio_params: RadioParams::default(),
            radio_planner: "clap_beam".into(),
            radio_queue: Vec::new(),
            prior_dac_locked: None,
            last_radio_state,
            radio_load_tx,
            deck_peaks,
            radio_gen: 0,
            deck_a_loading: None,
            deck_b_loading: None,
            pending_drop: None,
            radio_replenishing: false,
            radio_history: VecDeque::with_capacity(48),
            radio_played: Vec::new(),
            peaks_seq: 0,
            bottom_bar_deck: 'A',
            playback_seq_counter: 0,
            radio_active_seq: 0,
        }
    }

    fn alloc_playback_seq(&mut self) -> u64 {
        self.playback_seq_counter = self.playback_seq_counter.wrapping_add(1).max(1);
        self.playback_seq_counter
    }

    fn run(mut self, rx: Receiver<EngineCmd>) {
        self.publish_status();
        loop {
            let active = (self.playing
                || self.preview.is_some()
                || self.fading_preview.is_some())
                && self.out.as_ref().is_some_and(|o| o.is_started());
            let first = if active {
                rx.try_recv().ok()
            } else {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            };
            if let Some(c) = first {
                if !self.handle(c) {
                    break;
                }
            }
            while let Ok(c) = rx.try_recv() {
                if !self.handle(c) {
                    return;
                }
            }
            if (self.playing
                || self.preview.is_some()
                || self.fading_preview.is_some())
                && self.out.is_some()
            {
                if let Err(e) = self.render_step() {
                    if wasapi_out::is_device_invalidated_error(&e) {
                        if let Err(he) = self.handle_device_handoff(true) {
                            self.fail(he);
                        }
                    } else {
                        self.fail(e);
                    }
                }
            }
            if self.radio_bus.is_some() && self.last_pos_emit.elapsed() >= Duration::from_millis(100) {
                self.emit_position();
            }
        }
    }

    // ---------------------------------------------------------------- commands

    fn handle(&mut self, cmd: EngineCmd) -> bool {
        let r: Result<(), String> = match cmd {
            EngineCmd::Load { track, autoplay } => {
                if self.radio_bus.is_some() {
                    self.stop_radio();
                }
                self.clear_preview_state();
                self.finish_current(false);
                self.decode_worker.stop();
                self.next = None;
                self.prepared_next = None;
                self.next_seq.fetch_add(1, Ordering::AcqRel);
                self.pending_switch = None;
                let load_res = match TrackDecoder::open(&track.path, track.cue_start, track.cue_end, track.catalog_bit_depth) {
                    Ok(dec) => self.start_track(track, dec, autoplay),
                    Err(e) => Err(e),
                };
                if load_res.is_err() {
                    self.decode_worker.stop();
                    self.cur = None;
                    self.playing = false;
                    self.draining = false;
                    if let Some(o) = self.out.as_mut() {
                        let _ = o.pause();
                    }
                    self.spec_playing.store(false, Ordering::Relaxed);
                    if let Some(s) = &self.smtc {
                        s.set_stopped();
                    }
                }
                load_res
            }
            EngineCmd::QueueNext(t) => {
                // P1-5: Invalidate any already-parked incompatible-format successor so queue edits
                // never leave a stale track staged to play on drain or seek.
                self.pending_switch = None;
                self.prepared_next = None;
                let seq = self.next_seq.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
                self.next = t.clone();
                if let Some(track) = t {
                    let _ = self.next_load_tx.send(NextLoadReq { seq, track });
                }
                Ok(())
            }
            EngineCmd::PreparedNextReady(prep) => {
                if prep.seq == self.next_seq.load(Ordering::Acquire) {
                    self.prepared_next = Some(*prep);
                }
                Ok(())
            }
            EngineCmd::Play => self.set_playing(true),
            EngineCmd::Pause => self.set_playing(false),
            EngineCmd::Toggle => self.set_playing(!self.playing),
            EngineCmd::Stop => {
                if self.radio_bus.is_some() {
                    self.stop_radio();
                }
                self.clear_preview_state();
                self.decode_worker.stop();
                self.finish_current(false);
                self.dsp_crossfade.reset_for_stream();
                self.out = None;
                self.playing = false;
                if let Some(s) = &self.smtc {
                    s.set_stopped();
                }
                Ok(())
            }
            EngineCmd::Seek { ms } => self.seek(ms),
            EngineCmd::SetVolume(v) => {
                self.volume = if v.is_finite() { v.clamp(0.0, 1.0) } else { self.volume };
                Ok(())
            }
            EngineCmd::SetPitch(p) => {
                let p = super::finite_or(p, self.pitch);
                self.pitch = (p * 10.0).round().clamp(PITCH_MIN * 10.0, PITCH_MAX * 10.0) / 10.0;
                if self.pitch == 0.0 {
                    self.hpf.iter_mut().for_each(|f| f.reset_state());
                }
                Ok(())
            }
            EngineCmd::SetStemGains(gains_db) => {
                self.dsp_crossfade.set_stem_gains_db(gains_db);
                self.update_stem_warmth();
                Ok(())
            }
            EngineCmd::SetStemStripOpen(open) => {
                self.stem_strip_open = open;
                self.update_stem_warmth();
                Ok(())
            }
            EngineCmd::SetDacLock(locked) => {
                if self.radio_bus.is_some() {
                    let res = if locked {
                        Err("Stop DJ Mode before enabling Bit-Perfect DAC Lock".to_string())
                    } else {
                        Ok(())
                    };
                    if let Err(e) = res {
                        let _ = self.evt.send(EngineEvent::Error(e));
                    }
                    self.publish_status();
                    return true;
                }
                let prev_locked = self.dac_locked;
                let prev_note = self.note.clone();
                self.dac_locked = locked;
                if locked {
                    self.clear_preview_state();
                }
                if let Err(e) = self.reconfigure_output(true) {
                    // P1-6: Roll back lock intent and attempt to restore prior output on total open failure.
                    self.dac_locked = prev_locked;
                    self.note = prev_note;
                    if self.reconfigure_output(true).is_err() {
                        self.fail(format!("DAC lock transition failed and recovery failed: {e}"));
                    }
                    Err(e)
                } else {
                    Ok(())
                }
            }
            EngineCmd::SetDevice(dev) => {
                let norm = dev.and_then(|s| {
                    let t = s.trim().to_string();
                    if t.is_empty() { None } else { Some(t) }
                });
                let prev_dev = self.preferred_device.clone();
                let prev_note = self.note.clone();
                self.preferred_device = norm;
                self.endpoint = None;
                if let Err(e) = self.reconfigure_output(true) {
                    // P1-6: Restore prior preferred device on open failure instead of leaving stale status.
                    self.preferred_device = prev_dev;
                    self.note = prev_note;
                    self.endpoint = None;
                    if self.reconfigure_output(true).is_err() {
                        self.fail(format!("Audio device switch failed: {e}"));
                    }
                    Err(e)
                } else {
                    Ok(())
                }
            }
            EngineCmd::DefaultDeviceChanged => self.handle_device_handoff(false),
            EngineCmd::SetPreviewClip { req_id, samples, sample_rate } => {
                self.set_preview_clip(req_id, samples, sample_rate)
            }
            EngineCmd::StopPreview => {
                if let Some(p) = &mut self.preview {
                    p.releasing = true;
                }
                Ok(())
            }
            EngineCmd::RadioStart { params, planner, arc, deck_a, deck_b } => {
                self.start_radio(params, planner, arc, deck_a, deck_b)
            }
            EngineCmd::RadioStop => {
                self.stop_radio();
                if let Some(s) = &self.smtc {
                    s.set_stopped();
                }
                Ok(())
            }
            EngineCmd::RadioSetArc { params, planner, arc } => {
                let scope_changed = self.radio_params.crate_type != params.crate_type
                    || self.radio_params.crate_value != params.crate_value
                    || self.radio_params.station != params.station
                    || self.radio_params.seed_track_id != params.seed_track_id
                    || self.radio_params.seed_query != params.seed_query;
                if let Some(bus) = self.radio_bus.as_mut() {
                    bus.bumper_mode = params.bumper_mode.clone();
                    bus.auto_chop = params.auto_chop;
                    bus.target_solo_pitch = Some(params.screw_bias_pct.clamp(RADIO_PITCH_MIN, RADIO_PITCH_MAX));
                }
                self.radio_params = params;
                self.radio_planner = planner;
                self.radio_queue = arc;
                self.radio_replenishing = false;
                // Invalidate any in-flight replenish or deck load from before this arc update.
                self.radio_gen = self.radio_gen.wrapping_add(1);
                self.deck_a_loading = None;
                self.deck_b_loading = None;
                if let Some(cued_slot) = self.radio_bus.as_ref().and_then(|b| {
                    if b.auto_xfade {
                        return None;
                    }
                    let slot = if b.active_deck == 'A' { 'B' } else { 'A' };
                    let empty = if slot == 'A' { b.deck_a.track.is_none() } else { b.deck_b.track.is_none() };
                    (scope_changed || empty).then_some(slot)
                }) {
                    self.load_next_into_slot(cued_slot);
                }
                self.emit_radio_state();
                Ok(())
            }
            EngineCmd::RadioDeckLoaded { gen, slot, track } => {
                if gen == self.radio_gen {
                    if let Some(bus) = self.radio_bus.as_mut() {
                        if slot == 'A' {
                            bus.deck_a.pitch_pct = track.meta.pitch_pct;
                            bus.deck_a.half_time = track.meta.half_time;
                            bus.deck_a.pos_frames = (track.meta.cue_in_ms as f64 * RADIO_SR as f64) / 1000.0;
                            bus.deck_a.track = Some(*track);
                            self.deck_a_loading = None;
                        } else {
                            bus.deck_b.pitch_pct = track.meta.pitch_pct;
                            bus.deck_b.half_time = track.meta.half_time;
                            bus.deck_b.pos_frames = (track.meta.cue_in_ms as f64 * RADIO_SR as f64) / 1000.0;
                            bus.deck_b.track = Some(*track);
                            self.deck_b_loading = None;
                        }
                        self.peaks_seq = self.peaks_seq.wrapping_add(1);
                        if let Some(with_bumper) = self.pending_drop.take() {
                            bus.trigger_fast_xfade(550, with_bumper);
                        }
                    }
                    self.emit_radio_state();
                    self.publish_status();
                }
                Ok(())
            }
            EngineCmd::RadioDeckLoadFailed { gen, slot } => {
                if gen == self.radio_gen {
                    if slot == 'A' {
                        self.deck_a_loading = None;
                    } else {
                        self.deck_b_loading = None;
                    }
                    self.pending_drop = None;
                    self.load_next_into_slot(slot);
                    self.emit_radio_state();
                }
                Ok(())
            }
            EngineCmd::RadioAppendArc { gen, replace, planner, arc } => {
                if gen == self.radio_gen {
                    self.radio_replenishing = false;
                    self.radio_planner = planner;
                    if replace {
                        self.radio_queue.clear();
                    }
                    let mut seen: HashSet<String> = self.radio_queue.iter().map(|x| x.track_id.clone()).collect();
                    if let Some(bus) = &self.radio_bus {
                        if let Some(ref ta) = bus.deck_a.track { seen.insert(ta.meta.track_id.clone()); }
                        if let Some(ref tb) = bus.deck_b.track { seen.insert(tb.meta.track_id.clone()); }
                    }
                    if let Some(ref la) = self.deck_a_loading { seen.insert(la.track_id.clone()); }
                    if let Some(ref lb) = self.deck_b_loading { seen.insert(lb.track_id.clone()); }
                    for item in arc {
                        if seen.insert(item.track_id.clone()) {
                            self.radio_queue.push(item);
                        }
                    }
                    if let Some(cued_slot) = self.radio_bus.as_ref().and_then(|b| {
                        let slot = if b.active_deck == 'A' { 'B' } else { 'A' };
                        let empty = if slot == 'A' { b.deck_a.track.is_none() && self.deck_a_loading.is_none() } else { b.deck_b.track.is_none() && self.deck_b_loading.is_none() };
                        empty.then_some(slot)
                    }) {
                        self.load_next_into_slot(cued_slot);
                    }
                    self.emit_radio_state();
                }
                Ok(())
            }
            EngineCmd::RadioReplenishFailed { gen } => {
                if gen == self.radio_gen {
                    self.radio_replenishing = false;
                }
                Ok(())
            }
            EngineCmd::RadioDeckAction(act) => {
                self.handle_radio_action(act);
                Ok(())
            }
            EngineCmd::Shutdown => {
                self.radio_bus = None;
                self.preview = None;
                self.fading_preview = None;
                self.duck_gain = 1.0;
                self.decode_worker.stop();
                self.finish_current(false);
                self.dsp_crossfade.reset_for_stream();
                self.out = None;
                return false;
            }
        };
        if let Err(e) = r {
            let _ = self.evt.send(EngineEvent::Error(e));
        }
        self.publish_status();
        true
    }

    fn set_playing(&mut self, playing: bool) -> Result<(), String> {
        if self.cur.is_none() && self.radio_bus.is_none() {
            self.playing = false;
            return Ok(());
        }
        if playing {
            self.reconfigure_output(false)?;
        }
        self.playing = playing;
        if let Some(o) = self.out.as_mut() {
            if playing {
                o.start()?;
            } else {
                o.pause()?;
            }
        }
        if let Some(s) = &self.smtc {
            s.set_playing(playing);
        }
        self.spec_playing.store(playing, Ordering::Relaxed);
        self.rt_pos.active.store(playing && self.cur.is_some() && self.radio_bus.is_none(), Ordering::Release);
        if !playing {
            self.last_wakeup_qpc = 0;
        }
        Ok(())
    }

    fn update_stem_warmth(&mut self) {
        let want_warm = self.stem_strip_open || !self.dsp_crossfade.is_unity_requested();
        self.stem_worker.set_warm(want_warm);
        if want_warm {
            let buffered_frames = self.src_avail() as u64;
            if let Some(cur) = self.cur.as_mut() {
                if cur.stem_stream.is_none() && self.fifo_ch > 0 && self.fifo_ch <= 2 {
                    let frame = cur.cursor_frames.saturating_add(buffered_frames);
                    let mut stream = self.decode_worker.seek_with_tee(
                        frame,
                        cur.meta.sample_rate,
                        self.fifo_ch,
                        true,
                    );
                    if buffered_frames < 1024 {
                        stream.wait_prefill(4096 * self.fifo_ch, Duration::from_millis(25));
                    }
                    let stem_stream = stream.stem_cons.take().and_then(|sc| {
                        self.stem_worker.attach(
                            stream.epoch,
                            stream.start_frame,
                            cur.meta.sample_rate,
                            self.fifo_ch,
                            Some(cur.stem_key.clone()),
                            sc,
                            stream.eof.clone(),
                            stream.dropped_stem_frames.clone(),
                        )
                    });
                    cur.stream = stream;
                    cur.stem_stream = stem_stream;
                }
            }
        } else {
            if let Some(cur) = self.cur.as_mut() {
                cur.stem_stream = None;
            }
            self.stem_worker.stop();
        }
    }

    fn seek(&mut self, ms: u64) -> Result<(), String> {
        if self.radio_bus.is_some() {
            let deck = DeckId::from_slot(self.bottom_bar_deck);
            self.handle_radio_action(RadioDeckAction::SeekDeck { deck, position_ms: ms });
            return Ok(());
        }
        let Some(cur) = self.cur.as_mut() else { return Ok(()) };
        let frame = ms * cur.meta.sample_rate as u64 / 1000;
        let warm = self.stem_worker.is_warm();
        let mut stream = self.decode_worker.seek_with_tee(frame, cur.meta.sample_rate, self.fifo_ch, warm);
        stream.wait_prefill(4096 * self.fifo_ch, Duration::from_millis(25));
        let stem_stream = stream.stem_cons.take().and_then(|sc| {
            self.stem_worker.attach(
                stream.epoch,
                stream.start_frame,
                cur.meta.sample_rate,
                self.fifo_ch,
                Some(cur.stem_key.clone()),
                sc,
                stream.eof.clone(),
                stream.dropped_stem_frames.clone(),
            )
        });
        cur.stream = stream;
        cur.stem_stream = stem_stream;
        cur.cursor_frames = frame;
        cur.seek_count = cur.seek_count.saturating_add(1);
        self.rt_pos.cursor_frames.store(frame, Ordering::Release);
        self.src_fifo.clear();
        self.rfrac = 0.0;
        self.draining = false;
        self.tail_cycles = 0;
        self.last_wakeup_qpc = 0;
        if let Some((t, _)) = self.pending_switch.take() {
            // P1-5: Only restore parked successor if no newer QueueNext superseded it.
            if self.next.is_none() {
                self.next = Some(t);
            }
        }
        if let Some(o) = self.out.as_mut() {
            o.flush()?;
        }
        self.emit_position();
        Ok(())
    }

    fn start_track(&mut self, track: PlayableTrack, dec: TrackDecoder, autoplay: bool) -> Result<(), String> {
        self.src_fifo.clear();
        self.rfrac = 0.0;
        self.draining = false;
        self.tail_cycles = 0;
        self.last_wakeup_qpc = 0;
        let meta = TrackMeta::from_decoder(&dec);
        self.fifo_ch = out_channels(meta.channels);
        let stem_key = Arc::new(StemTrackKey {
            track_id: track.id.clone(),
            path: track.path.clone(),
            cue_start: track.cue_start,
            cue_end: track.cue_end,
        });
        let warm = self.stem_worker.is_warm();
        let mut stream = self.decode_worker.attach_with_tee(dec, self.fifo_ch, warm);
        stream.wait_prefill(4096 * self.fifo_ch, Duration::from_millis(25));
        let stem_stream = stream.stem_cons.take().and_then(|sc| {
            self.stem_worker.attach(
                stream.epoch,
                stream.start_frame,
                meta.sample_rate,
                self.fifo_ch,
                Some(stem_key.clone()),
                sc,
                stream.eof.clone(),
                stream.dropped_stem_frames.clone(),
            )
        });
        let playback_seq = self.alloc_playback_seq();
        let sr = meta.sample_rate.max(1);
        let dur_ms = meta.total_frames.map(|f| f * 1000 / sr as u64).unwrap_or(DURATION_NONE);
        self.rt_pos.cursor_frames.store(0, Ordering::Release);
        self.rt_pos.sample_rate.store(sr, Ordering::Relaxed);
        self.rt_pos.duration_ms.store(dur_ms, Ordering::Relaxed);
        let _ = self.rt_bridge_tx.push(RtBridgeMsg::SetCurrentTrackId(Some(track.id.clone())));
        self.cur = Some(Current {
            playback_seq,
            track,
            stem_key,
            meta,
            stream,
            stem_stream,
            cursor_frames: 0,
            listened_frames: 0,
            seek_count: 0,
        });
        self.reconfigure_output(false)?;
        if let Some(o) = self.out.as_mut() {
            o.flush()?;
        }
        self.announce_started();
        self.set_playing(autoplay)
    }

    fn announce_started(&mut self) {
        let Some(cur) = &self.cur else { return };
        if let Some(s) = &self.smtc {
            s.set_metadata(&cur.track.title, &cur.track.artist, &cur.track.album);
        }
        let _ = self.evt.send(EngineEvent::TrackStarted {
            playback_seq: cur.playback_seq,
            track_id: cur.track.id.clone(),
            title: Some(cur.track.title.clone()),
            artist: Some(cur.track.artist.clone()),
            output_mode: self.mode_label(),
            listen_mode: cur.track.listen_mode.clone(),
            omakase_session: cur.track.omakase_session.clone(),
            varispeed_ratio: 1.0 + self.pitch as f64 / 100.0,
        });
    }

    /// Emits `TrackEnded` for the current track (if any) and clears it.
    fn finish_current(&mut self, completed: bool) {
        self.rt_pos.active.store(false, Ordering::Release);
        if let Some(cur) = self.cur.take() {
            let sr = cur.meta.sample_rate.max(1) as u64;
            let _ = self.evt.send(EngineEvent::TrackEnded {
                playback_seq: cur.playback_seq,
                track_id: cur.track.id,
                listened_ms: cur.listened_frames * 1000 / sr,
                duration_ms: cur.meta.total_frames.map(|f| f * 1000 / sr).unwrap_or(0),
                completed,
                seek_count: cur.seek_count,
            });
        }
    }

    /// Cleanly releases the active WASAPI handle and re-binds to the current default render device
    /// when Windows raises `OnDefaultDeviceChanged` or `AUDCLNT_E_DEVICE_INVALIDATED`.
    fn handle_device_handoff(&mut self, invalidated: bool) -> Result<(), String> {
        self.handoff_pending.store(false, Ordering::Release);
        let t0_raw = self.handoff_requested_qpc.swap(0, Ordering::AcqRel);
        let t0 = if t0_raw != 0 { t0_raw } else { rt_metrics::qpc_now_ticks() };
        if !invalidated && self.preferred_device.is_some() {
            // User pinned a specific named DAC; do not jump on Windows default-device changes.
            return Ok(());
        }
        if !invalidated {
            // Skip unnecessary Exclusive DAC teardown/reopen when a duplicate notification resolves
            // to the exact endpoint we already hold open.
            if let (Some(cur_ep), Ok(probe_ep)) = (
                self.endpoint.as_ref(),
                wasapi_out::select_endpoint_named(self.dac_locked, None),
            ) {
                if cur_ep.name == probe_ep.name && self.out.is_some() {
                    return Ok(());
                }
            }
        }
        let was_playing = self.playing;
        self.last_wakeup_qpc = 0;
        self.out = None;
        self.endpoint = None;
        if self.radio_bus.is_some() {
            self.ensure_endpoint()?;
            let ep = self.endpoint.as_ref().expect("endpoint");
            let mut out = AudioOutput::open_shared(ep, RADIO_SR, 2)?;
            if was_playing {
                out.start()?;
            }
            self.out = Some(out);
            self.rt_metrics.record_handoff_ns(rt_metrics::elapsed_ns_since(t0));
            self.publish_status();
            return Ok(());
        }
        if self.cur.is_some() {
            self.reconfigure_output(true)?;
            self.rt_metrics.record_handoff_ns(rt_metrics::elapsed_ns_since(t0));
            self.publish_status();
        }
        Ok(())
    }

    fn fail(&mut self, e: String) {
        let _ = self.evt.send(EngineEvent::Error(format!("audio output: {e}")));
        self.playing = false;
        self.out = None;
        self.endpoint = None; // device may have been invalidated; reselect next time
        self.spec_playing.store(false, Ordering::Relaxed);
        if let Some(s) = &self.smtc {
            s.set_playing(false);
        }
        self.publish_status();
    }

    // ---------------------------------------------------------------- output config

    fn ensure_endpoint(&mut self) -> Result<(), String> {
        if self.endpoint.is_none()
            || self.endpoint_hw_pref != self.dac_locked
            || self.endpoint_device_pref != self.preferred_device
        {
            self.out = None;
            self.endpoint = Some(wasapi_out::select_endpoint_named(
                self.dac_locked,
                self.preferred_device.as_deref(),
            )?);
            self.endpoint_hw_pref = self.dac_locked;
            self.endpoint_device_pref = self.preferred_device.clone();
        }
        Ok(())
    }

    /// (Re)opens the device for the current track's format. `force` reopens even if the
    /// current stream is already compatible (used on DAC lock toggles).
    fn reconfigure_output(&mut self, force: bool) -> Result<(), String> {
        let Some(cur) = &self.cur else {
            if force {
                self.out = None;
            }
            return Ok(());
        };
        let (sr, ch, bits) = (cur.meta.sample_rate, self.fifo_ch, cur.meta.bit_depth);
        if !force {
            if let Some(o) = &self.out {
                if self.output_compatible(o, sr, ch, bits) {
                    return Ok(());
                }
            }
        }
        let was_playing = self.playing;
        self.out = None; // release any exclusive hold before reopening
        self.ensure_endpoint()?;
        let ep = self.endpoint.as_ref().expect("endpoint");
        self.note = ep.fallback_note.clone();
        let out = if self.dac_locked {
            match AudioOutput::open_exclusive(ep, sr, ch, bits) {
                Ok(o) => o,
                Err(e) => {
                    self.note = Some(format!("Bit-perfect unavailable, using shared DSP: {e}"));
                    AudioOutput::open_shared(ep, sr, ch)?
                }
            }
        } else {
            AudioOutput::open_shared(ep, sr, ch)?
        };
        self.hpf = (0..ch)
            .map(|_| {
                let coeffs = Coefficients::<f32>::from_params(
                    Type::HighPass,
                    (sr as f32).hz(),
                    20.0f32.hz(),
                    Q_BUTTERWORTH_F32,
                )
                .expect("valid HPF coefficients");
                DirectForm2Transposed::<f32>::new(coeffs)
            })
            .collect();
        self.spec_rate.store(sr, Ordering::Relaxed);
        self.dsp_crossfade.reset_for_stream();
        self.last_wakeup_qpc = 0;
        let min_bytes = (out.buffer_frames * out.bytes_per_frame).max(1 << 17);
        if self.bytes.capacity() < min_bytes {
            self.bytes.reserve(min_bytes - self.bytes.len());
        }
        let min_pcm = (out.buffer_frames * out.channels).max(1 << 15);
        if self.exclusive_pcm.capacity() < min_pcm {
            self.exclusive_pcm.reserve(min_pcm - self.exclusive_pcm.len());
        }
        if self.dsp_scratch.capacity() < min_pcm {
            self.dsp_scratch.reserve(min_pcm - self.dsp_scratch.len());
        }
        self.out = Some(out);
        if was_playing {
            if let Some(o) = self.out.as_mut() {
                o.start()?;
            }
        }
        Ok(())
    }

    fn output_compatible(&self, o: &AudioOutput, sr: u32, ch: usize, bits: u32) -> bool {
        if o.sample_rate != sr || o.channels != ch {
            return false;
        }
        match o.kind {
            OutKind::Exclusive { valid_bits, .. } => self.dac_locked && bits <= valid_bits,
            OutKind::SharedFloat => !self.dac_locked || self.note.as_deref().is_some_and(|n| n.starts_with("Bit-perfect unavailable")),
        }
    }

    fn mode_label(&self) -> String {
        if self.radio_bus.is_some() {
            return "32f DJ".into();
        }
        match self.out.as_ref().map(|o| o.kind) {
            Some(OutKind::Exclusive { .. }) => {
                if self.dsp_crossfade.is_engaged() {
                    "DSP Active".into()
                } else {
                    "Bit-Perfect".into()
                }
            }
            _ if self.pitch != 0.0 => "DSP Pitch".into(),
            _ => "Shared".into(),
        }
    }

    // ---------------------------------------------------------------- FIFO

    fn src_avail(&self) -> usize {
        self.src_fifo.avail_frames(self.fifo_ch)
    }

    /// Makes at least `min_frames` available from the lock-free `rtrb` decode ring (crossing into
    /// the pre-opened queued track gaplessly on EOF when formats match). Never runs `symphonia` I/O,
    /// `Vec::drain`, or `wait_prefill` sleep on the RT thread; returns `Ok(false)` when nothing is
    /// currently available so `render_step` pads silence.
    fn fill_src(&mut self, min_frames: usize) -> Result<bool, String> {
        loop {
            if self.src_avail() >= min_frames {
                return Ok(true);
            }
            if self.draining {
                return Ok(self.src_avail() > 0);
            }
            let ch = self.fifo_ch.max(1);
            let avail = self.src_avail();
            let free_frames = self.src_fifo.free_samples() / ch;
            if free_frames == 0 {
                return Ok(avail > 0);
            }
            let want_frames = (min_frames - avail).max(2048).min(free_frames);
            let mut pulled = 0usize;
            let mut stream_eof = false;
            let mut stream_err: Option<String> = None;
            {
                let Some(cur) = self.cur.as_mut() else { return Ok(avail > 0) };
                let ring_samples = cur.stream.cons.slots();
                let take_frames = (ring_samples / ch).min(want_frames);
                let take_samples = take_frames * ch;
                if take_samples > 0 {
                    if let Ok(chunk) = cur.stream.cons.read_chunk(take_samples) {
                        let (s1, s2) = chunk.as_slices();
                        self.src_fifo.push_slice(s1);
                        self.src_fifo.push_slice(s2);
                        pulled = take_frames;
                        chunk.commit_all();
                    }
                }
                if pulled == 0 && cur.stream.is_eof() && cur.stream.cons.is_empty() {
                    stream_eof = true;
                    stream_err = cur.stream.take_error();
                }
            }
            if pulled > 0 {
                continue;
            }
            if let Some(err) = stream_err {
                let _ = self.evt.send(EngineEvent::Error(err));
            }
            if stream_eof {
                if !self.try_gapless()? {
                    self.draining = true;
                    return Ok(self.src_avail() > 0);
                }
                continue;
            }
            // Decode worker has not pushed enough yet; never block the RT thread.
            if self.src_avail() == 0 {
                self.rt_metrics.record_underrun();
            }
            return Ok(self.src_avail() > 0);
        }
    }

    /// Current decoder is exhausted: switch to the pre-opened queued track in O(1) without any
    /// disk I/O, sleep, mutex lock, or WinRT IPC on the RT thread. If the successor was not yet
    /// pre-opened or has an incompatible format, returns `Ok(false)` so `on_drained` handles it
    /// off-RT after the tail finishes.
    fn try_gapless(&mut self) -> Result<bool, String> {
        let Some(prep) = self.prepared_next.take() else {
            return Ok(false);
        };
        if prep.seq != self.next_seq.load(Ordering::Acquire) {
            return Ok(false);
        }
        self.next = None;
        let compatible = prep.prefill_ch == self.fifo_ch
            && self.out.as_ref().is_some_and(|o| {
                self.output_compatible(o, prep.meta.sample_rate, self.fifo_ch, prep.meta.bit_depth)
            });
        if !compatible {
            self.pending_switch = Some((prep.track, prep.dec));
            return Ok(false);
        }
        // Push already-decoded prefill frames straight into the circular FIFO (zero sleep).
        self.src_fifo.push_slice(&prep.prefill);
        let warm = self.stem_worker.is_warm();
        let mut stream = self.decode_worker.attach_with_tee_prefill(prep.dec, self.fifo_ch, warm, &prep.prefill);
        let stem_stream = stream.stem_cons.take().and_then(|sc| {
            self.stem_worker.attach(
                stream.epoch,
                0,
                prep.meta.sample_rate,
                self.fifo_ch,
                Some(prep.stem_key.clone()),
                sc,
                stream.eof.clone(),
                stream.dropped_stem_frames.clone(),
            )
        });
        let playback_seq = self.alloc_playback_seq();
        let sr = prep.meta.sample_rate.max(1);
        let dur_ms = prep.meta.total_frames.map(|f| f * 1000 / sr as u64).unwrap_or(DURATION_NONE);

        let ended = self.cur.take().map(|old| {
            let old_sr = old.meta.sample_rate.max(1) as u64;
            TrackEndedData {
                playback_seq: old.playback_seq,
                track_id: old.track.id,
                listened_ms: old.listened_frames * 1000 / old_sr,
                duration_ms: old.meta.total_frames.map(|f| f * 1000 / old_sr).unwrap_or(0),
                completed: true,
                seek_count: old.seek_count,
            }
        });
        let started = TrackStartedData {
            playback_seq,
            track_id: prep.track.id.clone(),
            title: prep.track.title.clone(),
            artist: prep.track.artist.clone(),
            album: prep.track.album.clone(),
            output_mode: self.mode_label(),
            listen_mode: prep.track.listen_mode.clone(),
            omakase_session: prep.track.omakase_session.clone(),
            varispeed_ratio: 1.0 + self.pitch as f64 / 100.0,
        };
        self.rt_pos.cursor_frames.store(0, Ordering::Release);
        self.rt_pos.sample_rate.store(sr, Ordering::Relaxed);
        self.rt_pos.duration_ms.store(dur_ms, Ordering::Relaxed);
        self.cur = Some(Current {
            playback_seq,
            track: prep.track,
            stem_key: prep.stem_key,
            meta: prep.meta,
            stream,
            stem_stream,
            cursor_frames: 0,
            listened_frames: 0,
            seek_count: 0,
        });
        let status = Box::new(self.build_status());
        let _ = self.rt_bridge_tx.push(RtBridgeMsg::GaplessSwapped { ended, started, status });
        Ok(true)
    }

    fn on_drained(&mut self) -> Result<(), String> {
        self.finish_current(true);
        if let Some((track, dec)) = self.pending_switch.take() {
            let r = self.start_track(track, dec, true);
            self.publish_status();
            return r;
        }
        if let Some(next) = self.next.take() {
            match TrackDecoder::open(&next.path, next.cue_start, next.cue_end, next.catalog_bit_depth) {
                Ok(dec) => {
                    let r = self.start_track(next, dec, true);
                    self.publish_status();
                    return r;
                }
                Err(e) => {
                    let _ = self.evt.send(EngineEvent::Error(e));
                }
            }
        }
        self.playing = false;
        self.draining = false;
        if let Some(o) = self.out.as_mut() {
            o.pause()?;
        }
        self.spec_playing.store(false, Ordering::Relaxed);
        if let Some(s) = &self.smtc {
            s.set_stopped();
        }
        self.publish_status();
        Ok(())
    }

    fn consumed(&mut self, frames: usize) {
        if let Some(cur) = self.cur.as_mut() {
            cur.cursor_frames = cur.cursor_frames.saturating_add(frames as u64);
            cur.listened_frames += frames as u64;
            self.rt_pos.cursor_frames.store(cur.cursor_frames, Ordering::Release);
        }
    }

    // ---------------------------------------------------------------- render

    fn render_step(&mut self) -> Result<(), String> {
        let (kind, ch, bpf, out_sr_u32) = {
            let out = self.out.as_ref().expect("output");
            // Clamped <= 20 ms so unplugged/stalled DACs never add a 200 ms handoff stall.
            out.wait(20);
            (out.kind, out.channels, out.bytes_per_frame, out.sample_rate)
        };
        let n = self.out.as_ref().expect("output").available_frames()?;
        if n == 0 {
            return Ok(());
        }
        let rt_start = rt_metrics::qpc_now_ticks();
        let period_ns = rt_metrics::deadline_ns_for_frames(n, out_sr_u32);
        if self.playing && self.last_wakeup_qpc > 0 {
            let inter_ns = rt_metrics::ticks_to_ns(rt_start.saturating_sub(self.last_wakeup_qpc));
            self.rt_metrics.record_inter_wakeup(inter_ns, period_ns);
        }
        self.last_wakeup_qpc = rt_start;
        self.bytes.clear();
        if self.radio_bus.is_some() && matches!(kind, OutKind::SharedFloat) {
            let out_sr = self.out.as_ref().map(|o| o.sample_rate as f32).unwrap_or(RADIO_SR as f32).max(8000.0);
            let vol = self.volume.powi(3);
            if !self.playing {
                for _ in 0..n {
                    let prev = self.next_preview_frame(out_sr);
                    for c in 0..ch {
                        let s = (prev[c.min(1)] * vol).clamp(-0.99, 0.99);
                        self.bytes.extend_from_slice(&s.to_le_bytes());
                    }
                }
                self.out.as_mut().expect("output").write(&self.bytes, n)?;
                self.rt_metrics.record_cycle(rt_start, n, out_sr_u32);
                if self.preview.is_none() && self.fading_preview.is_none() {
                    if let Some(o) = self.out.as_mut() {
                        let _ = o.pause();
                    }
                }
                return Ok(());
            }
            for _ in 0..n {
                let (l, r, _) = self.radio_bus.as_mut().expect("radio_bus").render_frame();
                let duck = self.step_duck_gain(out_sr);
                let prev = self.next_preview_frame(out_sr);
                let sl = ((l * duck + prev[0]) * vol).clamp(-0.99, 0.99);
                let sr = ((r * duck + prev[1]) * vol).clamp(-0.99, 0.99);
                for c in 0..ch {
                    let s = if c == 0 { sl } else { sr };
                    self.bytes.extend_from_slice(&s.to_le_bytes());
                }
                let _ = self.spec_tx.push(0.5 * (sl + sr));
            }
            self.out.as_mut().expect("output").write(&self.bytes, n)?;
            self.rt_metrics.record_cycle(rt_start, n, out_sr_u32);
            let finished = if let Some(bus) = self.radio_bus.as_mut() {
                if bus.crossfader >= 0.85 && bus.deck_b.track.is_some() {
                    self.bottom_bar_deck = 'B';
                } else if bus.crossfader <= 0.15 && bus.deck_a.track.is_some() {
                    self.bottom_bar_deck = 'A';
                }
                if bus.transition_done {
                    bus.complete_transition()
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((tid, l_ms, d_ms, played_item, next_slot)) = finished {
                self.radio_played.insert(0, played_item);
                if self.radio_played.len() > 50 {
                    self.radio_played.truncate(50);
                }
                let ended_seq = self.radio_active_seq;
                let _ = self.evt.send(EngineEvent::TrackEnded {
                    playback_seq: ended_seq,
                    track_id: tid,
                    listened_ms: l_ms,
                    duration_ms: d_ms,
                    completed: true,
                    seek_count: 0,
                });
                let next_radio_info = self.radio_bus.as_ref().and_then(|bus| {
                    let active_voice = if bus.active_deck == 'B' { &bus.deck_b } else { &bus.deck_a };
                    active_voice.track.as_ref().map(|ta| {
                        (
                            bus.active_deck,
                            ta.meta.track_id.clone(),
                            ta.meta.title.clone(),
                            ta.meta.artist.clone(),
                            ta.meta.album.clone(),
                            active_voice.ratio(),
                        )
                    })
                });
                if let Some((active_deck, track_id, title, artist, album, ratio)) = next_radio_info {
                    self.bottom_bar_deck = active_deck;
                    let new_seq = self.alloc_playback_seq();
                    self.radio_active_seq = new_seq;
                    if let Some(s) = &self.smtc {
                        s.set_metadata(&title, &artist, &album);
                    }
                    let _ = self.evt.send(EngineEvent::TrackStarted {
                        playback_seq: new_seq,
                        track_id,
                        title: Some(title),
                        artist: Some(artist),
                        output_mode: "32f DJ".into(),
                        listen_mode: Some("pirate_radio".into()),
                        omakase_session: None,
                        varispeed_ratio: ratio,
                    });
                }
                self.load_next_into_slot(next_slot);
                self.publish_status();
                self.emit_radio_state();
            }
            if self.last_pos_emit.elapsed() >= Duration::from_millis(100) {
                self.emit_radio_state();
                self.emit_position();
            }
            return Ok(());
        }
        let produced = if self.tail_cycles > 0 {
            0
        } else {
            match kind {
                OutKind::Exclusive { store_bits, valid_bits } => {
                    self.render_exclusive(n, ch, store_bits, valid_bits, out_sr_u32)?
                }
                OutKind::SharedFloat => self.render_shared(n, ch)?,
            }
        };
        if produced < n {
            if matches!(kind, OutKind::SharedFloat)
                && (self.preview.is_some() || self.fading_preview.is_some())
                && !self.dac_locked
            {
                let out_sr = self.out.as_ref().map(|o| o.sample_rate as f32).unwrap_or(48_000.0).max(8000.0);
                let vol = self.volume.powi(3);
                for _ in produced..n {
                    let prev = self.next_preview_frame(out_sr);
                    for c in 0..ch {
                        let s = (prev[c.min(1)] * vol).clamp(-0.99, 0.99);
                        self.bytes.extend_from_slice(&s.to_le_bytes());
                    }
                }
            } else {
                self.bytes.resize(self.bytes.len() + (n - produced) * bpf, 0);
            }
        }
        self.out.as_mut().expect("output").write(&self.bytes, n)?;
        self.rt_metrics.record_cycle(rt_start, n, out_sr_u32);

        if !self.playing && self.preview.is_none() && self.fading_preview.is_none() {
            if let Some(o) = self.out.as_mut() {
                let _ = o.pause();
            }
        }

        if self.draining && self.src_avail() == 0 {
            // Let the device play out what is already queued before stopping.
            self.tail_cycles += 1;
            if self.tail_cycles >= 4 {
                self.tail_cycles = 0;
                self.on_drained()?;
            }
        }
        Ok(())
    }

    fn start_radio(
        &mut self,
        params: RadioParams,
        planner: String,
        arc: Vec<RadioArcItem>,
        deck_a: Option<PreparedDeckTrack>,
        deck_b: Option<PreparedDeckTrack>,
    ) -> Result<(), String> {
        self.clear_preview_state();
        self.finish_current(false);
        self.out = None;
        self.ensure_endpoint()?;
        let ep = self.endpoint.as_ref().expect("endpoint");
        let mut out = AudioOutput::open_shared(ep, RADIO_SR, 2)?;
        out.start()?;
        if self.prior_dac_locked.is_none() {
            self.prior_dac_locked = Some(self.dac_locked);
        }
        self.dac_locked = false;
        self.spec_rate.store(RADIO_SR, Ordering::Relaxed);
        self.out = Some(out);
        self.playing = true;
        self.spec_playing.store(true, Ordering::Relaxed);

        self.radio_gen = self.radio_gen.wrapping_add(1);
        self.deck_a_loading = None;
        self.deck_b_loading = None;
        self.pending_drop = None;
        self.radio_replenishing = false;
        self.radio_history.clear();
        self.radio_played.clear();
        self.bottom_bar_deck = 'A';

        let mut bus = RadioBus::new();
        bus.bumper_mode = params.bumper_mode.clone();
        bus.auto_chop = params.auto_chop;
        bus.target_solo_pitch = Some(params.screw_bias_pct.clamp(RADIO_PITCH_MIN, RADIO_PITCH_MAX));
        bus.deck_a.pitch_pct = params.screw_bias_pct.clamp(RADIO_PITCH_MIN, RADIO_PITCH_MAX);
        if let Some(a) = deck_a {
            bus.deck_a.pitch_pct = a.meta.pitch_pct;
            bus.deck_a.half_time = a.meta.half_time;
            bus.deck_a.pos_frames = (a.meta.cue_in_ms as f64 * RADIO_SR as f64) / 1000.0;
            if let Ok(mut dp) = self.deck_peaks.lock() {
                let (ref mut order, ref mut map) = *dp;
                if !map.contains_key(&a.meta.track_id) {
                    if order.len() >= 28 {
                        if let Some(old) = order.pop_front() {
                            map.remove(&old);
                        }
                    }
                    order.push_back(a.meta.track_id.clone());
                }
                map.insert(a.meta.track_id.clone(), a.peaks_50hz.clone());
            }
            if let Some(s) = &self.smtc {
                s.set_metadata(&a.meta.title, &a.meta.artist, &a.meta.album);
            }
            self.radio_history.push_back(a.meta.track_id.clone());
            let new_seq = self.alloc_playback_seq();
            self.radio_active_seq = new_seq;
            let _ = self.evt.send(EngineEvent::TrackStarted {
                playback_seq: new_seq,
                track_id: a.meta.track_id.clone(),
                title: Some(a.meta.title.clone()),
                artist: Some(a.meta.artist.clone()),
                output_mode: "32f DJ".into(),
                listen_mode: Some("pirate_radio".into()),
                omakase_session: None,
                varispeed_ratio: bus.deck_a.ratio(),
            });
            bus.deck_a.track = Some(a);
        }
        if let Some(b) = deck_b {
            bus.deck_b.pitch_pct = b.meta.pitch_pct;
            bus.deck_b.half_time = b.meta.half_time;
            bus.deck_b.pos_frames = (b.meta.cue_in_ms as f64 * RADIO_SR as f64) / 1000.0;
            if let Ok(mut dp) = self.deck_peaks.lock() {
                let (ref mut order, ref mut map) = *dp;
                if !map.contains_key(&b.meta.track_id) {
                    if order.len() >= 28 {
                        if let Some(old) = order.pop_front() {
                            map.remove(&old);
                        }
                    }
                    order.push_back(b.meta.track_id.clone());
                }
                map.insert(b.meta.track_id.clone(), b.peaks_50hz.clone());
            }
            self.radio_history.push_back(b.meta.track_id.clone());
            bus.deck_b.track = Some(b);
        }
        self.peaks_seq = self.peaks_seq.wrapping_add(1);
        if params.bumper_mode != "off" {
            bus.bumper.trigger(850);
        }
        self.radio_params = params;
        self.radio_planner = planner;
        self.radio_queue = arc;
        self.radio_bus = Some(bus);
        if self.radio_bus.as_ref().is_some_and(|b| b.deck_b.track.is_none()) && !self.radio_queue.is_empty() {
            self.load_next_into_slot('B');
        }
        self.maybe_request_replenish(None);
        self.emit_radio_state();
        self.publish_status();
        Ok(())
    }

    fn load_next_into_slot(&mut self, slot: char) {
        if self.radio_queue.is_empty() {
            self.maybe_request_replenish(None);
            return;
        }
        let meta = self.radio_queue.remove(0);
        if self.radio_history.len() >= 48 {
            self.radio_history.pop_front();
        }
        self.radio_history.push_back(meta.track_id.clone());
        if slot == 'A' {
            self.deck_a_loading = Some(meta.clone());
        } else {
            self.deck_b_loading = Some(meta.clone());
        }
        let _ = self.radio_load_tx.send(RadioLoadReq {
            gen: self.radio_gen,
            slot,
            meta,
        });
        self.maybe_request_replenish(None);
    }

    fn maybe_request_replenish(&mut self, disliked: Option<String>) {
        if self.radio_bus.is_none() {
            return;
        }
        if disliked.is_none() && (self.radio_queue.len() >= 5 || self.radio_replenishing) {
            return;
        }
        let (tail_id, tail_pitch, tail_ht) = if let Some(last) = self.radio_queue.last() {
            (Some(last.track_id.clone()), last.pitch_pct, last.half_time)
        } else if let Some(ref lb) = self.deck_b_loading {
            (Some(lb.track_id.clone()), lb.pitch_pct, lb.half_time)
        } else if let Some(ref la) = self.deck_a_loading {
            (Some(la.track_id.clone()), la.pitch_pct, la.half_time)
        } else if let Some(ref tb) = self.radio_bus.as_ref().and_then(|b| b.deck_b.track.as_ref()) {
            (Some(tb.meta.track_id.clone()), tb.meta.pitch_pct, tb.meta.half_time)
        } else if let Some(ref ta) = self.radio_bus.as_ref().and_then(|b| b.deck_a.track.as_ref()) {
            (Some(ta.meta.track_id.clone()), ta.meta.pitch_pct, ta.meta.half_time)
        } else {
            (None, self.radio_params.screw_bias_pct, false)
        };
        let mut exclude_ids: Vec<String> = self.radio_history.iter().cloned().collect();
        for q in &self.radio_queue {
            exclude_ids.push(q.track_id.clone());
        }
        self.radio_replenishing = true;
        let _ = self.evt.send(EngineEvent::RadioNeedReplenish {
            gen: self.radio_gen,
            params: self.radio_params.clone(),
            tail_track_id: tail_id,
            tail_pitch_pct: tail_pitch,
            tail_half_time: tail_ht,
            exclude_ids,
            disliked_track_id: disliked,
        });
    }

    fn stop_radio(&mut self) {
        if let Some(bus) = self.radio_bus.take() {
            let active_voice = if bus.active_deck == 'B' { &bus.deck_b } else { &bus.deck_a };
            if let Some(ref t) = active_voice.track {
                let listened_ms = (active_voice.listened_frames * 1000) / RADIO_SR as u64;
                let _ = self.evt.send(EngineEvent::TrackEnded {
                    playback_seq: self.radio_active_seq,
                    track_id: t.meta.track_id.clone(),
                    listened_ms,
                    duration_ms: t.duration_ms,
                    completed: false,
                    seek_count: 0,
                });
            }
        }
        self.radio_gen = self.radio_gen.wrapping_add(1);
        self.deck_a_loading = None;
        self.deck_b_loading = None;
        self.pending_drop = None;
        self.radio_replenishing = false;
        self.radio_queue.clear();
        self.clear_preview_state();
        self.playing = false;
        self.spec_playing.store(false, Ordering::Relaxed);
        if let Some(prior) = self.prior_dac_locked.take() {
            self.dac_locked = prior;
        }
        self.out = None;
        self.emit_radio_state();
    }

    fn handle_radio_action(&mut self, act: RadioDeckAction) {
        let Some(bus) = self.radio_bus.as_mut() else { return };
        match act {
            RadioDeckAction::SetPitch { deck, pitch_pct } => {
                let current = if deck == DeckId::B { bus.deck_b.pitch_pct } else { bus.deck_a.pitch_pct };
                let p = super::finite_or(pitch_pct, current).clamp(RADIO_PITCH_MIN, RADIO_PITCH_MAX);
                if deck == DeckId::B {
                    bus.deck_b.pitch_pct = p;
                    bus.deck_b.manual_pitch = true;
                } else {
                    bus.deck_a.pitch_pct = p;
                    bus.deck_a.manual_pitch = true;
                }
                if (deck == DeckId::B && bus.active_deck == 'B') || (deck != DeckId::B && bus.active_deck == 'A') {
                    self.radio_params.screw_bias_pct = p;
                    bus.target_solo_pitch = Some(p);
                }
            }
            RadioDeckAction::ToggleHalfTime { deck } => {
                if deck == DeckId::B {
                    bus.deck_b.half_time = !bus.deck_b.half_time;
                } else {
                    bus.deck_a.half_time = !bus.deck_a.half_time;
                }
            }
            RadioDeckAction::ToggleHoldA => {
                if bus.active_deck == 'B' {
                    bus.deck_b.hold = !bus.deck_b.hold;
                } else {
                    bus.deck_a.hold = !bus.deck_a.hold;
                }
            }
            RadioDeckAction::ToggleHold { deck } => {
                if deck == DeckId::B {
                    bus.deck_b.hold = !bus.deck_b.hold;
                } else {
                    bus.deck_a.hold = !bus.deck_a.hold;
                }
            }
            RadioDeckAction::SetCrossfader { value } => {
                bus.auto_mix = false;
                bus.auto_xfade = false;
                bus.crossfader = super::finite_or(value, bus.crossfader).clamp(0.0, 1.0);
                bus.bass_owner = if bus.crossfader >= 0.5 { 'B' } else { 'A' };
            }
            RadioDeckAction::SetAutoMix { enabled } => {
                bus.auto_mix = enabled;
                if enabled && !bus.auto_xfade {
                    let target = if bus.active_deck == 'B' { 1.0 } else { 0.0 };
                    if (bus.crossfader - target).abs() > 0.01 {
                        bus.crossfader = target;
                        bus.bass_owner = bus.active_deck;
                    }
                }
            }
            RadioDeckAction::SetAutoChop { enabled } => {
                self.radio_params.auto_chop = enabled;
                bus.auto_chop = enabled;
            }
            RadioDeckAction::SeekDeck { deck, position_ms } => {
                let is_b = deck == DeckId::B;
                let is_cued = (is_b && bus.active_deck == 'A') || (!is_b && bus.active_deck == 'B');
                let v = if is_b { &mut bus.deck_b } else { &mut bus.deck_a };
                if let Some(ref mut t) = v.track {
                    let ms = position_ms.min(t.duration_ms.saturating_sub(250));
                    v.pos_frames = (ms as f64 * RADIO_SR as f64) / 1000.0;
                    v.chop_pos = v.chop_len;
                    v.next_auto_chop_beat = None;
                    if is_cued {
                        t.meta.cue_in_ms = ms;
                    } else if ms >= t.meta.cue_out_ms.saturating_sub(2000) {
                        v.seeked_past_cue = true;
                    }
                }
                self.emit_position();
            }
            RadioDeckAction::SetBassOwner { deck } => {
                bus.bass_owner = if deck == DeckId::B { 'B' } else { 'A' };
            }
            RadioDeckAction::TriggerChop { beats } => {
                let b = beats.unwrap_or(1.0);
                if bus.active_deck == 'B' {
                    bus.deck_b.trigger_chop(b);
                } else {
                    bus.deck_a.trigger_chop(b);
                }
            }
            RadioDeckAction::DropNext => {
                bus.auto_mix = true;
                let incoming_slot = if bus.active_deck == 'A' { 'B' } else { 'A' };
                let incoming_ready = if incoming_slot == 'B' { bus.deck_b.track.is_some() } else { bus.deck_a.track.is_some() };
                if incoming_ready {
                    bus.trigger_fast_xfade(700, false);
                } else {
                    self.pending_drop = Some(false);
                    let is_loading = if incoming_slot == 'B' { self.deck_b_loading.is_some() } else { self.deck_a_loading.is_some() };
                    if !is_loading {
                        self.load_next_into_slot(incoming_slot);
                    }
                }
            }
            RadioDeckAction::DislikeCut { track_id } => {
                bus.auto_mix = true;
                let incoming_slot = if bus.active_deck == 'A' { 'B' } else { 'A' };
                let incoming_ready = if incoming_slot == 'B' { bus.deck_b.track.is_some() } else { bus.deck_a.track.is_some() };
                if incoming_ready {
                    bus.trigger_fast_xfade(700, true);
                } else {
                    self.pending_drop = Some(true);
                    let is_loading = if incoming_slot == 'B' { self.deck_b_loading.is_some() } else { self.deck_a_loading.is_some() };
                    if !is_loading {
                        self.load_next_into_slot(incoming_slot);
                    }
                }
                self.maybe_request_replenish(track_id);
            }
            RadioDeckAction::EjectQueue { index } => {
                if index < self.radio_queue.len() {
                    self.radio_queue.remove(index);
                    self.maybe_request_replenish(None);
                }
            }
            RadioDeckAction::RerollB | RadioDeckAction::RerollCued => {
                let incoming_slot = if bus.active_deck == 'A' { 'B' } else { 'A' };
                if !self.radio_queue.is_empty() {
                    if incoming_slot == 'B' {
                        bus.deck_b.track = None;
                    } else {
                        bus.deck_a.track = None;
                    }
                    self.load_next_into_slot(incoming_slot);
                }
            }
        }
        self.emit_radio_state();
    }

    fn emit_radio_state(&mut self) {
        let deck_snap = |v: Option<&super::radio::DeckVoice>| -> RadioDeckSnapshot {
            let Some(v) = v else { return RadioDeckSnapshot::default() };
            let Some(ref t) = v.track else {
                return RadioDeckSnapshot { pitch_pct: v.pitch_pct, half_time: v.half_time, hold: v.hold, ..Default::default() };
            };
            let (sk, semis) = shift_camelot(&t.meta.base_key, v.pitch_pct);
            let pos_ms = ((v.pos_frames * 1000.0) / RADIO_SR as f64) as u64;
            let next_chop_ms = if self.radio_bus.as_ref().is_some_and(|b| b.auto_chop && !b.auto_xfade) {
                v.next_auto_chop_beat.and_then(|nb| {
                    let src_beat = (60.0 / t.meta.bpm.max(45.0)) * RADIO_SR as f64;
                    let ms = ((t.phi_0_frames + nb as f64 * src_beat) * 1000.0 / RADIO_SR as f64).max(0.0) as u64;
                    (ms > pos_ms && ms < t.meta.cue_out_ms).then_some(ms)
                })
            } else {
                None
            };
            RadioDeckSnapshot {
                track_id: Some(t.meta.track_id.clone()),
                title: t.meta.title.clone(),
                artist: t.meta.artist.clone(),
                album: t.meta.album.clone(),
                base_bpm: t.meta.bpm,
                effective_bpm: (t.meta.bpm * v.ratio() * 10.0).round() / 10.0,
                pitch_pct: v.pitch_pct,
                half_time: v.half_time,
                base_key: t.meta.base_key.clone(),
                shifted_key: sk,
                semitones: semis,
                position_ms: pos_ms,
                duration_ms: t.duration_ms,
                cue_in_ms: t.meta.cue_in_ms,
                cue_out_ms: t.meta.cue_out_ms,
                hold: v.hold,
                is_5star: t.meta.is_5star,
                is_unheard: t.meta.is_unheard,
                next_chop_ms,
            }
        };
        let deck_b_snap = if self.radio_bus.as_ref().is_some_and(|b| b.deck_b.track.is_some()) {
            deck_snap(self.radio_bus.as_ref().map(|b| &b.deck_b))
        } else if let Some(ref m) = self.deck_b_loading {
            let (sk, semis) = shift_camelot(&m.base_key, m.pitch_pct);
            RadioDeckSnapshot {
                track_id: Some(m.track_id.clone()),
                title: m.title.clone(),
                artist: m.artist.clone(),
                album: m.album.clone(),
                base_bpm: m.bpm,
                effective_bpm: m.effective_bpm,
                pitch_pct: m.pitch_pct,
                half_time: m.half_time,
                base_key: m.base_key.clone(),
                shifted_key: sk,
                semitones: semis,
                position_ms: m.cue_in_ms,
                duration_ms: m.cue_out_ms.saturating_add(10_000),
                cue_in_ms: m.cue_in_ms,
                cue_out_ms: m.cue_out_ms,
                hold: false,
                is_5star: m.is_5star,
                is_unheard: m.is_unheard,
                next_chop_ms: None,
            }
        } else {
            deck_snap(self.radio_bus.as_ref().map(|b| &b.deck_b))
        };
        let deck_a_snap = if self.radio_bus.as_ref().is_some_and(|b| b.deck_a.track.is_some()) {
            deck_snap(self.radio_bus.as_ref().map(|b| &b.deck_a))
        } else if let Some(ref m) = self.deck_a_loading {
            let (sk, semis) = shift_camelot(&m.base_key, m.pitch_pct);
            RadioDeckSnapshot {
                track_id: Some(m.track_id.clone()),
                title: m.title.clone(),
                artist: m.artist.clone(),
                album: m.album.clone(),
                base_bpm: m.bpm,
                effective_bpm: m.effective_bpm,
                pitch_pct: m.pitch_pct,
                half_time: m.half_time,
                base_key: m.base_key.clone(),
                shifted_key: sk,
                semitones: semis,
                position_ms: m.cue_in_ms,
                duration_ms: m.cue_out_ms.saturating_add(10_000),
                cue_in_ms: m.cue_in_ms,
                cue_out_ms: m.cue_out_ms,
                hold: false,
                is_5star: m.is_5star,
                is_unheard: m.is_unheard,
                next_chop_ms: None,
            }
        } else {
            deck_snap(self.radio_bus.as_ref().map(|b| &b.deck_a))
        };
        let (chop_active, chop_pattern, chop_delay_ms, chop_seq) = if let Some(b) = self.radio_bus.as_ref() {
            let v = if b.active_deck == 'B' { &b.deck_b } else { &b.deck_a };
            let active = v.chop_pos < v.chop_len;
            let seq = b.deck_a.chop_count.wrapping_add(b.deck_b.chop_count);
            if active {
                (
                    true,
                    Some(v.pattern_label().to_string()),
                    ((v.chop_delay_src * 1000.0) / RADIO_SR as f64) as u64,
                    seq,
                )
            } else {
                (false, None, 0, seq)
            }
        } else {
            (false, None, 0, 0)
        };
        let payload = RadioStatePayload {
            active: self.radio_bus.is_some(),
            playing: self.playing && self.radio_bus.is_some(),
            planner: self.radio_planner.clone(),
            params: self.radio_params.clone(),
            deck_a: deck_a_snap,
            deck_b: deck_b_snap,
            active_deck: self.radio_bus.as_ref().map_or(DeckId::A, |b| DeckId::from_slot(b.active_deck)),
            auto_mix: self.radio_bus.as_ref().map(|b| b.auto_mix).unwrap_or(true),
            chop_active,
            chop_pattern,
            chop_delay_ms,
            chop_seq,
            peaks_seq: self.peaks_seq,
            crossfader: self.radio_bus.as_ref().map(|b| b.crossfader).unwrap_or(0.0),
            bass_owner: self.radio_bus.as_ref().map(|b| b.bass_owner.to_string()).unwrap_or_else(|| "A".into()),
            lufs_out: -14.0,
            limiter_gr_db: self.radio_bus.as_ref().map(|b| b.limiter.last_gr_db).unwrap_or(0.0),
            vocal_clash: 0.04,
            queue: self.radio_queue.clone(),
            played: self.radio_played.clone(),
        };
        if let Ok(mut g) = self.last_radio_state.lock() {
            *g = payload.clone();
        }
        let _ = self.evt.send(EngineEvent::RadioState(payload));
    }

    /// Pulls `got` frame-aligned 4-stem frames into `self.stem_scratch[..got * ch]` if `stem_worker`
    /// is caught up to `cur.cursor_frames`. Returns `true` when `self.stem_scratch[..got * ch]` is valid.
    /// Peeks how many contiguous aligned stem frames are ready at `cur.cursor_frames`,
    /// along with whether the current stem stream has emitted its first frame yet.
    fn peek_aligned_stem_frames(&mut self, ch: usize) -> (usize, bool) {
        let Some(cur) = self.cur.as_mut() else {
            return (0, true);
        };
        let Some(ss) = cur.stem_stream.as_mut() else {
            return (0, true);
        };
        if ss.epoch != cur.stream.epoch || ss.is_desynced() || ss.is_eof() {
            return (0, true);
        }
        let avail = ss.peek_aligned_frames(cur.cursor_frames, ch);
        (avail, ss.has_emitted_first_frame)
    }

    /// Pulls `got` frame-aligned stem samples into `self.stem_scratch`.
    /// Returns `(has_stems, transitioned_to_ready)`.
    fn pull_aligned_stems(&mut self, got: usize, ch: usize) -> (bool, bool) {
        let got_samples = got * ch;
        let Some(cur) = self.cur.as_mut() else {
            return (false, false);
        };
        let Some(ss) = cur.stem_stream.as_mut() else {
            return (false, false);
        };
        if ss.epoch == cur.stream.epoch && ss.align_to_frame(cur.cursor_frames, ch) {
            if ss.cons.slots() >= got_samples {
                self.stem_scratch.resize(got_samples, [0.0; STEM_COUNT]);
                if let Ok(chunk) = ss.cons.read_chunk(got_samples) {
                    let (s1, s2) = chunk.as_slices();
                    self.stem_scratch[..s1.len()].copy_from_slice(s1);
                    self.stem_scratch[s1.len()..got_samples].copy_from_slice(s2);
                    chunk.commit_all();
                    ss.next_frame += got as u64;
                    let first_ready = !ss.has_emitted_first_frame;
                    ss.has_emitted_first_frame = true;
                    return (true, first_ready);
                }
            } else {
                self.stem_worker.record_underrun();
            }
        }
        (false, false)
    }

    fn render_exclusive(
        &mut self,
        n: usize,
        ch: usize,
        store_bits: u32,
        valid_bits: u32,
        sample_rate: u32,
    ) -> Result<usize, String> {
        const EXCLUSIVE_PREVIEW_GAIN: f32 = 0.501_187_2; // -6 dBFS audition level
        let bps = (store_bits / 8) as usize;
        let total_bytes = n * ch * bps;
        debug_assert!(self.bytes.capacity() >= total_bytes);
        self.bytes.resize(total_bytes, 0);
        let mut produced = 0;
        let mut byte_off = 0usize;
        let mut badge_changed = false;

        // P1-1: Support hover-audition while main track is paused in Exclusive mode.
        if !self.playing {
            let audition_active = self.preview.is_some() || self.fading_preview.is_some();
            if !audition_active && self.dsp_crossfade.is_bypass() {
                self.bytes.clear();
                return Ok(0);
            }
            let samples = n * ch;
            self.exclusive_pcm.resize(samples, 0);
            self.exclusive_pcm[..samples].fill(0);
            self.audition_scratch.resize(samples, 0.0);
            let out_sr = sample_rate.max(8000) as f32;
            for f in 0..n {
                let _ = self.step_duck_gain(out_sr);
                let prev = self.next_preview_frame(out_sr);
                for c in 0..ch {
                    self.audition_scratch[f * ch + c] = prev[c.min(1)] * EXCLUSIVE_PREVIEW_GAIN;
                }
            }
            self.dsp_scratch.resize(samples, 0);
            if self.dsp_crossfade.process_block(
                &self.exclusive_pcm[..samples],
                None,
                Some(&self.audition_scratch[..samples]),
                1.0,
                self.preview.is_some() || self.fading_preview.is_some(),
                ch,
                sample_rate,
                valid_bits,
                &mut self.dsp_scratch[..samples],
            ) {
                badge_changed = true;
            }
            let written = wasapi_out::pack_int_into(
                &self.dsp_scratch[..samples],
                store_bits,
                &mut self.bytes[..total_bytes],
            );
            self.bytes.truncate(written);
            if badge_changed {
                let _ = self.rt_bridge_tx.push(RtBridgeMsg::StatusSnapshot(Box::new(self.build_status())));
            }
            return Ok(n);
        }

        while produced < n {
            if self.src_avail() == 0 && !self.fill_src(n - produced)? {
                break;
            }
            let mut take = self.src_avail().min(n - produced);
            let audition_active = self.preview.is_some() || self.fading_preview.is_some();
            let ducking = audition_active || self.duck_gain < 0.999_95;
            let (avail_stems, has_emitted_first_frame) = if !self.dsp_crossfade.is_unity_requested() {
                self.peek_aligned_stem_frames(ch)
            } else {
                (0, true)
            };
            let hold_warmup_bypass = !self.dsp_crossfade.is_unity_requested()
                && !has_emitted_first_frame
                && avail_stems == 0
                && !ducking;
            if !hold_warmup_bypass && !self.dsp_crossfade.is_unity_requested() && avail_stems > 0 {
                take = take.min(avail_stems);
            }
            let samples = take * ch;
            self.exclusive_pcm.resize(samples, 0);
            let got = self.src_fifo.read_frames_into(take, ch, &mut self.exclusive_pcm[..samples]);
            let got_samples = got * ch;
            if got == 0 {
                break;
            }
            if hold_warmup_bypass || (self.dsp_crossfade.is_bypass() && self.dsp_crossfade.is_unity_requested() && !ducking) {
                let written = wasapi_out::pack_int_into(
                    &self.exclusive_pcm[..got_samples],
                    store_bits,
                    &mut self.bytes[byte_off..],
                );
                byte_off += written;
                for fr in self.exclusive_pcm[..got_samples].chunks_exact(ch) {
                    let m = (fr[0] as f32 + fr[ch.min(2) - 1] as f32) * (0.5 / 2_147_483_648.0);
                    let _ = self.spec_tx.push(m);
                }
            } else {
                self.dsp_scratch.resize(got_samples, 0);
                let out_sr = sample_rate.max(8000) as f32;
                let mut block_duck = 1.0_f64;
                if ducking {
                    self.audition_scratch.resize(got_samples, 0.0);
                    for f in 0..got {
                        block_duck = self.step_duck_gain(out_sr) as f64;
                        let prev = self.next_preview_frame(out_sr);
                        for c in 0..ch {
                            self.audition_scratch[f * ch + c] = prev[c.min(1)] * EXCLUSIVE_PREVIEW_GAIN;
                        }
                    }
                }
                // Pull exact frame-aligned 4-stem slice if stem_worker is caught up to cursor_frames.
                let (has_aligned_stems, first_ready) = self.pull_aligned_stems(got, ch);
                if first_ready {
                    badge_changed = true;
                }
                let audition_opt = ducking.then(|| &self.audition_scratch[..got_samples]);
                let stems_opt = has_aligned_stems.then(|| &self.stem_scratch[..got_samples]);
                if self.dsp_crossfade.process_block(
                    &self.exclusive_pcm[..got_samples],
                    stems_opt,
                    audition_opt,
                    block_duck,
                    self.preview.is_some() || self.fading_preview.is_some(),
                    ch,
                    sample_rate,
                    valid_bits,
                    &mut self.dsp_scratch[..got_samples],
                ) {
                    badge_changed = true;
                }
                let written = wasapi_out::pack_int_into(
                    &self.dsp_scratch[..got_samples],
                    store_bits,
                    &mut self.bytes[byte_off..],
                );
                byte_off += written;
                for fr in self.dsp_scratch[..got_samples].chunks_exact(ch) {
                    let m = (fr[0] as f32 + fr[ch.min(2) - 1] as f32) * (0.5 / 2_147_483_648.0);
                    let _ = self.spec_tx.push(m);
                }
            }
            produced += got;
            self.consumed(got);
        }
        self.bytes.truncate(byte_off);
        if badge_changed {
            let _ = self.rt_bridge_tx.push(RtBridgeMsg::StatusSnapshot(Box::new(self.build_status())));
        }
        Ok(produced)
    }

    fn gain(&self) -> f32 {
        let vol = self.volume.powi(3);
        let rg = match self.cur.as_ref().and_then(|c| c.track.rg_gain_db) {
            Some(db) => {
                let mut lin = 10f64.powf(db / 20.0);
                if let Some(peak) = self.cur.as_ref().and_then(|c| c.track.rg_peak).filter(|p| *p > 0.0) {
                    lin = lin.min(1.0 / peak);
                }
                lin as f32
            }
            None => 1.0,
        };
        vol * rg
    }

    fn set_preview_clip(&mut self, req_id: u64, samples: Arc<Vec<f32>>, sample_rate: u32) -> Result<(), String> {
        if req_id != self.preview_seq.load(Ordering::Relaxed) {
            return Ok(());
        }
        if self.out.is_none() {
            self.ensure_endpoint()?;
            let ep = self.endpoint.as_ref().expect("endpoint");
            let mut out = AudioOutput::open_shared(ep, sample_rate, 2)?;
            out.start()?;
            self.spec_rate.store(sample_rate, Ordering::Relaxed);
            self.out = Some(out);
        } else if !self.playing {
            if let Some(o) = self.out.as_mut() {
                o.start()?;
            }
        }
        let out_sr = self.out.as_ref().map(|o| o.sample_rate).unwrap_or(sample_rate).max(1);
        let step = sample_rate as f64 / out_sr as f64;
        if let Some(mut old) = self.preview.take() {
            old.releasing = true;
            self.fading_preview = Some(old);
        }
        self.preview = Some(PreviewVoice {
            samples,
            pos_frames: 0.0,
            step,
            env: 0.0,
            releasing: false,
        });
        Ok(())
    }

    fn step_voice(voice: &mut Option<PreviewVoice>, out_sr: f32) -> [f32; 2] {
        let Some(p) = voice.as_mut() else { return [0.0, 0.0] };
        let total_frames = p.samples.len() / 2;
        if total_frames == 0 || p.pos_frames >= total_frames as f64 {
            *voice = None;
            return [0.0, 0.0];
        }
        let target_env = if p.releasing { 0.0 } else { 1.0 };
        let tau = if p.releasing { 0.045 } else { 0.030 };
        let alpha = 1.0 - (-1.0 / (tau * out_sr.max(8000.0))).exp();
        p.env += (target_env - p.env) * alpha;
        if p.releasing && p.env < 0.0005 {
            *voice = None;
            return [0.0, 0.0];
        }
        let idx = p.pos_frames.floor() as usize;
        let frac = (p.pos_frames - idx as f64) as f32;
        let idx1 = (idx + 1).min(total_frames - 1);
        let l = p.samples[idx * 2] * (1.0 - frac) + p.samples[idx1 * 2] * frac;
        let r = p.samples[idx * 2 + 1] * (1.0 - frac) + p.samples[idx1 * 2 + 1] * frac;
        let out = [l * p.env, r * p.env];
        p.pos_frames += p.step;
        if p.pos_frames >= total_frames as f64 {
            *voice = None;
        }
        out
    }

    fn clear_preview_state(&mut self) {
        self.preview_seq.fetch_add(1, Ordering::Relaxed);
        self.preview = None;
        self.fading_preview = None;
        self.duck_gain = 1.0;
    }

    fn step_duck_gain(&mut self, out_sr: f32) -> f32 {
        let target_duck = if self.preview.as_ref().is_some_and(|p| !p.releasing) { 0.20 } else { 1.0 };
        let tau = if target_duck < self.duck_gain { 0.060 } else { 0.120 };
        let alpha = 1.0 - (-1.0 / (tau * out_sr.max(8000.0))).exp();
        self.duck_gain += (target_duck - self.duck_gain) * alpha;
        self.duck_gain
    }

    fn next_preview_frame(&mut self, out_sr: f32) -> [f32; 2] {
        let a = Self::step_voice(&mut self.preview, out_sr);
        let b = Self::step_voice(&mut self.fading_preview, out_sr);
        [a[0] + b[0], a[1] + b[1]]
    }

    fn render_shared(&mut self, n: usize, ch: usize) -> Result<usize, String> {
        let out_sr_u32 = self.out.as_ref().map(|o| o.sample_rate).unwrap_or(48_000).max(8000);
        let out_sr = out_sr_u32 as f32;
        let vol = self.volume.powi(3);

        if !self.playing {
            let mut produced = 0;
            while produced < n && (self.preview.is_some() || self.fading_preview.is_some()) {
                let prev = self.next_preview_frame(out_sr);
                for c in 0..ch {
                    let s = (prev[c.min(1)] * vol).clamp(-0.99, 0.99);
                    self.bytes.extend_from_slice(&s.to_le_bytes());
                }
                produced += 1;
            }
            return Ok(produced);
        }

        let ratio = 1.0 + self.pitch as f64 / 100.0;
        let base_scale = self.gain() / 2_147_483_648.0;
        let mut produced = 0;

        if self.pitch == 0.0 {
            let mut badge_changed = false;
            while produced < n {
                if self.src_avail() == 0 && !self.fill_src(n - produced)? {
                    break;
                }
                let mut take = self.src_avail().min(n - produced);
                let (avail_stems, has_emitted_first_frame) = if !self.dsp_crossfade.is_unity_requested() {
                    self.peek_aligned_stem_frames(ch)
                } else {
                    (0, true)
                };
                let hold_warmup_bypass = !self.dsp_crossfade.is_unity_requested()
                    && !has_emitted_first_frame
                    && avail_stems == 0;
                if !hold_warmup_bypass && !self.dsp_crossfade.is_unity_requested() && avail_stems > 0 {
                    take = take.min(avail_stems);
                }
                if hold_warmup_bypass || (self.dsp_crossfade.is_bypass() && self.dsp_crossfade.is_unity_requested()) {
                    for i in 0..take {
                        let duck = self.step_duck_gain(out_sr);
                        let prev = self.next_preview_frame(out_sr);
                        let scale = base_scale * duck;
                        let base = i * ch;
                        for c in 0..ch {
                            let mixed = (self.src_fifo.peek_sample(base + c) as f32 * scale + prev[c.min(1)] * vol).clamp(-0.99, 0.99);
                            self.bytes.extend_from_slice(&mixed.to_le_bytes());
                        }
                        let _ = self.spec_tx.push(
                            (self.src_fifo.peek_sample(base) as f32 + self.src_fifo.peek_sample(base + ch.min(2) - 1) as f32)
                                * 0.5
                                * scale,
                        );
                    }
                    self.src_fifo.consume_frames(take, ch);
                    produced += take;
                    self.consumed(take);
                } else {
                    let samples = take * ch;
                    self.exclusive_pcm.resize(samples, 0);
                    let got = self.src_fifo.read_frames_into(take, ch, &mut self.exclusive_pcm[..samples]);
                    if got == 0 {
                        break;
                    }
                    let got_samples = got * ch;
                    self.dsp_scratch.resize(got_samples, 0);
                    let (has_aligned_stems, first_ready) = self.pull_aligned_stems(got, ch);
                    if first_ready {
                        badge_changed = true;
                    }
                    let stems_opt = has_aligned_stems.then(|| &self.stem_scratch[..got_samples]);
                    if self.dsp_crossfade.process_block(
                        &self.exclusive_pcm[..got_samples],
                        stems_opt,
                        None,
                        1.0,
                        false,
                        ch,
                        out_sr_u32,
                        32,
                        &mut self.dsp_scratch[..got_samples],
                    ) {
                        badge_changed = true;
                    }
                    for i in 0..got {
                        let duck = self.step_duck_gain(out_sr);
                        let prev = self.next_preview_frame(out_sr);
                        let scale = base_scale * duck;
                        let base = i * ch;
                        for c in 0..ch {
                            let mixed = (self.dsp_scratch[base + c] as f32 * scale + prev[c.min(1)] * vol).clamp(-0.99, 0.99);
                            self.bytes.extend_from_slice(&mixed.to_le_bytes());
                        }
                        let _ = self.spec_tx.push(
                            (self.dsp_scratch[base] as f32 + self.dsp_scratch[base + ch.min(2) - 1] as f32)
                                * 0.5
                                * scale,
                        );
                    }
                    produced += got;
                    self.consumed(got);
                }
            }
            if badge_changed {
                let _ = self.rt_bridge_tx.push(RtBridgeMsg::StatusSnapshot(Box::new(self.build_status())));
            }
            return Ok(produced);
        }

        // Varispeed: fractional read head over the circular FIFO, Catmull-Rom interpolation.
        while produced < n {
            if self.src_avail() < 3 {
                let need = ((n - produced) as f64 * ratio) as usize + 4;
                self.fill_src(need)?;
                if self.src_avail() < 2 {
                    if self.draining {
                        let rem = self.src_avail();
                        if rem > 0 {
                            self.src_fifo.consume_frames(rem, ch);
                            self.consumed(rem);
                        }
                    }
                    break;
                }
            }
            let duck = self.step_duck_gain(out_sr);
            let prev = self.next_preview_frame(out_sr);
            let scale = base_scale * duck;

            let avail = self.src_avail();
            let t = self.rfrac as f32;
            let mut mono = 0.0f32;
            for c in 0..ch {
                let p0 = self.src_fifo.peek_prev_sample(c) as f32;
                let p1 = self.src_fifo.peek_sample(c) as f32;
                let p2 = self.src_fifo.peek_sample(ch + c) as f32;
                let p3 = if avail >= 3 { self.src_fifo.peek_sample(2 * ch + c) as f32 } else { p2 };
                let y = (self.hpf[c].run(catmull(p0, p1, p2, p3, t) * scale) + prev[c.min(1)] * vol).clamp(-0.99, 0.99);
                self.bytes.extend_from_slice(&y.to_le_bytes());
                if c < 2 {
                    mono += y * 0.5;
                }
            }
            let _ = self.spec_tx.push(mono);
            self.rfrac += ratio;
            let adv = self.rfrac.floor() as usize;
            self.rfrac -= adv as f64;
            let adv = adv.min(self.src_avail());
            self.src_fifo.consume_frames(adv, ch);
            self.consumed(adv);
            produced += 1;
        }
        Ok(produced)
    }

    // ---------------------------------------------------------------- status

    fn position_ms(&self) -> (u64, Option<u64>) {
        if let Some(bus) = &self.radio_bus {
            let v = if self.bottom_bar_deck == 'B' && bus.deck_b.track.is_some() { &bus.deck_b } else { &bus.deck_a };
            let pos = ((v.pos_frames * 1000.0) / RADIO_SR as f64) as u64;
            let dur = v.track.as_ref().map(|t| t.duration_ms);
            return (pos, dur);
        }
        match &self.cur {
            Some(cur) => {
                let sr = cur.meta.sample_rate.max(1) as u64;
                (cur.cursor_frames * 1000 / sr, cur.meta.total_frames.map(|f| f * 1000 / sr))
            }
            None => (0, None),
        }
    }

    fn emit_position(&mut self) {
        self.last_pos_emit = Instant::now();
        if let Some(bus) = &self.radio_bus {
            let v = if self.bottom_bar_deck == 'B' && bus.deck_b.track.is_some() { &bus.deck_b } else { &bus.deck_a };
            if let Some(ref t) = v.track {
                let (position_ms, duration_ms) = self.position_ms();
                let _ = self.evt.send(EngineEvent::Position {
                    track_id: t.meta.track_id.clone(),
                    position_ms,
                    duration_ms,
                });
            }
            return;
        }
        if let Some(cur) = &self.cur {
            let (position_ms, duration_ms) = self.position_ms();
            let _ = self.evt.send(EngineEvent::Position { track_id: cur.track.id.clone(), position_ms, duration_ms });
        }
    }

    fn build_status(&self) -> EngineStatus {
        let (position_ms, duration_ms) = self.position_ms();
        let container = match self.out.as_ref().map(|o| o.kind) {
            Some(OutKind::Exclusive { store_bits, valid_bits }) => Some(format!("{store_bits}/{valid_bits}")),
            Some(OutKind::SharedFloat) => Some("32f".into()),
            None => None,
        };
        let (radio_tid, radio_codec, radio_lossless, radio_sr, radio_bits, radio_ch, radio_pitch) =
            if let Some(bus) = &self.radio_bus {
                let v = if self.bottom_bar_deck == 'B' && bus.deck_b.track.is_some() { &bus.deck_b } else { &bus.deck_a };
                (
                    v.track.as_ref().map(|t| t.meta.track_id.clone()),
                    Some("FLAC".into()),
                    true,
                    Some(RADIO_SR),
                    Some(32),
                    Some(2),
                    v.pitch_pct,
                )
            } else {
                (
                    self.cur.as_ref().map(|c| c.track.id.clone()),
                    self.cur.as_ref().map(|c| c.meta.codec_name.clone()),
                    self.cur.as_ref().is_some_and(|c| c.meta.lossless),
                    self.cur.as_ref().map(|c| c.meta.sample_rate),
                    self.cur.as_ref().map(|c| c.meta.bit_depth),
                    self.cur.as_ref().map(|c| c.meta.channels),
                    self.pitch,
                )
            };
        let stem_status = if !self.stem_worker.is_warm() {
            None
        } else if self.fifo_ch > 2 {
            Some("stereo_only".into())
        } else if let Some(ss) = self.cur.as_ref().and_then(|c| c.stem_stream.as_ref()) {
            if ss.is_desynced() {
                Some("desynced".into())
            } else if ss.has_emitted_first_frame {
                Some("ready".into())
            } else {
                Some("warming".into())
            }
        } else {
            Some("warming".into())
        };
        EngineStatus {
            playing: self.playing,
            track_id: radio_tid,
            mode: self.mode_label(),
            codec: radio_codec,
            lossless: radio_lossless,
            sample_rate: radio_sr,
            bit_depth: radio_bits,
            channels: radio_ch,
            container,
            device: self.out.as_ref().map(|o| o.device_name.clone()).or_else(|| self.endpoint.as_ref().map(|e| e.name.clone())),
            preferred_device: self.preferred_device.clone(),
            dac_locked: self.dac_locked,
            volume: self.volume,
            pitch: radio_pitch,
            position_ms,
            duration_ms,
            note: self.note.clone(),
            omakase_session: self.cur.as_ref().and_then(|c| c.track.omakase_session.clone()),
            stem_status,
        }
    }

    fn publish_status(&mut self) {
        let st = self.build_status();
        if let Ok(mut s) = self.shared_status.lock() {
            *s = st.clone();
        }
        let _ = self.evt.send(EngineEvent::Status(st));
    }
}

// -------------------------------------------------------------------- spectrum

fn spectrum_thread(mut cons: Consumer<f32>, rate: Arc<AtomicU32>, playing: Arc<AtomicBool>, tx: Sender<EngineEvent>) {
    const N: usize = 2048;
    let fft = FftPlanner::<f32>::new().plan_fft_forward(N);
    let window: Vec<f32> = (0..N)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (N as f32 - 1.0)).cos())
        .collect();
    let mut ring = vec![0f32; N];
    let mut w = 0usize;
    let mut bands = [0f32; SPECTRUM_BANDS];
    let mut buf = vec![Complex { re: 0.0f32, im: 0.0f32 }; N];
    // 13 log-spaced edges, 40 Hz .. 16 kHz.
    let edges: Vec<f32> = (0..=SPECTRUM_BANDS)
        .map(|i| 40.0 * (16_000.0f32 / 40.0).powf(i as f32 / SPECTRUM_BANDS as f32))
        .collect();
    loop {
        thread::sleep(Duration::from_millis(33));
        while let Ok(s) = cons.pop() {
            ring[w] = s;
            w = (w + 1) % N;
        }
        if !playing.load(Ordering::Relaxed) {
            if bands.iter().all(|b| *b < 0.002) {
                continue;
            }
            bands.iter_mut().for_each(|b| *b *= 0.75);
        } else {
            for (i, c) in buf.iter_mut().enumerate() {
                *c = Complex { re: ring[(w + i) % N] * window[i], im: 0.0 };
            }
            fft.process(&mut buf);
            let sr = rate.load(Ordering::Relaxed).max(8000) as f32;
            let bin_hz = sr / N as f32;
            for b in 0..SPECTRUM_BANDS {
                let lo = ((edges[b] / bin_hz) as usize).clamp(1, N / 2 - 1);
                let hi = ((edges[b + 1] / bin_hz) as usize).clamp(lo + 1, N / 2);
                let peak = buf[lo..hi].iter().map(|c| c.norm()).fold(0.0f32, f32::max) * 4.0 / N as f32;
                let db = 20.0 * (peak + 1e-9).log10();
                let v = ((db + 66.0) / 66.0).clamp(0.0, 1.0);
                bands[b] = if v > bands[b] { v } else { bands[b] * 0.82 + v * 0.18 };
            }
        }
        if tx.send(EngineEvent::Spectrum(bands.to_vec())).is_err() {
            break;
        }
    }
}

// -------------------------------------------------------------------- preview loader

fn preview_loader_thread(
    rx: Receiver<PreviewReq>,
    cmd_tx: Sender<EngineCmd>,
    seq: Arc<AtomicU64>,
    evt: Sender<EngineEvent>,
) {
    while let Ok(mut req) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            req = newer;
        }
        if req.req_id != seq.load(Ordering::Relaxed) {
            continue;
        }
        let mut dec = match TrackDecoder::open(
            &req.track.path,
            req.track.cue_start,
            req.track.cue_end,
            req.track.catalog_bit_depth,
        ) {
            Ok(d) => d,
            Err(e) => {
                let _ = evt.send(EngineEvent::Error(format!("preview decode: {e}")));
                continue;
            }
        };
        let src_sr = dec.sample_rate.max(8000);
        let total = dec.total_frames().unwrap_or(src_sr as u64 * 120);
        let seek_frame = (total as f64 * req.start_ratio as f64) as u64;
        if seek_frame > 0 && dec.seek_frame(seek_frame).is_err() {
            // Unseekable/short stream: fall back to previewing from the start instead of failing silently.
            let _ = dec.seek_frame(0);
        }
        let max_frames = src_sr as usize * 10;
        let ch = dec.channels.max(1);
        let mut raw = Vec::<i32>::with_capacity(max_frames.min(src_sr as usize * 10) * ch);
        let mut tmp = Vec::<i32>::with_capacity(8192 * ch);
        let mut read_frames = 0usize;
        while read_frames < max_frames {
            if req.req_id != seq.load(Ordering::Relaxed) {
                break;
            }
            tmp.clear();
            let want = (max_frames - read_frames).min(8192);
            match dec.read(&mut tmp, want) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    raw.extend_from_slice(&tmp);
                    read_frames += n;
                }
            }
        }
        if req.req_id != seq.load(Ordering::Relaxed) {
            continue;
        }
        if read_frames == 0 {
            let _ = evt.send(EngineEvent::Error(format!("preview decode: empty audio for {}", req.track.title)));
            continue;
        }

        let rg = match req.track.rg_gain_db {
            Some(db) => {
                let mut lin = 10f64.powf(db / 20.0);
                if let Some(peak) = req.track.rg_peak.filter(|p| *p > 0.0) {
                    lin = lin.min(1.0 / peak);
                }
                (lin as f32).min(0.9)
            }
            None => 0.9,
        };
        let scale = rg / 2_147_483_648.0;
        let mut stereo = Vec::<f32>::with_capacity(read_frames * 2);
        for fr in raw.chunks_exact(ch) {
            let l = fr[0] as f32 * scale;
            let r = if ch >= 2 { fr[1] as f32 * scale } else { l };
            stereo.push(l);
            stereo.push(r);
        }

        let target_sr = req.target_sr.max(8000);
        let mut out_samples = if src_sr == target_sr {
            stereo
        } else {
            let ratio = src_sr as f64 / target_sr as f64;
            let out_frames = ((read_frames as f64) / ratio) as usize;
            let mut resampled = Vec::with_capacity(out_frames * 2);
            for i in 0..out_frames {
                let pos = i as f64 * ratio;
                let idx = (pos.floor() as usize).min(read_frames - 1);
                let t = (pos - idx as f64) as f32;
                let i0 = idx.saturating_sub(1);
                let i2 = (idx + 1).min(read_frames - 1);
                let i3 = (idx + 2).min(read_frames - 1);
                resampled.push(catmull(stereo[i0 * 2], stereo[idx * 2], stereo[i2 * 2], stereo[i3 * 2], t));
                resampled.push(catmull(
                    stereo[i0 * 2 + 1],
                    stereo[idx * 2 + 1],
                    stereo[i2 * 2 + 1],
                    stereo[i3 * 2 + 1],
                    t,
                ));
            }
            resampled
        };

        let out_frames = out_samples.len() / 2;
        let fade_in = ((target_sr as f32 * 0.05) as usize).min(out_frames / 2);
        let fade_out = ((target_sr as f32 * 0.18) as usize).min(out_frames / 2);
        for i in 0..fade_in {
            let g = i as f32 / fade_in.max(1) as f32;
            out_samples[i * 2] *= g;
            out_samples[i * 2 + 1] *= g;
        }
        for i in 0..fade_out {
            let g = i as f32 / fade_out.max(1) as f32;
            let idx = out_frames - 1 - i;
            out_samples[idx * 2] *= g;
            out_samples[idx * 2 + 1] *= g;
        }

        if req.req_id == seq.load(Ordering::Relaxed) && !out_samples.is_empty() {
            let _ = cmd_tx.send(EngineCmd::SetPreviewClip {
                req_id: req.req_id,
                samples: Arc::new(out_samples),
                sample_rate: target_sr,
            });
        }
    }
}

fn radio_loader_thread(
    rx: Receiver<RadioLoadReq>,
    cmd_tx: Sender<EngineCmd>,
    deck_peaks: Arc<Mutex<(VecDeque<String>, HashMap<String, Arc<Vec<u8>>>)>>,
) {
    let mut cat: Option<crate::db::catalog::Catalog> = None;
    while let Ok(req) = rx.recv() {
        if cat.is_none() {
            cat = crate::db::catalog::Catalog::open().ok();
        }
        let loaded = cat
            .as_ref()
            .and_then(|c| c.radio_track(&req.meta.track_id).ok().flatten())
            .and_then(|row| {
                let end_ms = (row.duration_ms.max(45_000) as u64).max(req.meta.cue_out_ms.saturating_add(16_000));
                PreparedDeckTrack::open_window(&row, req.meta.clone(), 0, end_ms).ok()
            });
        match loaded {
            Some(track) => {
                if let Ok(mut dp) = deck_peaks.lock() {
                    let (ref mut order, ref mut map) = *dp;
                    if !map.contains_key(&track.meta.track_id) {
                        if order.len() >= 28 {
                            if let Some(old) = order.pop_front() {
                                map.remove(&old);
                            }
                        }
                        order.push_back(track.meta.track_id.clone());
                    }
                    map.insert(track.meta.track_id.clone(), track.peaks_50hz.clone());
                }
                let _ = cmd_tx.send(EngineCmd::RadioDeckLoaded {
                    gen: req.gen,
                    slot: req.slot,
                    track: Box::new(track),
                });
            }
            None => {
                let _ = cmd_tx.send(EngineCmd::RadioDeckLoadFailed {
                    gen: req.gen,
                    slot: req.slot,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_engine() -> (Engine, Receiver<EngineEvent>) {
        let (evt_tx, evt_rx) = mpsc::channel();
        let (prod, _cons) = RingBuffer::<f32>::new(1024);
        let (r_tx, _r_rx) = mpsc::channel();
        let status = Arc::new(Mutex::new(EngineStatus::default()));
        let rate = Arc::new(AtomicU32::new(RADIO_SR));
        let playing = Arc::new(AtomicBool::new(false));
        let seq = Arc::new(AtomicU64::new(0));
        let last_radio = Arc::new(Mutex::new(RadioStatePayload::default()));
        let peaks = Arc::new(Mutex::new((VecDeque::new(), HashMap::new())));
        let rt_metrics = Arc::new(RtDeadlineMonitor::new());
        let (next_tx, _next_rx) = mpsc::channel();
        let next_seq = Arc::new(AtomicU64::new(0));
        let rt_pos = Arc::new(RtPositionAtomics::default());
        let (bridge_tx, _bridge_rx) = RingBuffer::<RtBridgeMsg>::new(32);
        let h_qpc = Arc::new(AtomicU64::new(0));
        let h_pend = Arc::new(AtomicBool::new(false));
        let eng = Engine::new(
            evt_tx,
            status,
            None,
            prod,
            rate,
            playing,
            seq,
            last_radio,
            r_tx,
            peaks,
            rt_metrics,
            next_tx,
            next_seq,
            rt_pos,
            bridge_tx,
            h_qpc,
            h_pend,
        );
        (eng, evt_rx)
    }

    #[test]
    fn preview_voice_ducks_and_mixes_cleanly() {
        let (mut eng, _rx) = dummy_engine();
        let clip = Arc::new(vec![0.5f32; 4800 * 2]);
        eng.preview = Some(PreviewVoice {
            samples: clip,
            pos_frames: 0.0,
            step: 1.0,
            env: 0.0,
            releasing: false,
        });
        let mut last_duck = 1.0f32;
        let mut peak_prev = 0.0f32;
        for _ in 0..4800 {
            last_duck = eng.step_duck_gain(RADIO_SR as f32);
            let p = eng.next_preview_frame(RADIO_SR as f32);
            peak_prev = peak_prev.max(p[0].abs());
        }
        assert!(last_duck < 0.40, "expected duck_gain to settle toward 0.20, got {last_duck}");
        assert!(peak_prev > 0.40, "expected audible preview frame, got {peak_prev}");

        eng.clear_preview_state();
        assert!(eng.preview.is_none());
        assert!(eng.fading_preview.is_none());
        assert_eq!(eng.duck_gain, 1.0);
        assert_eq!(eng.preview_seq.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn stop_radio_invalidates_generation_and_clears_inflight_state() {
        let (mut eng, _rx) = dummy_engine();
        eng.radio_bus = Some(RadioBus::new());
        eng.radio_gen = 7;
        eng.radio_replenishing = true;
        eng.pending_drop = Some(false);
        eng.playing = true;

        eng.stop_radio();
        assert!(eng.radio_bus.is_none());
        assert_eq!(eng.radio_gen, 8);
        assert!(!eng.radio_replenishing);
        assert!(eng.pending_drop.is_none());
        assert!(!eng.playing);
        assert!(eng.radio_queue.is_empty());

        // Stale replenish failure/append from old gen 7 must be ignored.
        eng.radio_replenishing = true;
        assert!(eng.handle(EngineCmd::RadioReplenishFailed { gen: 7 }));
        assert!(eng.radio_replenishing);
        assert!(eng.handle(EngineCmd::RadioReplenishFailed { gen: 8 }));
        assert!(!eng.radio_replenishing);
    }

    #[test]
    fn ephemeral_pack_id_skips_telemetry() {
        assert!(is_ephemeral_pack_id(r"pack:D:\Ableton_Roulette_Packs\test\preview_mix.flac"));
        assert!(is_ephemeral_pack_id("scout_preview:0123456789abcdef"));
        assert!(!is_ephemeral_pack_id("abc123def456"));
    }

    #[test]
    fn failed_load_stops_playback_and_publishes_empty_track_id() {
        let (mut eng, rx) = dummy_engine();
        eng.playing = true;
        eng.spec_playing.store(true, Ordering::Relaxed);
        let missing = PlayableTrack {
            id: "missing-track".into(),
            path: std::env::temp_dir()
                .join("music-deck-nonexistent-repro-449dab7b.wav")
                .to_string_lossy()
                .into_owned(),
            title: "Missing".into(),
            artist: "Test".into(),
            album: "Test".into(),
            cue_start: None,
            cue_end: None,
            catalog_bit_depth: None,
            omakase_session: None,
            listen_mode: None,
            rg_gain_db: None,
            rg_peak: None,
        };
        assert!(eng.handle(EngineCmd::Load { track: missing, autoplay: true }));
        assert!(eng.cur.is_none());
        assert!(!eng.playing, "failed Load must stop playing immediately");
        assert!(!eng.spec_playing.load(Ordering::Relaxed));
        let st = eng.shared_status.lock().unwrap().clone();
        assert!(!st.playing);
        assert_eq!(st.track_id, None);
        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            events.iter().any(|e| matches!(e, EngineEvent::Error(_))),
            "failed Load must emit EngineEvent::Error"
        );
    }

    #[test]
    fn default_device_changed_respects_pinned_device() {
        let (mut eng, _rx) = dummy_engine();
        eng.preferred_device = Some("Pinned USB DAC".into());
        assert!(eng.handle(EngineCmd::DefaultDeviceChanged));
        assert_eq!(eng.preferred_device.as_deref(), Some("Pinned USB DAC"));

        // Unpinned: DefaultDeviceChanged with no active track succeeds cleanly without error.
        eng.preferred_device = None;
        assert!(eng.handle(EngineCmd::DefaultDeviceChanged));
    }

    #[test]
    fn render_shared_and_exclusive_non_unity_stems_do_not_panic_when_stem_scratch_empty() {
        let (mut eng, _rx) = dummy_engine();
        eng.playing = true;
        eng.volume = 1.0;
        eng.fifo_ch = 2;
        eng.dsp_crossfade.set_stem_gains_db([-60.0, 0.0, 0.0, 0.0]);
        assert!(eng.stem_scratch.is_empty());
        assert!(eng.audition_scratch.is_empty());

        // Push 1024 stereo frames (~21 ms at 48 kHz) of constant half-scale signal so the 15 ms crossfade engages.
        let frames = 1024usize;
        let half_scale: i32 = 1 << 30;
        let pcm = vec![half_scale; frames * 2];

        // 1. SharedFloat path must not panic and must attenuate output (not stay at unity).
        eng.src_fifo.push_slice(&pcm);
        eng.bytes.clear();
        let produced = eng.render_shared(frames, 2).expect("render_shared succeeds");
        assert_eq!(produced, frames);
        assert_eq!(eng.bytes.len(), frames * 2 * 4);
        let tail_sample = f32::from_le_bytes(eng.bytes[eng.bytes.len() - 4..].try_into().unwrap());
        assert!(
            tail_sample < 0.45,
            "expected non-unity stem gain to attenuate SharedFloat output below 0.45 (unity ~0.50), got {tail_sample}"
        );

        // 2. Exclusive path must likewise not panic with empty stem_scratch / audition_scratch.
        eng.src_fifo.clear();
        eng.src_fifo.push_slice(&pcm);
        eng.bytes.clear();
        eng.bytes.reserve(frames * 2 * 4);
        let produced_ex = eng.render_exclusive(frames, 2, 32, 24, 48_000).expect("render_exclusive succeeds");
        assert_eq!(produced_ex, frames);
    }
}
