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

use super::decoder::TrackDecoder;
use super::smtc::Smtc;
use super::wasapi_out::{self, AudioOutput, Endpoint, OutKind};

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
}

pub enum EngineCmd {
    Load { track: PlayableTrack, autoplay: bool },
    QueueNext(Option<PlayableTrack>),
    Play,
    Pause,
    Toggle,
    Stop,
    Seek { ms: u64 },
    SetVolume(f32),
    SetPitch(f32),
    SetDacLock(bool),
    SetPreviewClip { req_id: u64, samples: Arc<Vec<f32>>, sample_rate: u32 },
    StopPreview,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct EngineStatus {
    pub playing: bool,
    pub track_id: Option<String>,
    /// `Shared` | `Bit-Perfect` | `DSP Pitch`
    pub mode: String,
    pub codec: Option<String>,
    pub lossless: bool,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub channels: Option<usize>,
    /// Negotiated exclusive container, e.g. `"32/24"`.
    pub container: Option<String>,
    pub device: Option<String>,
    pub dac_locked: bool,
    pub volume: f32,
    pub pitch: f32,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub note: Option<String>,
    pub omakase_session: Option<String>,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Status(EngineStatus),
    Position { track_id: String, position_ms: u64, duration_ms: Option<u64> },
    TrackStarted { track_id: String, output_mode: String, omakase_session: Option<String> },
    TrackEnded { track_id: String, listened_ms: u64, duration_ms: u64, completed: bool },
    Spectrum(Vec<f32>),
    MediaKey(String),
    Error(String),
}

struct PreviewReq {
    req_id: u64,
    track: PlayableTrack,
    start_ratio: f32,
    target_sr: u32,
}

#[derive(Clone)]
pub struct EngineHandle {
    tx: Sender<EngineCmd>,
    status: Arc<Mutex<EngineStatus>>,
    preview_tx: Sender<PreviewReq>,
    preview_seq: Arc<AtomicU64>,
    spec_rate: Arc<AtomicU32>,
}

impl EngineHandle {
    pub fn send(&self, cmd: EngineCmd) -> Result<(), String> {
        self.tx.send(cmd).map_err(|_| "audio engine is not running".to_string())
    }

    pub fn status(&self) -> EngineStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn start_preview(&self, track: PlayableTrack, start_ratio: f32) -> Result<(), String> {
        if self.status().dac_locked {
            return Err("DAC_LOCKED".into());
        }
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
    let status = Arc::new(Mutex::new(EngineStatus { volume: 0.8, mode: "Shared".into(), ..Default::default() }));
    let (prod, cons) = RingBuffer::<f32>::new(1 << 15);
    let rate = Arc::new(AtomicU32::new(44_100));
    let playing = Arc::new(AtomicBool::new(false));
    let preview_seq = Arc::new(AtomicU64::new(0));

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
        let (status, cmd_tx, seq) = (status.clone(), tx.clone(), preview_seq.clone());
        let rate_actor = rate.clone();
        thread::Builder::new()
            .name("audio-actor".into())
            .spawn(move || {
                let _ = wasapi::initialize_mta();
                let smtc = Smtc::new(cmd_tx, evt_tx.clone())
                    .map_err(|e| {
                        let _ = evt_tx.send(EngineEvent::Error(format!("SMTC unavailable: {e}")));
                    })
                    .ok();
                let engine = Engine::new(evt_tx, status, smtc, prod, rate_actor, playing, seq);
                engine.run(rx);
            })
            .expect("spawn audio actor");
    }
    EngineHandle { tx, status, preview_tx, preview_seq, spec_rate: rate }
}

struct Current {
    track: PlayableTrack,
    dec: TrackDecoder,
    listened_frames: u64,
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
    smtc: Option<Smtc>,
    endpoint: Option<Endpoint>,
    endpoint_hw_pref: bool,
    out: Option<AudioOutput>,
    cur: Option<Current>,
    next: Option<PlayableTrack>,
    pending_switch: Option<(PlayableTrack, TrackDecoder)>,
    playing: bool,
    volume: f32,
    pitch: f32,
    dac_locked: bool,
    note: Option<String>,
    // FIFO of interleaved left-justified i32 at `fifo_ch` channels.
    src: Vec<i32>,
    src_off: usize,
    fifo_ch: usize,
    tmp: Vec<i32>,
    rfrac: f64,
    draining: bool,
    tail_cycles: u8,
    hpf: Vec<DirectForm2Transposed<f32>>,
    bytes: Vec<u8>,
    spec_tx: Producer<f32>,
    spec_rate: Arc<AtomicU32>,
    spec_playing: Arc<AtomicBool>,
    last_pos_emit: Instant,
    preview_seq: Arc<AtomicU64>,
    preview: Option<PreviewVoice>,
    fading_preview: Option<PreviewVoice>,
    duck_gain: f32,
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
        smtc: Option<Smtc>,
        spec_tx: Producer<f32>,
        spec_rate: Arc<AtomicU32>,
        spec_playing: Arc<AtomicBool>,
        preview_seq: Arc<AtomicU64>,
    ) -> Self {
        Self {
            evt,
            shared_status,
            smtc,
            endpoint: None,
            endpoint_hw_pref: false,
            out: None,
            cur: None,
            next: None,
            pending_switch: None,
            playing: false,
            volume: 0.8,
            pitch: 0.0,
            dac_locked: false,
            note: None,
            src: Vec::with_capacity(1 << 17),
            src_off: 0,
            fifo_ch: 2,
            tmp: Vec::with_capacity(1 << 15),
            rfrac: 0.0,
            draining: false,
            tail_cycles: 0,
            hpf: Vec::new(),
            bytes: Vec::with_capacity(1 << 16),
            spec_tx,
            spec_rate,
            spec_playing,
            last_pos_emit: Instant::now(),
            preview_seq,
            preview: None,
            fading_preview: None,
            duck_gain: 1.0,
        }
    }

