//! `symphonia` decoder that preserves exact integer PCM.
//!
//! * Media is opened through `paths::open_read` (always a `\\?\` path, read-only).
//! * Samples are delivered as interleaved, **left-justified** `i32` (symphonia's integer
//!   conversion: a 16-bit sample `s` becomes `s << 16`, 24-bit becomes `s << 8`). The low
//!   `32 - bit_depth` bits are therefore always zero, which is what makes bit-exact packing
//!   into 16/24/32-bit WASAPI containers possible.
//! * `.cue` slices are enforced as the half-open frame range `[start_sample, end_sample)`
//!   both on open and on every seek; frame positions are absolute file frames internally and
//!   slice-relative at the API boundary.

use std::path::Path;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::TimeBase;

use crate::paths;

pub struct TrackDecoder {
    path: String,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    pub sample_rate: u32,
    pub channels: usize,
    /// Source PCM word length (16 / 24 / 32).
    pub bit_depth: u32,
    pub codec_name: String,
    pub lossless: bool,
    /// Absolute slice bounds in file frames.
    start: u64,
    end: Option<u64>,
    /// Absolute frame index of the next frame `read` will emit.
    pos: u64,
    n_frames: Option<u64>,
    pending: Vec<i32>,
    pending_off: usize,
    sbuf: Option<SampleBuffer<i32>>,
    sbuf_frames: usize,
    eof: bool,
}

struct Opened {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    sample_rate: u32,
    channels: usize,
    bits: Option<u32>,
    codec_name: String,
    n_frames: Option<u64>,
}

fn open_stream(path: &str) -> Result<Opened, String> {
    let file = paths::open_read(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    let disp = paths::display_path(path);
    if let Some(ext) = Path::new(&disp).extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| format!("probe {disp}: {e}"))?;
    let format = probed.format;
    let track = format
        .default_track()
        .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .or_else(|| format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL))
        .ok_or_else(|| format!("no decodable audio track in {disp}"))?;
    let params = track.codec_params.clone();
    let track_id = track.id;
    let decoder = symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| format!("codec {disp}: {e}"))?;
    let codec_name = symphonia::default::get_codecs()
        .get_codec(params.codec)
        .map(|d| d.short_name.to_string())
        .unwrap_or_else(|| "unknown".into());
    Ok(Opened {
        format,
        decoder,
        track_id,
        time_base: params.time_base,
        sample_rate: params.sample_rate.ok_or_else(|| format!("unknown sample rate: {disp}"))?,
        channels: params.channels.map(|c| c.count()).unwrap_or(2).max(1),
        bits: params.bits_per_sample,
        codec_name,
        n_frames: params.n_frames,
    })
}

impl TrackDecoder {
    /// Opens `path` restricted to `[start_sample, end_sample)` (absolute file frames).
    /// `catalog_bit_depth` is used when the container does not declare a word length.
    pub fn open(
        path: &str,
        start_sample: Option<u64>,
        end_sample: Option<u64>,
        catalog_bit_depth: Option<u32>,
    ) -> Result<Self, String> {
        let o = open_stream(path)?;
        let lossless = matches!(
            o.codec_name.as_str(),
            n if n == "flac" || n == "alac" || n == "wavpack" || n.starts_with("pcm")
        );
        let bit_depth = match o.bits.or(catalog_bit_depth) {
            Some(b) if b <= 16 => 16,
            Some(b) if b <= 24 => 24,
            _ => 32,
        };
        let start = start_sample.unwrap_or(0);
        let end = end_sample.filter(|e| *e > start);
        let mut d = Self {
            path: path.to_string(),
            format: o.format,
            decoder: o.decoder,
            track_id: o.track_id,
            time_base: o.time_base,
            sample_rate: o.sample_rate,
            channels: o.channels,
            bit_depth,
            codec_name: o.codec_name,
            lossless,
            start,
            end,
            pos: 0,
            n_frames: o.n_frames,
            pending: Vec::with_capacity(16384),
            pending_off: 0,
            sbuf: None,
            sbuf_frames: 0,
            eof: false,
        };
        if start > 0 {
            d.seek_abs(start)?;
        }
        Ok(d)
    }

    #[allow(dead_code)]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Frames in the slice, if known.
    pub fn total_frames(&self) -> Option<u64> {
        let end = self.end.or(self.n_frames)?;
        Some(end.saturating_sub(self.start))
    }

    /// Slice-relative position of the next frame to be emitted.
    pub fn position_frames(&self) -> u64 {
        self.pos.saturating_sub(self.start)
    }