    fn run(mut self, rx: Receiver<EngineCmd>) {
        self.publish_status();
        loop {
            let active = (self.playing
                || ((self.preview.is_some() || self.fading_preview.is_some()) && !self.dac_locked))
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
                || ((self.preview.is_some() || self.fading_preview.is_some()) && !self.dac_locked))
                && self.out.is_some()
            {
                if let Err(e) = self.render_step() {
                    self.fail(e);
                }
            }
            if self.last_pos_emit.elapsed() >= Duration::from_millis(100) {
                self.emit_position();
            }
        }
    }

    // ---------------------------------------------------------------- commands

    fn handle(&mut self, cmd: EngineCmd) -> bool {
        let r: Result<(), String> = match cmd {
            EngineCmd::Load { track, autoplay } => {
                self.finish_current(false);
                self.pending_switch = None;
                match TrackDecoder::open(&track.path, track.cue_start, track.cue_end, track.catalog_bit_depth) {
                    Ok(dec) => self.start_track(track, dec, autoplay),
                    Err(e) => Err(e),
                }
            }
            EngineCmd::QueueNext(t) => {
                self.next = t;
                Ok(())
            }
            EngineCmd::Play => self.set_playing(true),
            EngineCmd::Pause => self.set_playing(false),
            EngineCmd::Toggle => self.set_playing(!self.playing),
            EngineCmd::Stop => {
                self.finish_current(false);
                self.out = None;
                self.playing = false;
                if let Some(s) = &self.smtc {
                    s.set_stopped();
                }
                Ok(())
            }
            EngineCmd::Seek { ms } => self.seek(ms),
            EngineCmd::SetVolume(v) => {
                self.volume = v.clamp(0.0, 1.0);
                Ok(())
            }
            EngineCmd::SetPitch(p) => {
                self.pitch = (p * 10.0).round().clamp(PITCH_MIN * 10.0, PITCH_MAX * 10.0) / 10.0;
                if self.pitch == 0.0 {
                    self.hpf.iter_mut().for_each(|f| f.reset_state());
                }
                Ok(())
            }
            EngineCmd::SetDacLock(locked) => {
                self.dac_locked = locked;
                if locked {
                    self.preview = None;
                    self.fading_preview = None;
                    self.duck_gain = 1.0;
                }
                self.reconfigure_output(true)
            }
            EngineCmd::SetPreviewClip { req_id, samples, sample_rate } => {
                self.set_preview_clip(req_id, samples, sample_rate)
            }
            EngineCmd::StopPreview => {
                if let Some(p) = &mut self.preview {
                    p.releasing = true;
                }
                Ok(())
            }
            EngineCmd::Shutdown => {
                self.preview = None;
                self.fading_preview = None;
                self.duck_gain = 1.0;
                self.finish_current(false);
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
        if self.cur.is_none() {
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
        Ok(())
    }

    fn seek(&mut self, ms: u64) -> Result<(), String> {
        let Some(cur) = self.cur.as_mut() else { return Ok(()) };
        let frame = ms * cur.dec.sample_rate as u64 / 1000;
        cur.dec.seek_frame(frame)?;
        self.src.clear();
        self.src_off = 0;
        self.rfrac = 0.0;
        self.draining = false;
        self.tail_cycles = 0;
        if let Some((t, _)) = self.pending_switch.take() {
            self.next = Some(t);
        }
        if let Some(o) = self.out.as_mut() {
            o.flush()?;
        }
        self.emit_position();
        Ok(())
    }

    fn start_track(&mut self, track: PlayableTrack, dec: TrackDecoder, autoplay: bool) -> Result<(), String> {
        self.src.clear();
        self.src_off = 0;
        self.rfrac = 0.0;
        self.draining = false;
        self.tail_cycles = 0;
        self.fifo_ch = out_channels(dec.channels);
        self.cur = Some(Current { track, dec, listened_frames: 0 });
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
            track_id: cur.track.id.clone(),
            output_mode: self.mode_label(),
            omakase_session: cur.track.omakase_session.clone(),
        });
    }

    /// Emits `TrackEnded` for the current track (if any) and clears it.
    fn finish_current(&mut self, completed: bool) {
        if let Some(cur) = self.cur.take() {
            let sr = cur.dec.sample_rate.max(1) as u64;
            let _ = self.evt.send(EngineEvent::TrackEnded {
                track_id: cur.track.id,
                listened_ms: cur.listened_frames * 1000 / sr,
                duration_ms: cur.dec.total_frames().map(|f| f * 1000 / sr).unwrap_or(0),
                completed,
            });
        }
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
        if self.endpoint.is_none() || self.endpoint_hw_pref != self.dac_locked {
            self.out = None;
            self.endpoint = Some(wasapi_out::select_endpoint(self.dac_locked)?);
            self.endpoint_hw_pref = self.dac_locked;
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
        let (sr, ch, bits) = (cur.dec.sample_rate, self.fifo_ch, cur.dec.bit_depth);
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
        match self.out.as_ref().map(|o| o.kind) {
            Some(OutKind::Exclusive { .. }) => "Bit-Perfect".into(),
            _ if self.pitch != 0.0 => "DSP Pitch".into(),
            _ => "Shared".into(),
        }
    }

    // ---------------------------------------------------------------- FIFO

    fn src_avail(&self) -> usize {
        (self.src.len() / self.fifo_ch).saturating_sub(self.src_off)
    }

    /// Makes at least `min_frames` available (crossing into the queued track gaplessly when
    /// formats match). Returns `false` when nothing more is available.
    fn fill_src(&mut self, min_frames: usize) -> Result<bool, String> {
        if self.src_off > 8192 {
            let keep_from = (self.src_off - 1) * self.fifo_ch;
            self.src.drain(..keep_from);
            self.src_off = 1;
        }
        loop {
            if self.src_avail() >= min_frames {
                return Ok(true);
            }
            if self.draining {
                return Ok(self.src_avail() > 0);
            }
            let avail = self.src_avail();
            let want = (min_frames - avail).max(4096);
            self.tmp.clear();
            let Some(cur) = self.cur.as_mut() else { return Ok(avail > 0) };
            let got = cur.dec.read(&mut self.tmp, want)?;
            let mono_src = cur.dec.channels == 1;
            if got > 0 {
                if mono_src && self.fifo_ch == 2 {
                    for s in &self.tmp {
                        self.src.push(*s);
                        self.src.push(*s);
                    }
                } else {
                    self.src.extend_from_slice(&self.tmp);
                }
                continue;
            }
            if !self.try_gapless()? {
                self.draining = true;
                return Ok(self.src_avail() > 0);
            }
        }
    }

    /// Current decoder is exhausted: switch to the queued track without a gap if the
    /// running stream can carry it bit-exactly; otherwise park it for after the drain.
    fn try_gapless(&mut self) -> Result<bool, String> {
        let Some(next) = self.next.take() else { return Ok(false) };
        let dec = match TrackDecoder::open(&next.path, next.cue_start, next.cue_end, next.catalog_bit_depth) {
            Ok(d) => d,
            Err(e) => {
                let _ = self.evt.send(EngineEvent::Error(e));
                return Ok(false);
            }
        };
        let compatible = out_channels(dec.channels) == self.fifo_ch
            && self.out.as_ref().is_some_and(|o| self.output_compatible(o, dec.sample_rate, self.fifo_ch, dec.bit_depth));
        if !compatible {
            self.pending_switch = Some((next, dec));
            return Ok(false);
        }
        self.finish_current(true);
        self.cur = Some(Current { track: next, dec, listened_frames: 0 });
        self.announce_started();
        self.publish_status();
        Ok(true)
    }

    fn on_drained(&mut self) -> Result<(), String> {
        self.finish_current(true);
        if let Some((track, dec)) = self.pending_switch.take() {
            return self.start_track(track, dec, true);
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
            cur.listened_frames += frames as u64;
        }
    }

    // ---------------------------------------------------------------- render

    fn render_step(&mut self) -> Result<(), String> {
        let (kind, ch, bpf) = {
            let out = self.out.as_ref().expect("output");
            out.wait(200);
            (out.kind, out.channels, out.bytes_per_frame)
        };
        let n = self.out.as_ref().expect("output").available_frames()?;
        if n == 0 {
            return Ok(());
        }
        self.bytes.clear();
        let produced = if self.tail_cycles > 0 {
            0
        } else {
            match kind {
                OutKind::Exclusive { store_bits, .. } => self.render_exclusive(n, ch, store_bits)?,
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

    fn render_exclusive(&mut self, n: usize, ch: usize, store_bits: u32) -> Result<usize, String> {
        let mut produced = 0;
        while produced < n {
            if self.src_avail() == 0 && !self.fill_src(n - produced)? {
                break;
            }
            let take = self.src_avail().min(n - produced);
            let s = self.src_off * ch;
            let slice = &self.src[s..s + take * ch];
            wasapi_out::pack_int(slice, store_bits, &mut self.bytes);
            for fr in slice.chunks_exact(ch) {
                let m = (fr[0] as f32 + fr[ch.min(2) - 1] as f32) * (0.5 / 2_147_483_648.0);
                let _ = self.spec_tx.push(m);
            }
            self.src_off += take;
            produced += take;
            self.consumed(take);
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
        if self.dac_locked
            || req_id != self.preview_seq.load(Ordering::Relaxed)
            || matches!(self.out.as_ref().map(|o| o.kind), Some(OutKind::Exclusive { .. }))
        {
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

    fn next_preview_frame(&mut self, out_sr: f32) -> [f32; 2] {
        let a = Self::step_voice(&mut self.preview, out_sr);
        let b = Self::step_voice(&mut self.fading_preview, out_sr);
        [a[0] + b[0], a[1] + b[1]]
    }

    fn render_shared(&mut self, n: usize, ch: usize) -> Result<usize, String> {
        let out_sr = self.out.as_ref().map(|o| o.sample_rate as f32).unwrap_or(48_000.0).max(8000.0);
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
            if self.preview.is_none() && self.fading_preview.is_none() {
                if let Some(o) = self.out.as_mut() {
                    let _ = o.pause();
                }
            }
            return Ok(produced);
        }

        let ratio = 1.0 + self.pitch as f64 / 100.0;
        let base_scale = self.gain() / 2_147_483_648.0;
        let mut produced = 0;

        if self.pitch == 0.0 {
            while produced < n {
                if self.src_avail() == 0 && !self.fill_src(n - produced)? {
                    break;
                }
                let take = self.src_avail().min(n - produced);
                let s = self.src_off * ch;
                for i in 0..take {
                    let target_duck = if self.preview.as_ref().is_some_and(|p| !p.releasing) { 0.20 } else { 1.0 };
                    let tau = if target_duck < self.duck_gain { 0.060 } else { 0.120 };
                    let alpha = 1.0 - (-1.0 / (tau * out_sr)).exp();
                    self.duck_gain += (target_duck - self.duck_gain) * alpha;
                    let prev = self.next_preview_frame(out_sr);
                    let scale = base_scale * self.duck_gain;
                    let base = s + i * ch;
                    for c in 0..ch {
                        let mixed = (self.src[base + c] as f32 * scale + prev[c.min(1)] * vol).clamp(-0.99, 0.99);
                        self.bytes.extend_from_slice(&mixed.to_le_bytes());
                    }
                    let _ = self.spec_tx.push((self.src[base] as f32 + self.src[base + ch.min(2) - 1] as f32) * 0.5 * scale);
                }
                self.src_off += take;
                produced += take;
                self.consumed(take);
            }
            return Ok(produced);
        }

        // Varispeed: fractional read head over the FIFO, Catmull-Rom interpolation.
        while produced < n {
            if self.src_avail() < 3 {
                let need = ((n - produced) as f64 * ratio) as usize + 4;
                self.fill_src(need)?;
                if self.src_avail() < 2 {
                    break;
                }
            }
            let target_duck = if self.preview.as_ref().is_some_and(|p| !p.releasing) { 0.20 } else { 1.0 };
            let tau = if target_duck < self.duck_gain { 0.060 } else { 0.120 };
            let alpha = 1.0 - (-1.0 / (tau * out_sr)).exp();
            self.duck_gain += (target_duck - self.duck_gain) * alpha;
            let prev = self.next_preview_frame(out_sr);
            let scale = base_scale * self.duck_gain;

            let avail = self.src_avail();
            let base = self.src_off;
            let t = self.rfrac as f32;
            let mut mono = 0.0f32;
            for c in 0..ch {
                let at = |f: usize| self.src[f * ch + c] as f32;
                let p1 = at(base);
                let p0 = if base > 0 { at(base - 1) } else { p1 };
                let p2 = at(base + 1);
                let p3 = if avail >= 3 { at(base + 2) } else { p2 };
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
            self.src_off += adv;
            self.consumed(adv);
            produced += 1;
        }
        Ok(produced)
    }

    // ---------------------------------------------------------------- status

    fn position_ms(&self) -> (u64, Option<u64>) {
        match &self.cur {
            Some(cur) => {
                let sr = cur.dec.sample_rate.max(1) as u64;
                let frames = cur.dec.position_frames().saturating_sub(self.src_avail() as u64);
                (frames * 1000 / sr, cur.dec.total_frames().map(|f| f * 1000 / sr))
            }
            None => (0, None),
        }
    }

    fn emit_position(&mut self) {
        self.last_pos_emit = Instant::now();
        if let Some(cur) = &self.cur {
            let (position_ms, duration_ms) = self.position_ms();
            let _ = self.evt.send(EngineEvent::Position { track_id: cur.track.id.clone(), position_ms, duration_ms });
        }
    }

    fn publish_status(&mut self) {
        let (position_ms, duration_ms) = self.position_ms();
        let container = match self.out.as_ref().map(|o| o.kind) {
            Some(OutKind::Exclusive { store_bits, valid_bits }) => Some(format!("{store_bits}/{valid_bits}")),
            Some(OutKind::SharedFloat) => Some("32f".into()),
            None => None,
        };
        let st = EngineStatus {
            playing: self.playing,
            track_id: self.cur.as_ref().map(|c| c.track.id.clone()),
            mode: self.mode_label(),
            codec: self.cur.as_ref().map(|c| c.dec.codec_name.clone()),
            lossless: self.cur.as_ref().is_some_and(|c| c.dec.lossless),
            sample_rate: self.cur.as_ref().map(|c| c.dec.sample_rate),
            bit_depth: self.cur.as_ref().map(|c| c.dec.bit_depth),
            channels: self.cur.as_ref().map(|c| c.dec.channels),
            container,
            device: self.out.as_ref().map(|o| o.device_name.clone()).or_else(|| self.endpoint.as_ref().map(|e| e.name.clone())),
            dac_locked: self.dac_locked,
            volume: self.volume,
            pitch: self.pitch,
            position_ms,
            duration_ms,
            note: self.note.clone(),
            omakase_session: self.cur.as_ref().and_then(|c| c.track.omakase_session.clone()),
        };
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
        if dec.seek_frame(seek_frame).is_err() {
            continue;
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
        if req.req_id != seq.load(Ordering::Relaxed) || read_frames == 0 {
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