    #[allow(dead_code)]
    pub fn slice_bounds(&self) -> (u64, Option<u64>) {
        (self.start, self.end)
    }

    fn ts_to_frame(&self, ts: u64) -> u64 {
        match self.time_base {
            Some(tb) if !(tb.numer == 1 && tb.denom == self.sample_rate) && tb.denom != 0 => {
                (ts as u128 * tb.numer as u128 * self.sample_rate as u128 / tb.denom as u128) as u64
            }
            _ => ts,
        }
    }

    fn frame_to_ts(&self, frame: u64) -> u64 {
        match self.time_base {
            Some(tb) if !(tb.numer == 1 && tb.denom == self.sample_rate) && tb.numer != 0 => {
                (frame as u128 * tb.denom as u128 / (tb.numer as u128 * self.sample_rate as u128)) as u64
            }
            _ => frame,
        }
    }

    /// Seeks to a slice-relative frame. Clamped to `[start, end)`.
    pub fn seek_frame(&mut self, rel: u64) -> Result<(), String> {
        let mut abs = self.start.saturating_add(rel);
        if let Some(end) = self.end {
            abs = abs.min(end);
        }
        self.seek_abs(abs)
    }

    fn seek_abs(&mut self, abs: u64) -> Result<(), String> {
        let ts = self.frame_to_ts(abs);
        let seek = self.format.seek(SeekMode::Accurate, SeekTo::TimeStamp { ts, track_id: self.track_id });
        if seek.is_err() {
            // Unseekable stream: reopen and decode forward; `decode_next` discards frames < pos.
            let o = open_stream(&self.path)?;
            self.format = o.format;
            self.decoder = o.decoder;
            self.track_id = o.track_id;
        } else {
            self.decoder.reset();
        }
        self.pending.clear();
        self.pending_off = 0;
        self.pos = abs;
        self.eof = false;
        Ok(())
    }

    /// Appends up to `max_frames` interleaved left-justified `i32` frames to `out`.
    /// Returns the number of frames appended; `0` means the slice is exhausted.
    pub fn read(&mut self, out: &mut Vec<i32>, max_frames: usize) -> Result<usize, String> {
        let ch = self.channels;
        let mut written = 0usize;
        while written < max_frames {
            if let Some(end) = self.end {
                if self.pos >= end {
                    break;
                }
            }
            let avail = (self.pending.len() - self.pending_off) / ch;
            if avail > 0 {
                let mut n = avail.min(max_frames - written);
                if let Some(end) = self.end {
                    n = n.min((end - self.pos) as usize);
                }
                out.extend_from_slice(&self.pending[self.pending_off..self.pending_off + n * ch]);
                self.pending_off += n * ch;
                self.pos += n as u64;
                written += n;
                continue;
            }
            if self.eof {
                break;
            }
            if !self.decode_next()? {
                self.eof = true;
            }
        }
        Ok(written)
    }

    /// Decodes the next packet that overlaps `pos` into `pending`. Returns `false` at EOF.
    fn decode_next(&mut self) -> Result<bool, String> {
        let ch = self.channels;
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(format!("demux: {e}")),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let pkt_start = self.ts_to_frame(packet.ts());
            let pos = self.pos;
            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymError::DecodeError(_)) => continue,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
                Err(e) => return Err(format!("decode: {e}")),
            };
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let pkt_end = pkt_start + frames as u64;
            if pkt_end <= pos {
                continue;
            }
            if self.sbuf.is_none() || self.sbuf_frames < decoded.capacity() {
                self.sbuf = Some(SampleBuffer::<i32>::new(decoded.capacity() as u64, *decoded.spec()));
                self.sbuf_frames = decoded.capacity();
            }
            let sb = self.sbuf.as_mut().expect("sample buffer");
            sb.copy_interleaved_ref(decoded);
            let samples = sb.samples();
            let skip = pos.saturating_sub(pkt_start) as usize;
            self.pending.clear();
            if skip * ch < samples.len() {
                self.pending.extend_from_slice(&samples[skip * ch..]);
            }
            self.pending_off = 0;
            if pkt_start > pos {
                self.pos = pkt_start;
            }
            return Ok(true);
        }
    }
}

/// True if every sample has zero padding below `bit_depth` (left-justified integrity).
pub fn is_left_justified(samples: &[i32], bit_depth: u32) -> bool {
    if bit_depth >= 32 {
        return true;
    }
    let mask: i32 = (1i32 << (32 - bit_depth)) - 1;
    samples.iter().all(|s| s & mask == 0)
}
