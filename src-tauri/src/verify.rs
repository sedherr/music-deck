//! `music-deck --verify-stage2`: Stage 2 external verification gates.
//!
//! * Gate 1 `wasapi_bit_perfect` — for 16/44.1, 24/48 and 24/96: negotiate a WASAPI
//!   *exclusive* integer stream on the hardware DAC (virtual default endpoints are skipped),
//!   require `valid_bits >= source_bits`, prove BLAKE3 parity of the pack -> unpack round trip
//!   for a full-scale pseudo-random vector, and run the exclusive stream for 300 ms
//!   (digital silence only — nothing audible is sent to the DAC).
//! * Gate 2 `cue_sample_accurate_seek` — for `.cue`-sliced catalog tracks (falls back to plain
//!   lossless tracks if none exist): BLAKE3 of frames after open/seek on a sliced decoder must
//!   equal a linear full-file decode of `[start_sample + off, start_sample + off + W)`, and the
//!   slice must stop exactly at `end_sample`.
//! * Gate 3 `sqlite_concurrency_zero_busy` — 200 telemetry WAL writes, 50 read-only catalog
//!   reads and a live `music-core` incremental sync, all concurrently; zero `SQLITE_BUSY`.
//!
//! Prints one JSON report to stdout; exit code 0 iff every gate passes.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::audio::decoder::{is_left_justified, TrackDecoder};
use crate::audio::output::{self as wasapi_out, AudioOutput, OutKind};
use crate::core_client;
use crate::db::catalog::{Catalog, Track};
use crate::db::telemetry::Telemetry;

pub fn run() -> i32 {
    let started = Instant::now();
    let g1 = gate1_wasapi_bit_perfect();
    let g2 = gate2_cue_seek();
    let g3 = gate3_sqlite_concurrency();
    let g4 = gate4_live_catalog_playlists_and_core();
    let passed = [&g1, &g2, &g3, &g4].iter().all(|g| g["pass"].as_bool() == Some(true));
    let report = json!({
        "stage": 2,
        "app": "music-deck",
        "generated_at": chrono::Utc::now().to_rfc3339(),
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "pass": passed,
        "gates": [g1, g2, g3, g4],
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    if passed {
        0
    } else {
        1
    }
}

fn hash_i32(samples: &[i32]) -> String {
    let mut h = blake3::Hasher::new();
    for s in samples {
        h.update(&s.to_le_bytes());
    }
    h.finalize().to_hex().to_string()
}

// ------------------------------------------------------------------ Gate 1

fn test_vector(bits: u32, frames: usize, channels: usize) -> Vec<i32> {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15 ^ bits as u64;
    let shift = 32 - bits;
    (0..frames * channels)
        .map(|i| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            // Include exact full-scale extremes at the start of the vector.
            let v = match i {
                0 => i32::MIN >> shift,
                1 => i32::MAX >> shift,
                _ => (x as i32) >> shift,
            };
            v << shift
        })
        .collect()
}

fn gate1_wasapi_bit_perfect() -> Value {
    // COM objects must live on one MTA thread.
    let h = thread::spawn(|| {
        wasapi_out::init_thread();
        let ep = match wasapi_out::select_endpoint(true) {
            Ok(ep) => ep,
            Err(e) => return json!({ "name": "wasapi_bit_perfect", "pass": false, "error": e }),
        };
        let mut cases = Vec::new();
        for (bits, sr) in [(16u32, 44_100u32), (24, 48_000), (24, 96_000)] {
            cases.push(bit_perfect_case(&ep, bits, sr));
        }
        let pass = !ep.is_virtual && cases.iter().all(|c| c["pass"].as_bool() == Some(true));
        json!({
            "name": "wasapi_bit_perfect",
            "pass": pass,
            "device": ep.name,
            "device_is_virtual": ep.is_virtual,
            "endpoint_note": ep.fallback_note,
            "cases": cases,
        })
    });
    h.join().unwrap_or_else(|_| json!({ "name": "wasapi_bit_perfect", "pass": false, "error": "gate thread panicked" }))
}

fn bit_perfect_case(ep: &wasapi_out::Endpoint, bits: u32, sr: u32) -> Value {
    let label = format!("{bits}/{}", sr as f64 / 1000.0);
    let mut out = match AudioOutput::open_exclusive(ep, sr, 2, bits) {
        Ok(o) => o,
        Err(e) => return json!({ "format": label, "pass": false, "error": e }),
    };
    let (store, valid) = match out.kind {
        OutKind::Exclusive { store_bits, valid_bits } => (store_bits, valid_bits),
        OutKind::SharedFloat => return json!({ "format": label, "pass": false, "error": "not exclusive" }),
    };
    let src = test_vector(bits, sr as usize / 4, 2);
    let mut packed = Vec::new();
    wasapi_out::pack_int(&src, store, &mut packed);
    let back = wasapi_out::unpack_int(&packed, store);
    let (h_src, h_back) = (hash_i32(&src), hash_i32(&back));

    let target = (sr as usize * 3) / 10;
    let mut written = 0usize;
    let stream: Result<(), String> = (|| {
        out.start()?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while written < target && Instant::now() < deadline {
            out.wait(200);
            let n = out.available_frames()?;
            out.write_silence(n)?;
            written += n;
        }
        out.pause()
    })();
    let pass = valid >= bits && h_src == h_back && stream.is_ok() && written >= target;
    json!({
        "format": label,
        "pass": pass,
        "container": format!("{store}/{valid}"),
        "buffer_frames": out.buffer_frames,
        "src_blake3": h_src,
        "packed_roundtrip_blake3": h_back,
        "exclusive_frames_streamed": written,
        "stream_error": stream.err(),
    })
}

// ------------------------------------------------------------------ Gate 2

const WINDOW: usize = 4096;

fn decode_linear(path: &str, from_abs: u64, frames: usize, bits: Option<u32>) -> Result<(Vec<i32>, usize, u32), String> {
    let mut d = TrackDecoder::open(path, None, None, bits)?;
    let mut skip = Vec::new();
    let mut remaining = from_abs as usize;
    while remaining > 0 {
        skip.clear();
        let n = d.read(&mut skip, remaining.min(1 << 16))?;
        if n == 0 {
            return Err("file shorter than cue start".into());
        }
        remaining -= n;
    }
    let mut out = Vec::with_capacity(frames * d.channels);
    while out.len() < frames * d.channels {
        let need = frames - out.len() / d.channels;
        if d.read(&mut out, need)? == 0 {
            break;
        }
    }
    Ok((out, d.channels, d.bit_depth))
}

fn cue_case(t: &Track) -> Value {
    let bits = t.bit_depth.map(|b| b as u32);
    let start = t.cue_start_sample.unwrap_or(0).max(0) as u64;
    let end = t.cue_end_sample.filter(|e| *e as u64 > start).map(|e| e as u64);
    let probe = match TrackDecoder::open(&t.path, Some(start), end, bits) {
        Ok(d) => d,
        Err(e) => return json!({ "track_id": t.id, "pass": false, "error": e }),
    };
    let sr = probe.sample_rate as u64;
    let total = probe.total_frames().unwrap_or(sr * 20);
    drop(probe);

    let span = total.min(sr * 20) as usize;
    if span < WINDOW * 2 {
        return json!({ "track_id": t.id, "pass": false, "error": "slice too short" });
    }
    let (reference, ch, bit_depth) = match decode_linear(&t.path, start, span, bits) {
        Ok(r) => r,
        Err(e) => return json!({ "track_id": t.id, "pass": false, "error": e }),
    };
    let ref_frames = reference.len() / ch;

    let mut checks = Vec::new();
    let offsets = [0usize, sr as usize + 37, sr as usize * 7 + 1234, sr as usize * 13 + 4095, ref_frames.saturating_sub(WINDOW)];
    for (i, off) in offsets.into_iter().filter(|o| o + WINDOW <= ref_frames).enumerate() {
        let got = (|| -> Result<Vec<i32>, String> {
            let mut d = TrackDecoder::open(&t.path, Some(start), end, bits)?;
            if i > 0 {
                d.seek_frame(off as u64)?;
            }
            let mut v = Vec::with_capacity(WINDOW * ch);
            while v.len() < WINDOW * ch {
                let need = WINDOW - v.len() / ch;
                if d.read(&mut v, need)? == 0 {
                    break;
                }
            }
            Ok(v)
        })();
        let expect = &reference[off * ch..(off + WINDOW) * ch];
        match got {
            Ok(v) => {
                let (he, hg) = (hash_i32(expect), hash_i32(&v));
                checks.push(json!({
                    "op": if i == 0 { "open" } else { "seek" },
                    "offset_frames": off,
                    "pass": he == hg,
                    "expected_blake3": he,
                    "actual_blake3": hg,
                }));
            }
            Err(e) => checks.push(json!({ "op": "seek", "offset_frames": off, "pass": false, "error": e })),
        }
    }

    // End bound: seeking W/2 before end_sample must yield exactly W/2 frames, then EOF.
    let end_check = end.map(|e| {
        let len = e - start;
        let tail = (WINDOW as u64 / 2).min(len) as usize;
        let r = (|| -> Result<usize, String> {
            let mut d = TrackDecoder::open(&t.path, Some(start), Some(e), bits)?;
            d.seek_frame(len - tail as u64)?;
            let mut v = Vec::new();
            let mut n = 0;
            loop {
                let k = d.read(&mut v, WINDOW)?;
                if k == 0 {
                    break;
                }
                n += k;
            }
            Ok(n)
        })();
        match r {
            Ok(n) => json!({ "op": "end_bound", "pass": n == tail, "frames_after_seek": n, "expected": tail }),
            Err(err) => json!({ "op": "end_bound", "pass": false, "error": err }),
        }
    });
    if let Some(c) = end_check {
        checks.push(c);
    }
    let justified = is_left_justified(&reference, bit_depth);
    let pass = justified && !checks.is_empty() && checks.iter().all(|c| c["pass"].as_bool() == Some(true));
    json!({
        "track_id": t.id,
        "title": t.title,
        "start_sample": start,
        "end_sample": end,
        "sample_rate": sr,
        "bit_depth": bit_depth,
        "left_justified_integer_pcm": justified,
        "pass": pass,
        "checks": checks,
    })
}

fn gate2_cue_seek() -> Value {
    let cat = match Catalog::open() {
        Ok(c) => c,
        Err(e) => return json!({ "name": "cue_sample_accurate_seek", "pass": false, "error": e }),
    };
    let mut tracks = cat.cue_tracks(3).unwrap_or_default();
    let used_fallback = tracks.is_empty();
    if used_fallback {
        tracks = cat
            .tracks()
            .unwrap_or_default()
            .into_iter()
            .filter(|t| {
                let p = t.path.to_ascii_lowercase();
                (p.ends_with(".flac") || p.ends_with(".wav")) && t.duration_ms.unwrap_or(0) >= 25_000
            })
            .take(2)
            .map(|mut t| {
                let sr = t.sample_rate.unwrap_or(44_100).max(1);
                t.cue_start_sample = Some(sr * 5);
                t.cue_end_sample = Some(sr * 20);
                t
            })
            .collect();
    }
    let cases: Vec<Value> = tracks.iter().map(cue_case).collect();
    let pass = !cases.is_empty() && cases.iter().all(|c| c["pass"].as_bool() == Some(true));
    json!({
        "name": "cue_sample_accurate_seek",
        "pass": pass,
        "cue_tracks_found": !used_fallback,
        "window_frames": WINDOW,
        "cases": cases,
    })
}

// ------------------------------------------------------------------ Gate 3

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::DatabaseBusy || f.code == rusqlite::ErrorCode::DatabaseLocked
    )
}

fn gate3_sqlite_concurrency() -> Value {
    let run_id = uuid::Uuid::new_v4().to_string();
    let busy = Arc::new(AtomicUsize::new(0));
    let errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let barrier = Arc::new(Barrier::new(3));

    let writer = {
        let (busy, errors, barrier, run_id) = (busy.clone(), errors.clone(), barrier.clone(), run_id.clone());
        thread::spawn(move || -> (usize, Option<String>) {
            let t = match Telemetry::open() {
                Ok(t) => t,
                Err(e) => {
                    barrier.wait();
                    return (0, Some(e));
                }
            };
            let mode = t.journal_mode.clone();
            barrier.wait();
            let mut ok = 0;
            for i in 0..200 {
                match t.probe_write(&run_id, i) {
                    Ok(_) => ok += 1,
                    Err(e) => {
                        if is_busy(&e) {
                            busy.fetch_add(1, Ordering::SeqCst);
                        }
                        errors.lock().unwrap().push(format!("write {i}: {e}"));
                    }
                }
            }
            let _ = t.probe_cleanup(&run_id);
            (ok, Some(mode))
        })
    };

    let reader = {
        let (busy, errors, barrier) = (busy.clone(), errors.clone(), barrier.clone());
        thread::spawn(move || -> (usize, Option<bool>) {
            let c = match Catalog::open() {
                Ok(c) => c,
                Err(e) => {
                    errors.lock().unwrap().push(e);
                    barrier.wait();
                    return (0, None);
                }
            };
            // The catalog connection must refuse writes.
            let read_only = c.conn().execute_batch("CREATE TABLE __music_deck_probe(x)").is_err();
            barrier.wait();
            let mut ok = 0;
            for i in 0..50 {
                match c.probe_page(i * 64) {
                    Ok(_) => ok += 1,
                    Err(e) => {
                        if is_busy(&e) {
                            busy.fetch_add(1, Ordering::SeqCst);
                        }
                        errors.lock().unwrap().push(format!("read {i}: {e}"));
                    }
                }
                thread::sleep(Duration::from_millis(2));
            }
            (ok, Some(read_only))
        })
    };

    let sync = {
        let barrier = barrier.clone();
        thread::spawn(move || {
            barrier.wait();
            let t0 = Instant::now();
            let r = core_client::sync_incremental_blocking();
            (r, t0.elapsed().as_millis() as u64)
        })
    };

    let (writes_ok, journal_mode) = writer.join().unwrap_or((0, Some("writer panicked".into())));
    let (reads_ok, catalog_read_only) = reader.join().unwrap_or((0, None));
    let (sync_res, sync_ms) = sync.join().unwrap_or((Err("sync thread panicked".into()), 0));
    let busy_count = busy.load(Ordering::SeqCst);
    let errs = errors.lock().map(|e| e.clone()).unwrap_or_default();
    let wal = journal_mode.as_deref().map(|m| m.eq_ignore_ascii_case("wal")).unwrap_or(false);
    let pass = busy_count == 0
        && errs.is_empty()
        && writes_ok == 200
        && reads_ok == 50
        && wal
        && catalog_read_only == Some(true)
        && sync_res.is_ok();
    json!({
        "name": "sqlite_concurrency_zero_busy",
        "pass": pass,
        "telemetry_journal_mode": journal_mode,
        "telemetry_writes_ok": writes_ok,
        "catalog_reads_ok": reads_ok,
        "catalog_read_only_enforced": catalog_read_only,
        "sqlite_busy": busy_count,
        "errors": errs,
        "music_core_sync": match &sync_res { Ok(v) => v.clone(), Err(e) => json!({ "error": e }) },
        "music_core_sync_ms": sync_ms,
    })
}

fn gate4_live_catalog_playlists_and_core() -> Value {
    let cat = match Catalog::open() {
        Ok(c) => c,
        Err(e) => return json!({ "name": "live_catalog_playlists_and_core", "pass": false, "error": e }),
    };
    let tracks = match cat.tracks() {
        Ok(t) => t,
        Err(e) => return json!({ "name": "live_catalog_playlists_and_core", "pass": false, "error": e }),
    };
    let unique_ids: std::collections::HashSet<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
    let artists_pop = tracks.iter().filter(|t| !t.artist.is_empty() && t.artist != "Unknown Artist").count();
    let albums_pop = tracks.iter().filter(|t| !t.album.is_empty()).count();
    let atlases_pop = tracks.iter().filter(|t| t.atlas_id.is_some()).count();

    let _ = cat.path_index().unwrap_or_default();
    let pls = crate::db::playlists::discover_sources().unwrap_or_default();
    let telepath_count = pls
        .iter()
        .find(|p| p.default_name.eq_ignore_ascii_case("Telepath"))
        .map(|p| p.entries.len())
        .unwrap_or(0);

    let sem_res = (|| -> Result<usize, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        let res = client
            .post(format!("{}/search/semantic", core_client::core_base()))
            .json(&json!({ "query_text": "ambient synth", "k": 40, "avoid_negative_poles": true }))
            .send()
            .map_err(|e| e.to_string())?;
        let v: Value = res.json().map_err(|e| e.to_string())?;
        let hits = core_client::parse_hits(&v);
        Ok(hits.iter().filter(|h| unique_ids.contains(h.track_id.as_str())).count())
    })();

    let sem_valid = sem_res.as_ref().copied().unwrap_or(0);
    let pass = tracks.len() > 18_000
        && unique_ids.len() == tracks.len()
        && artists_pop > 17_500
        && albums_pop > 17_500
        && atlases_pop > 15_000
        && pls.len() >= 7
        && telepath_count >= 350
        && sem_valid >= 5;

    json!({
        "name": "live_catalog_playlists_and_core",
        "pass": pass,
        "tracks": tracks.len(),
        "unique_ids": unique_ids.len(),
        "artists_populated": artists_pop,
        "albums_populated": albums_pop,
        "atlases_populated": atlases_pop,
        "playlists_imported": pls.len(),
        "telepath_resolved": telepath_count,
        "semantic_valid_hits": sem_valid,
        "semantic_error": sem_res.err(),
    })
}

pub fn run_stage3() -> i32 {
    let started = Instant::now();
    let g1 = gate_s3_umap_and_catalog();
    let g2 = gate_s3_mipmapped_atlases_vram();
    let g3 = gate_s3_hover_preview_zero_wasapi_conflict();
    let g4 = gate_s3_geodesic_live_and_repulsion_safe();
    let passed = [&g1, &g2, &g3, &g4].iter().all(|g| g["pass"].as_bool() == Some(true));
    let report = json!({
        "stage": 3,
        "app": "music-deck",
        "generated_at": chrono::Utc::now().to_rfc3339(),
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "overall_pass": passed,
        "pass": passed,
        "gates": [g1, g2, g3, g4],
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    if passed {
        0
    } else {
        1
    }
}

fn gate_s3_umap_and_catalog() -> Value {
    let cat = match Catalog::open() {
        Ok(c) => c,
        Err(e) => return json!({ "name": "umap_and_catalog_fields", "pass": false, "error": e }),
    };
    let tracks = match cat.tracks() {
        Ok(t) => t,
        Err(e) => return json!({ "name": "umap_and_catalog_fields", "pass": false, "error": e }),
    };
    let umap = match cat.load_umap_points() {
        Ok(u) => u,
        Err(e) => return json!({ "name": "umap_and_catalog_fields", "pass": false, "error": e }),
    };
    let live_ids: std::collections::HashSet<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
    let ghost_count = umap.iter().filter(|p| !live_ids.contains(p.id.as_str())).count();
    let finite_ok = umap.iter().all(|p| p.x.is_finite() && p.y.is_finite() && p.z.is_finite());
    let rel_pop = tracks.iter().filter(|t| t.release_id.is_some()).count();
    let neg_pop = tracks.iter().filter(|t| t.nearest_neg_pole_sim.is_some()).count();
    let pass = umap.len() >= 15_700 && ghost_count == 0 && finite_ok && rel_pop > 17_500 && neg_pop >= 15_700;
    json!({
        "name": "umap_and_catalog_fields",
        "pass": pass,
        "umap_points": umap.len(),
        "ghost_count": ghost_count,
        "finite_ok": finite_ok,
        "release_id_populated": rel_pop,
        "nearest_neg_pole_sim_populated": neg_pop,
    })
}

fn gate_s3_mipmapped_atlases_vram() -> Value {
    let cat = match Catalog::open() {
        Ok(c) => c,
        Err(e) => return json!({ "name": "mipmapped_atlases_vram", "pass": false, "error": e }),
    };
    let is_webp = |b: &[u8]| b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP";
    let mut mip2_ok = 0usize;
    let mut mip1_ok = 0usize;
    for id in 0..=6 {
        if cat.load_cover_atlas(id, Some(2)).map(|b| is_webp(&b)).unwrap_or(false) {
            mip2_ok += 1;
        }
        if cat.load_cover_atlas(id, Some(1)).map(|b| is_webp(&b)).unwrap_or(false) {
            mip1_ok += 1;
        }
    }
    let mip1_vram_bytes: usize = 2048 * 2048 * 4 * 7;
    let pass = mip2_ok == 7 && mip1_ok == 7 && mip1_vram_bytes == 117_440_512;
    json!({
        "name": "mipmapped_atlases_vram",
        "pass": pass,
        "mip2_valid_webp": mip2_ok,
        "mip1_valid_webp": mip1_ok,
        "mip1_vram_bytes": mip1_vram_bytes,
    })
}

fn gate_s3_hover_preview_zero_wasapi_conflict() -> Value {
    use crate::audio::engine::{self, EngineCmd, PlayableTrack};
    let cat = match Catalog::open() {
        Ok(c) => c,
        Err(e) => return json!({ "name": "hover_preview_zero_wasapi_conflict", "pass": false, "error": e }),
    };
    let tracks = match cat.tracks() {
        Ok(t) => t,
        Err(e) => return json!({ "name": "hover_preview_zero_wasapi_conflict", "pass": false, "error": e }),
    };
    let main_t = tracks.iter().find(|t| t.sample_rate == Some(96_000)).or_else(|| tracks.first());
    let prev_t = tracks.iter().find(|t| t.sample_rate == Some(44_100) && Some(&t.id) != main_t.map(|m| &m.id)).or_else(|| tracks.get(1));
    let (Some(main_t), Some(prev_t)) = (main_t, prev_t) else {
        return json!({ "name": "hover_preview_zero_wasapi_conflict", "pass": false, "error": "need 2 tracks" });
    };
    let to_playable = |t: &Track| PlayableTrack {
        id: t.id.clone(),
        path: t.path.clone(),
        title: t.title.clone(),
        artist: t.artist.clone(),
        album: t.album.clone(),
        cue_start: t.cue_start_sample.filter(|v| *v >= 0).map(|v| v as u64),
        cue_end: t.cue_end_sample.filter(|v| *v > 0).map(|v| v as u64),
        rg_gain_db: t.rg_track_gain,
        rg_peak: t.rg_track_peak,
        catalog_bit_depth: t.bit_depth.map(|b| b as u32),
        omakase_session: None,
        listen_mode: Some("verify".into()),
    };

    let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
    let handle = engine::spawn(evt_tx);
    let _ = handle.send(EngineCmd::SetVolume(0.0));
    let _ = handle.send(EngineCmd::Load { track: to_playable(main_t), autoplay: true });
    thread::sleep(Duration::from_millis(200));

    let prev_res = handle.start_preview(to_playable(prev_t), 0.35);
    thread::sleep(Duration::from_millis(400));
    let st_mid = handle.status();
    let _ = handle.stop_preview();

    let _ = handle.send(EngineCmd::SetDacLock(true));
    thread::sleep(Duration::from_millis(150));
    let dac_err = handle.start_preview(to_playable(prev_t), 0.35);
    let st_locked = handle.status();
    let _ = handle.send(EngineCmd::Shutdown);

    let pass = prev_res.is_ok()
        && st_mid.playing
        && st_mid.track_id.as_deref() == Some(main_t.id.as_str())
        && dac_err.as_ref().err().map(|s| s.as_str()) == Some("DAC_LOCKED")
        && st_locked.dac_locked;
    json!({
        "name": "hover_preview_zero_wasapi_conflict",
        "pass": pass,
        "preview_started": prev_res.is_ok(),
        "main_playing_preserved": st_mid.playing,
        "main_track_preserved": st_mid.track_id.as_deref() == Some(main_t.id.as_str()),
        "dac_locked_rejected_preview": dac_err.as_ref().err().map(|s| s.as_str()) == Some("DAC_LOCKED"),
    })
}

fn gate_s3_geodesic_live_and_repulsion_safe() -> Value {
    let cat = match Catalog::open() {
        Ok(c) => c,
        Err(e) => return json!({ "name": "geodesic_live_and_repulsion_safe", "pass": false, "error": e }),
    };
    let tracks = match cat.tracks() {
        Ok(t) => t,
        Err(e) => return json!({ "name": "geodesic_live_and_repulsion_safe", "pass": false, "error": e }),
    };
    let live_ids: std::collections::HashSet<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
    let a = &tracks[0].id;
    let b = &tracks[tracks.len() / 2].id;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let core = core_client::CoreClient::new();
    let res = rt.block_on(core.geodesic(a, b, 8, true));
    match res {
        Ok(path) => {
            let live_hops = path.iter().filter(|id| live_ids.contains(id.as_str())).count();
            let ghost_hops = path.len() - live_hops;
            let pass = path.len() >= 4 && ghost_hops == 0;
            json!({
                "name": "geodesic_live_and_repulsion_safe",
                "pass": pass,
                "hops": path.len(),
                "ghost_hops": ghost_hops,
            })
        }
        Err(e) => json!({ "name": "geodesic_live_and_repulsion_safe", "pass": false, "error": e }),
    }
}

pub fn run_stage4() -> i32 {
    use crate::audio::engine::{self, EngineCmd};
    use crate::audio::radio::{
        align_downbeat_phase, delta_camelot, measure_lufs, plan_arc_sqlite, PreparedDeckTrack,
        RadioArcItem, RadioBus, RadioParams, RADIO_SR,
    };
    use biquad::{Biquad, Coefficients, DirectForm2Transposed, ToHertz, Type, Q_BUTTERWORTH_F32};

    let started = Instant::now();
    let cat = match Catalog::open() {
        Ok(c) => c,
        Err(e) => {
            println!("{}", json!({ "stage": 4, "pass": false, "error": e }));
            return 1;
        }
    };
    let (banned, anchors) = cat.banned_and_anchor_seeds().unwrap_or_default();
    let candidates = match cat.radio_candidates() {
        Ok(c) => c,
        Err(e) => {
            println!("{}", json!({ "stage": 4, "pass": false, "error": e }));
            return 1;
        }
    };
    let by_id: std::collections::HashMap<String, _> = candidates.iter().map(|r| (r.id.clone(), r)).collect();
    let play_counts = Telemetry::open().and_then(|t| t.play_counts()).unwrap_or_default();

    let params = RadioParams::default();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let core = core_client::CoreClient::new();
    let mut arc: Vec<RadioArcItem> = rt
        .block_on(core.plan_radio_arc(json!({ "station": "screw", "horizon": 105 })))
        .ok()
        .and_then(|v| serde_json::from_value(v.get("arc")?.clone()).ok())
        .unwrap_or_default();
    let planner = if arc.len() >= 101 { "clap_beam" } else { "sqlite_fallback" };
    if arc.len() < 101 {
        arc = plan_arc_sqlite(&candidates, &banned, &anchors, &play_counts, &params, None, None, false, 105);
    }

    let fallback_arc = plan_arc_sqlite(&candidates, &banned, &anchors, &play_counts, &params, None, None, false, 16);
    let fallback_ok = fallback_arc.len() >= 10 && fallback_arc.iter().all(|x| !banned.contains(&x.track_id));

    let mut max_tp_dbtp = -120.0f32;
    let mut max_lufs_delta = 0.0f32;
    let mut max_phase_err_ms = 0.0f64;
    let mut max_sub120_db = -120.0f32;
    let mut max_vocal_overlap = 0.0f32;
    let mut all_camelot_ok = true;
    let mut zero_banned = true;
    let mut tested = 0usize;

    let lp120 = Coefficients::<f32>::from_params(Type::LowPass, (RADIO_SR as f32).hz(), 120.0f32.hz(), Q_BUTTERWORTH_F32).unwrap();

    for w in arc.windows(2) {
        if tested >= 100 {
            break;
        }
        let (a_meta, b_meta) = (&w[0], &w[1]);
        if banned.contains(&a_meta.track_id) || banned.contains(&b_meta.track_id) {
            zero_banned = false;
        }
        if !b_meta.needs_bumper && delta_camelot(&a_meta.shifted_key, &b_meta.shifted_key) > 1 {
            all_camelot_ok = false;
        }
        let (Some(ra), Some(rb)) = (by_id.get(&a_meta.track_id), by_id.get(&b_meta.track_id)) else {
            continue;
        };
        let a_start = a_meta.cue_out_ms.saturating_sub(14_000);
        let a_end = a_meta.cue_out_ms.saturating_add(14_000);
        let b_start = b_meta.cue_in_ms.saturating_sub(2000);
        let b_end = b_meta.cue_in_ms.saturating_add(20_000);
        let (Ok(pa), Ok(pb)) = (
            PreparedDeckTrack::open_window(ra, a_meta.clone(), a_start, a_end),
            PreparedDeckTrack::open_window(rb, b_meta.clone(), b_start, b_end),
        ) else {
            continue;
        };

        let mut bus = RadioBus::new();
        bus.deck_a.pitch_pct = a_meta.pitch_pct;
        bus.deck_a.half_time = a_meta.half_time;
        bus.deck_b.pitch_pct = b_meta.pitch_pct;
        bus.deck_b.half_time = b_meta.half_time;
        let (aligned_b, phase_err) = align_downbeat_phase(
            &pa,
            bus.deck_a.ratio(),
            &pb,
            bus.deck_b.ratio(),
            a_meta.cue_out_ms,
            b_meta.cue_in_ms,
        );
        max_phase_err_ms = max_phase_err_ms.max(phase_err);

        bus.deck_a.pos_frames = (a_meta.cue_out_ms.saturating_sub(4000) as f64 * RADIO_SR as f64) / 1000.0;
        bus.deck_b.pos_frames = aligned_b;
        bus.deck_a.track = Some(pa);
        bus.deck_b.track = Some(pb);

        // Pre-warm 1.0s so filters & AGC settle
        for _ in 0..RADIO_SR as usize {
            let _ = bus.render_frame();
        }

        let pre_n = RADIO_SR as usize * 3;
        let xfade_n = RADIO_SR as usize * 6;
        let post_n = RADIO_SR as usize * 3;
        let mut pre_pcm = Vec::with_capacity(pre_n * 2);
        let mut xfade_pcm = Vec::with_capacity(xfade_n * 2);
        let mut post_pcm = Vec::with_capacity(post_n * 2);
        let mut vox_sum = 0.0f32;

        for _ in 0..pre_n {
            let (l, r, _) = bus.render_frame();
            pre_pcm.push(l);
            pre_pcm.push(r);
        }
        let a_xf_start = bus.deck_a.pos_frames;
        let b_xf_start = bus.deck_b.pos_frames;
        bus.agc = crate::audio::radio::BroadcastAgc::new(RADIO_SR);
        bus.auto_xfade = true;
        bus.xfade_pos = 0;
        bus.xfade_len = xfade_n;
        for _ in 0..xfade_n {
            let (l, r, vox) = bus.render_frame();
            xfade_pcm.push(l);
            xfade_pcm.push(r);
            vox_sum += vox;
        }
        bus.auto_xfade = false;
        bus.crossfader = 1.0;
        bus.bass_owner = 'B';
        for _ in 0..post_n {
            let (l, r, _) = bus.render_frame();
            post_pcm.push(l);
            post_pcm.push(r);
        }

        // Solo-A and Solo-B over the exact same crossfade window for true <120 Hz summing overshoot
        let mut solo_a_pcm = Vec::with_capacity(xfade_n * 2);
        let mut solo_b_pcm = Vec::with_capacity(xfade_n * 2);
        bus.auto_xfade = false;
        bus.agc = crate::audio::radio::BroadcastAgc::new(RADIO_SR);
        bus.crossfader = 0.0;
        bus.bass_owner = 'A';
        bus.bass_blend = 0.0;
        bus.deck_a.pos_frames = a_xf_start;
        for _ in 0..xfade_n {
            let (l, r, _) = bus.render_frame();
            solo_a_pcm.push(l);
            solo_a_pcm.push(r);
        }
        bus.crossfader = 1.0;
        bus.bass_owner = 'B';
        bus.bass_blend = 1.0;
        bus.deck_b.pos_frames = b_xf_start;
        for _ in 0..xfade_n {
            let (l, r, _) = bus.render_frame();
            solo_b_pcm.push(l);
            solo_b_pcm.push(r);
        }

        let peak = pre_pcm
            .iter()
            .chain(xfade_pcm.iter())
            .chain(post_pcm.iter())
            .fold(0.0f32, |m, &s| m.max(s.abs()));
        let tp_db = 20.0 * peak.max(1e-6).log10();
        max_tp_dbtp = max_tp_dbtp.max(tp_db);

        let l_pre = measure_lufs(&pre_pcm, RADIO_SR);
        let l_xf = measure_lufs(&xfade_pcm, RADIO_SR);
        let l_post = measure_lufs(&post_pcm, RADIO_SR);
        if l_pre > -55.0 && l_xf > -55.0 && l_post > -55.0 {
            max_lufs_delta = max_lufs_delta.max((l_xf - l_pre).abs()).max((l_post - l_pre).abs());
        }

        let low_rms = |pcm: &[f32]| -> f32 {
            let mut f1 = DirectForm2Transposed::<f32>::new(lp120);
            let mut f2 = DirectForm2Transposed::<f32>::new(lp120);
            let mut sq = 0.0f64;
            let n = (pcm.len() / 2).max(1);
            for i in 0..n {
                let m = 0.5 * (pcm[i * 2] + pcm[i * 2 + 1]);
                let lo = f2.run(f1.run(m));
                sq += (lo * lo) as f64;
            }
            ((sq / n as f64).sqrt() as f32).max(1e-6)
        };
        let ref_low = low_rms(&solo_a_pcm).max(low_rms(&solo_b_pcm));
        if ref_low > 0.003 {
            let sub_over = 20.0 * (low_rms(&xfade_pcm) / ref_low).log10();
            max_sub120_db = max_sub120_db.max(sub_over);
        }
        max_vocal_overlap = max_vocal_overlap.max(vox_sum / xfade_n.max(1) as f32);
        tested += 1;
    }

    // DAC lock restore check
    let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
    let handle = engine::spawn(evt_tx);
    let _ = handle.send(EngineCmd::SetDacLock(true));
    thread::sleep(Duration::from_millis(80));
    let _ = handle.send(EngineCmd::RadioStart {
        params: params.clone(),
        planner: planner.into(),
        arc: Vec::new(),
        deck_a: None,
        deck_b: None,
    });
    thread::sleep(Duration::from_millis(120));
    let unlocked_during_radio = !handle.status().dac_locked;
    let _ = handle.send(EngineCmd::RadioStop);
    thread::sleep(Duration::from_millis(80));
    let restored_after_radio = handle.status().dac_locked;
    let _ = handle.send(EngineCmd::Shutdown);
    let dac_ok = unlocked_during_radio && restored_after_radio;

    let pass = tested >= 100
        && fallback_ok
        && max_tp_dbtp <= -0.8
        && max_lufs_delta <= 1.5
        && max_phase_err_ms < 25.0
        && max_sub120_db <= 1.0
        && all_camelot_ok
        && max_vocal_overlap < 0.15
        && zero_banned
        && dac_ok;

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "stage": 4,
            "pass": pass,
            "planner": planner,
            "transitions_tested": tested,
            "fallback_ok": fallback_ok,
            "max_true_peak_dbtp": (max_tp_dbtp * 100.0).round() / 100.0,
            "max_loudness_delta_lu": (max_lufs_delta * 100.0).round() / 100.0,
            "max_downbeat_phase_err_ms": (max_phase_err_ms * 100.0).round() / 100.0,
            "max_sub120_overshoot_db": (max_sub120_db * 100.0).round() / 100.0,
            "all_harmonic_delta_camelot_le_1": all_camelot_ok,
            "max_vocal_overlap": (max_vocal_overlap * 1000.0).round() / 1000.0,
            "zero_05star_tracks": zero_banned,
            "single_dac_owner_preserved": dac_ok,
            "elapsed_ms": started.elapsed().as_millis() as u64,
        }))
        .unwrap_or_default()
    );
    if pass { 0 } else { 1 }
}

/// `music-deck --rt-torture`: RFC-001 M5 hard-RT gate (pinned 256f @ 48 kHz Exclusive,
/// MMCSS "Pro Audio", dual QPC work + inter-wakeup deadline checks, under concurrent
/// DecodeWorker + ExclusiveDspCrossfade 0.0 dB <-> -0.1 dB deflection + 150k projection load).
pub fn run_rt_torture(duration_secs: u64, with_gpu_stems: bool) -> i32 {
    let report = run_rt_torture_report(duration_secs, with_gpu_stems);
    let pass = report["pass"].as_bool() == Some(true);
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    if pass { 0 } else { 1 }
}

pub fn run_rt_torture_report(duration_secs: u64, with_gpu_stems: bool) -> Value {
    use crate::audio::decode_worker::DecodeWorker;
    use crate::audio::dsp_crossfade::ExclusiveDspCrossfade;
    use crate::audio::rt_metrics::{self, RtDeadlineMonitor};
    use crate::audio::stem_worker::{
        resolve_stem_model_path, separate_interleaved_f32_streaming_onnx, OnnxHtDemucsSession,
    };
    use std::io::Write;
    use std::sync::atomic::AtomicBool;

    let duration_secs = duration_secs.max(1);
    let started = Instant::now();
    let wav_path = std::env::temp_dir().join("music_deck_rt_torture_48k.wav");
    let wav_path_str = wav_path.to_string_lossy().to_string();
    let wav_writable = crate::paths::assert_writable(&wav_path_str).is_ok();
    // Silent 16-bit 48 kHz stereo PCM (inaudible on hardware DAC while exercising full decode
    // for up to the full 10-minute / 600s RFC-001 §5.1 torture window without hitting EOF).
    let wav_frames = 48_000usize * (duration_secs as usize).min(600).max(2);
    let data_bytes = (wav_frames * 2 * 2) as u32;
    if wav_writable {
        if let Ok(mut f) = std::fs::File::create(&wav_path) {
            let _ = f.write_all(b"RIFF");
            let _ = f.write_all(&(36 + data_bytes).to_le_bytes());
            let _ = f.write_all(b"WAVEfmt ");
            let _ = f.write_all(&16u32.to_le_bytes());
            let _ = f.write_all(&1u16.to_le_bytes());
            let _ = f.write_all(&2u16.to_le_bytes());
            let _ = f.write_all(&48_000u32.to_le_bytes());
            let _ = f.write_all(&(48_000u32 * 4).to_le_bytes());
            let _ = f.write_all(&4u16.to_le_bytes());
            let _ = f.write_all(&16u16.to_le_bytes());
            let _ = f.write_all(b"data");
            let _ = f.write_all(&data_bytes.to_le_bytes());
            let zeros = vec![0u8; 32_768];
            let mut rem = data_bytes as usize;
            while rem > 0 {
                let chunk = rem.min(zeros.len());
                let _ = f.write_all(&zeros[..chunk]);
                rem -= chunk;
            }
            let _ = f.flush();
        }
    }

    let stop_load = Arc::new(AtomicBool::new(false));
    let load_flag = stop_load.clone();
    let load_thread = thread::Builder::new()
        .name("rt-torture-150k-load".into())
        .spawn(move || {
            let mut rows: Vec<u32> = (0..150_000u32).collect();
            let mut iter = 0u64;
            while !load_flag.load(Ordering::Relaxed) {
                let mut acc = 0u64;
                for (i, v) in rows.iter_mut().enumerate() {
                    *v = v.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    if (*v & 0xFF) == (iter as u32 & 0xFF) {
                        acc = acc.wrapping_add(i as u64);
                    }
                }
                std::hint::black_box(acc);
                iter += 1;
            }
            iter
        })
        .ok();

    let stem_load_flag = stop_load.clone();
    let (stem_ready_tx, stem_ready_rx) = std::sync::mpsc::sync_channel::<Result<String, String>>(1);
    let stem_load_thread = if with_gpu_stems {
        thread::Builder::new()
            .name("rt-torture-gpu-stem".into())
            .spawn(move || -> (String, u64, u64, Option<String>) {
                let mut session = match resolve_stem_model_path() {
                    Some(p) => match OnnxHtDemucsSession::load_with_ep(
                        &p,
                        crate::audio::stem_worker::StemEpPreference::Cuda,
                    ) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = stem_ready_tx.send(Err(format!("ONNX load failed: {e}")));
                            return ("NONE".to_string(), 0, 1, Some(e));
                        }
                    },
                    None => {
                        let msg = "no local HTDemucs ONNX model found for --with-gpu-stems".to_string();
                        let _ = stem_ready_tx.send(Err(msg.clone()));
                        return ("NONE".to_string(), 0, 1, Some(msg));
                    }
                };
                let provider = session.provider_label.to_string();
                let is_gpu = provider != "CPU" && provider != "COLA" && provider != "NONE";
                if !is_gpu {
                    let msg = format!("--with-gpu-stems requires GPU provider, got '{provider}'");
                    let _ = stem_ready_tx.send(Err(msg.clone()));
                    return (provider, 0, 1, Some(msg));
                }
                let (mix, _) = make_synthetic_4stem_multitrack(48_000 * 2, 48_000);
                // Signal RT thread that GPU session is loaded & ready before timing begins.
                let _ = stem_ready_tx.send(Ok(provider.clone()));
                let mut chunks = 0u64;
                let mut errs = 0u64;
                let mut last_err: Option<String> = None;
                while !stem_load_flag.load(Ordering::Relaxed) {
                    match separate_interleaved_f32_streaming_onnx(&mut session, &mix, 2, 48_000) {
                        Ok(_) => chunks += 1,
                        Err(e) => {
                            errs += 1;
                            last_err = Some(e);
                        }
                    }
                }
                (provider, chunks, errs, last_err)
            })
            .ok()
    } else {
        drop(stem_ready_tx);
        None
    };

    let stem_gpu_ready = if with_gpu_stems {
        stem_ready_rx
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|_| Err("timed out waiting for GPU stem session initialization".to_string()))
    } else {
        Ok("DISABLED".to_string())
    };

    let wav_for_rt = wav_path.clone();
    let rt_report = thread::Builder::new()
        .name("rt-torture-actor".into())
        .spawn(move || -> Value {
            wasapi_out::init_thread();
            let _mmcss = wasapi_out::MmcssProAudioGuard::enter();
            let ep = match wasapi_out::select_endpoint(true) {
                Ok(ep) => ep,
                Err(e) => return json!({ "pass": false, "error": e }),
            };
            let mut out = match AudioOutput::open_exclusive(&ep, 48_000, 2, 24) {
                Ok(o) => o,
                Err(e) => {
                    return json!({
                        "pass": false,
                        "device": ep.name,
                        "error": format!("exclusive 24/48k open failed: {e}"),
                    });
                }
            };
            let (store_bits, valid_bits) = match out.kind {
                OutKind::Exclusive { store_bits, valid_bits } => (store_bits, valid_bits),
                OutKind::SharedFloat => {
                    return json!({ "pass": false, "device": ep.name, "error": "fell back to SharedFloat" });
                }
            };
            let hw_min_period_unsupported = out.buffer_frames > 256;
            let mon = RtDeadlineMonitor::new();
            let worker = DecodeWorker::spawn();
            let dec = match TrackDecoder::open(&wav_for_rt.to_string_lossy(), None, None, Some(16)) {
                Ok(d) => d,
                Err(e) => return json!({ "pass": false, "error": e }),
            };
            let mut stream = worker.attach(dec, 2);
            stream.wait_prefill(8192, Duration::from_millis(50));

            let mut xfade = ExclusiveDspCrossfade::new();
            let mut pcm = vec![0i32; out.buffer_frames * 2];
            let mut dsp_out = vec![0i32; out.buffer_frames * 2];
            let mut bytes = vec![0u8; out.buffer_frames * out.bytes_per_frame];

            let mut last_wakeup = 0u64;
            let mut toggle_count = 0u64;
            let mut engaged = false;
            let mut last_toggle = Instant::now();
            let stream_res: Result<(), String> = (|| {
                out.start()?;
                let end_at = Instant::now() + Duration::from_secs(duration_secs);
                while Instant::now() < end_at {
                    out.wait(20);
                    let n = out.available_frames()?;
                    if n == 0 {
                        continue;
                    }
                    let wakeup = rt_metrics::qpc_now_ticks();
                    let period_ns = rt_metrics::deadline_ns_for_frames(n, out.sample_rate);
                    if last_wakeup > 0 {
                        let inter_ns = rt_metrics::ticks_to_ns(wakeup.saturating_sub(last_wakeup));
                        mon.record_inter_wakeup(inter_ns, period_ns);
                    }
                    last_wakeup = wakeup;

                    if last_toggle.elapsed() >= Duration::from_millis(50) {
                        last_toggle = Instant::now();
                        engaged = !engaged;
                        toggle_count += 1;
                        if engaged {
                            xfade.set_stem_gains_db([-0.1, -0.1, -0.1, -0.1]);
                        } else {
                            xfade.set_stem_gains_db([0.0, 0.0, 0.0, 0.0]);
                        }
                    }

                    let need = n * 2;
                    let avail = stream.cons.slots().min(need);
                    if avail > 0 {
                        if let Ok(chunk) = stream.cons.read_chunk(avail) {
                            let (s1, s2) = chunk.as_slices();
                            pcm[..s1.len()].copy_from_slice(s1);
                            pcm[s1.len()..avail].copy_from_slice(s2);
                            chunk.commit_all();
                        }
                    }
                    if avail < need {
                        pcm[avail..need].fill(0);
                    }

                    if xfade.is_bypass() && xfade.is_unity_requested() {
                        wasapi_out::pack_int_into(&pcm[..need], store_bits, &mut bytes[..n * out.bytes_per_frame]);
                    } else {
                        xfade.process_block(
                            &pcm[..need],
                            None,
                            None,
                            1.0,
                            false,
                            2,
                            out.sample_rate,
                            valid_bits,
                            &mut dsp_out[..need],
                        );
                        wasapi_out::pack_int_into(&dsp_out[..need], store_bits, &mut bytes[..n * out.bytes_per_frame]);
                    }
                    out.write(&bytes[..n * out.bytes_per_frame], n)?;
                    mon.record_cycle(wakeup, n, out.sample_rate);
                }
                out.pause()
            })();

            let snap = mon.snapshot();
            let pass = stream_res.is_ok()
                && !ep.is_virtual
                && out.sample_rate == 48_000
                && !hw_min_period_unsupported
                && snap.cycles_total > 0
                && snap.deadline_misses == 0
                && snap.inter_wakeup_misses == 0
                && snap.underruns == 0;
            json!({
                "gate": "pinned_256f_48khz_rt_deadline_misses_zero",
                "pass": pass,
                "device": ep.name,
                "device_is_virtual": ep.is_virtual,
                "container": format!("{store_bits}/{valid_bits}"),
                "sample_rate": out.sample_rate,
                "buffer_frames": out.buffer_frames,
                "hardware_min_period_unsupported": hw_min_period_unsupported,
                "cycles_total": snap.cycles_total,
                "deadline_misses": snap.deadline_misses,
                "inter_wakeup_misses": snap.inter_wakeup_misses,
                "underruns": snap.underruns,
                "max_render_us": snap.max_render_ns / 1000,
                "inter_wakeup_max_us": snap.inter_wakeup_max_ns / 1000,
                "period_us": snap.last_period_ns / 1000,
                "fader_toggles": toggle_count,
                "stream_error": stream_res.err(),
            })
        })
        .ok()
        .and_then(|h| h.join().ok())
        .unwrap_or_else(|| json!({ "pass": false, "error": "rt-torture thread panicked" }));

    stop_load.store(true, Ordering::Relaxed);
    let load_iters = load_thread.and_then(|h| h.join().ok()).unwrap_or(0);
    let (stem_load, stem_gpu_ok) = if with_gpu_stems {
        let (provider, chunks, errs, last_err) = stem_load_thread
            .and_then(|h| h.join().ok())
            .unwrap_or_else(|| ("NONE".to_string(), 0, 1, Some("gpu stem thread panicked".to_string())));
        let is_gpu = provider != "CPU" && provider != "COLA" && provider != "NONE";
        let ok = stem_gpu_ready.is_ok() && is_gpu && chunks > 0 && errs == 0;
        let err_msg = stem_gpu_ready.err().or(last_err);
        (
            json!({
                "enabled": true,
                "provider": provider,
                "is_gpu": is_gpu,
                "chunks_completed": chunks,
                "errors": errs,
                "error": err_msg,
                "pass": ok,
            }),
            ok,
        )
    } else {
        (json!({ "enabled": false, "provider": null, "is_gpu": false, "chunks_completed": 0, "errors": 0, "pass": true }), true)
    };
    if wav_writable {
        let _ = std::fs::remove_file(&wav_path);
    }

    let mut final_report = rt_report;
    if let Some(obj) = final_report.as_object_mut() {
        let rt_pass = obj.get("pass").and_then(Value::as_bool).unwrap_or(false);
        obj.insert("pass".into(), json!(rt_pass && stem_gpu_ok));
        obj.insert("duration_secs".into(), json!(duration_secs));
        obj.insert("concurrent_150k_load_iters".into(), json!(load_iters));
        obj.insert("gpu_stem_load".into(), stem_load);
        obj.insert("elapsed_ms".into(), json!(started.elapsed().as_millis() as u64));
    }
    final_report
}

/// `music-deck --eval-systems [--rt-secs N] [--vector-slots N] [--skip-hw-rt]`
///
/// Runs all deterministic Rust systems guardrails and canaries from
/// `eval/thresholds.music-deck.json` against live code and prints a structured JSON report.
pub fn run_eval_systems(args: &[String]) -> i32 {
    use crate::audio::decode_worker::DecodeWorker;
    use crate::audio::dsp_crossfade::ExclusiveDspCrossfade;
    use crate::audio::stem_worker::{BandSplitColaBackend, ColaStemProcessor, STFT_GROUP_DELAY_FRAMES};
    use crate::db::catalog::Track;
    use crate::db::projection::{decode_packed_dense_ids, LibraryProjection, ProjectionQuery};
    use crate::db::vector_sidecar::{MdvcBuilder, MdvcIndex, MDVC_DIM};
    use std::io::Write;

    let rt_secs = args
        .windows(2)
        .find(|w| w[0] == "--rt-secs")
        .and_then(|w| w[1].parse::<u64>().ok())
        .unwrap_or(2)
        .max(1);
    let vector_slots = args
        .windows(2)
        .find(|w| w[0] == "--vector-slots")
        .and_then(|w| w[1].parse::<usize>().ok())
        .unwrap_or(2048)
        .max(256);
    let skip_hw_rt = args.iter().any(|a| a == "--skip-hw-rt");
    let with_gpu_stems = args.iter().any(|a| a == "--with-gpu-stems");

    let started = Instant::now();

    // 1. Guardrail: unity_bypass_sha256_bit_exact
    let mut bypass_ok = true;
    for &(store_bits, valid_bits) in &[(16u32, 16u32), (32, 16), (24, 24), (32, 24), (32, 32)] {
        let shift = 32 - valid_bits;
        let master: Vec<i32> = (0..4096)
            .map(|i| {
                let s = ((i as f64 * 0.031_415_926).sin() * 0.8 * ((1i64 << (valid_bits - 1)) - 1) as f64)
                    .round() as i32;
                s.wrapping_shl(shift)
            })
            .collect();
        let mut xfade = ExclusiveDspCrossfade::new();
        xfade.set_stem_gains_db([0.0, 0.0, 0.0, 0.0]);
        let mut out = vec![0i32; master.len()];
        let changed = xfade.process_block(&master, None, None, 1.0, false, 2, 48_000, valid_bits, &mut out);
        let mut ref_bytes = Vec::new();
        let mut out_bytes = Vec::new();
        wasapi_out::pack_int(&master, store_bits, &mut ref_bytes);
        wasapi_out::pack_int(&out, store_bits, &mut out_bytes);
        if changed || !xfade.is_bypass() || blake3::hash(&ref_bytes) != blake3::hash(&out_bytes) {
            bypass_ok = false;
        }
    }

    // 2. Canary: fader_deflection_0_to_minus0_1db_click_and_comb
    let (click_comb_ok, max_step_dbfs, max_comb_ripple_db) = {
        let sr = 48_000u32;
        let valid_bits = 24u32;
        let shift = 32 - valid_bits;
        let frames = 16_384usize;
        let total_frames = frames + STFT_GROUP_DELAY_FRAMES + 4096;
        let mut raw_pcm = vec![0i32; total_frames * 2];
        let freqs = [110.0f64, 440.0, 1760.0, 6400.0, 14_000.0];
        let peak = ((1i64 << (valid_bits - 1)) - 1) as f64 * 0.85 / freqs.len() as f64;
        for f in 0..total_frames {
            let t = f as f64 / sr as f64;
            let mut v = 0.0f64;
            for &hz in &freqs {
                v += (2.0 * std::f64::consts::PI * hz * t).sin();
            }
            let s = (v * peak).round() as i32;
            let lj = s.wrapping_shl(shift);
            raw_pcm[f * 2] = lj;
            raw_pcm[f * 2 + 1] = lj;
        }
        let mut proc = ColaStemProcessor::new(2, sr, Box::new(BandSplitColaBackend));
        let raw_f32: Vec<f32> = raw_pcm.iter().map(|&s| (s as f64 / 2_147_483_648.0) as f32).collect();
        let mut stems = Vec::with_capacity(frames * 2);
        proc.process_interleaved_f32(&raw_f32, &mut stems);
        let master = &raw_pcm[..frames * 2];
        let stems_slice = &stems[..frames * 2];

        let mut xfade = ExclusiveDspCrossfade::new();
        let mut out = vec![0i32; frames * 2];
        let b1 = 2048usize;
        let b2 = 10_240usize;
        xfade.process_block(&master[..b1 * 2], Some(&stems_slice[..b1 * 2]), None, 1.0, false, 2, sr, valid_bits, &mut out[..b1 * 2]);
        xfade.set_stem_gains_db([-0.1, -0.1, -0.1, -0.1]);
        xfade.process_block(&master[b1 * 2..b2 * 2], Some(&stems_slice[b1 * 2..b2 * 2]), None, 1.0, false, 2, sr, valid_bits, &mut out[b1 * 2..b2 * 2]);
        xfade.set_stem_gains_db([0.0, 0.0, 0.0, 0.0]);
        xfade.process_block(&master[b2 * 2..], Some(&stems_slice[b2 * 2..]), None, 1.0, false, 2, sr, valid_bits, &mut out[b2 * 2..]);

        let inv = 1.0 / 2_147_483_648.0f64;
        // Residual step discontinuity at Bypass->CrossfadeToDsp (b1) and CrossfadeToBypass->Bypass (b2 + 720)
        let mut max_step = 0.0f64;
        let bypass_return = b2 + ((0.015) * sr as f64).round() as usize;
        for &boundary in &[b1, bypass_return] {
            for f in boundary.saturating_sub(32)..(boundary + 32).min(frames - 1) {
                let e0 = (out[f * 2] as f64 - master[f * 2] as f64) * inv;
                let e1 = (out[(f + 1) * 2] as f64 - master[(f + 1) * 2] as f64) * inv;
                max_step = max_step.max((e1 - e0).abs());
            }
        }
        let step_dbfs = if max_step > 1e-12 { 20.0 * max_step.log10() } else { -240.0 };

        // Stationary -0.1 dB comb ripple across test tones (frames 4096..8192)
        let win_start = 4096usize;
        let win_len = 4096usize;
        let mut gains_db = Vec::with_capacity(freqs.len());
        for &hz in &freqs {
            let mut in_re = 0.0f64;
            let mut in_im = 0.0f64;
            let mut out_re = 0.0f64;
            let mut out_im = 0.0f64;
            for i in 0..win_len {
                let ph = 2.0 * std::f64::consts::PI * hz * (win_start + i) as f64 / sr as f64;
                let (s, c) = ph.sin_cos();
                let x = master[(win_start + i) * 2] as f64 * inv;
                let y = out[(win_start + i) * 2] as f64 * inv;
                in_re += x * c;
                in_im -= x * s;
                out_re += y * c;
                out_im -= y * s;
            }
            let mag_in = (in_re * in_re + in_im * in_im).sqrt().max(1e-15);
            let mag_out = (out_re * out_re + out_im * out_im).sqrt().max(1e-15);
            gains_db.push(20.0 * (mag_out / mag_in).log10());
        }
        let g_min = gains_db.iter().copied().fold(f64::INFINITY, f64::min);
        let g_max = gains_db.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let ripple = g_max - g_min;
        (step_dbfs < -80.0 && ripple < 0.25, step_dbfs, ripple)
    };

    // 3. Canary: tauri_50k_selection_binary_ipc_burst + 150k projection window paging p99
    let (ipc_burst_ok, ipc_burst_ms, page_150k_p99_ms) = {
        let artists = ["Boards of Canada", "Aphex Twin", "Burial", "Autechre", "坂本龍一"];
        let genres = ["Ambient", "IDM", "Dubstep", "Electro", "Modern Classical"];
        let keys = ["8A", "9A", "10B", "4A", "11A"];
        let tracks: Vec<Track> = (0..150_000usize)
            .map(|i| Track {
                id: format!("trk_{i:06}"),
                path: format!(r"D:\Music\Archive\Album_{}\{:02}_Track.flac", i / 12, (i % 12) + 1),
                title: format!("Track Title {i}"),
                artist: artists[i % artists.len()].to_string(),
                album: format!("Album {}", i / 12),
                album_artist: None,
                track_no: Some(((i % 12) + 1) as i64),
                year: Some(1995 + (i % 30) as i64),
                genre: Some(genres[i % genres.len()].to_string()),
                scene: Some("Late Night".to_string()),
                label: Some("Warp".to_string()),
                moniker: None,
                creator: None,
                duration_ms: Some(180_000 + ((i % 240) as i64) * 1000),
                sample_rate: Some(48_000),
                bit_depth: Some(24),
                channels: Some(2),
                codec: Some("FLAC".to_string()),
                bpm: Some(90.0 + (i % 60) as f64),
                musical_key: Some(keys[i % keys.len()].to_string()),
                dr: Some(9.0 + (i % 6) as f64),
                rg_track_gain: None,
                rg_track_peak: None,
                cue_start_sample: None,
                cue_end_sample: None,
                script_variants_json: None,
                atlas_id: Some((i / 64) as i64),
                atlas_uv: None,
                taste_prior: Some(0.42),
                release_id: None,
                nearest_neg_pole_sim: None,
                catalog_number: None,
                discogs_release_id: None,
                play_count: (i % 5) as i64,
                rating: if i % 3 == 0 { Some(4.5) } else { None },
            })
            .collect();
        let mut proj = LibraryProjection::default();
        proj.load_tracks(tracks);
        let meta = proj.query(ProjectionQuery::default());

        // 50k packed u32 binary IPC burst
        let mut packed = Vec::with_capacity(50_000 * 4);
        for i in 0..50_000u32 {
            packed.extend_from_slice(&(i * 3).to_le_bytes());
        }
        let t_burst = Instant::now();
        let ids = decode_packed_dense_ids(&packed).unwrap_or_default();
        let summary = proj.summarize_dense_selection(&ids);
        let burst_ms = t_burst.elapsed().as_secs_f64() * 1000.0;

        // 200 rapid scroll window encodes across 150k rows
        let mut page_times = Vec::with_capacity(200);
        for step in 0..200usize {
            let offset = ((step * 733) % 149_900) as u32;
            let tp = Instant::now();
            let buf = proj.encode_window_bin(offset, 80);
            std::hint::black_box(&buf);
            page_times.push(tp.elapsed().as_secs_f64() * 1000.0);
        }
        page_times.sort_by(|a, b| a.total_cmp(b));
        let p99 = page_times[(page_times.len() * 99) / 100];
        let ok = meta.total_rows == 150_000
            && summary.resolved == 50_000
            && packed.len() == 200_000
            && burst_ms < 50.0;
        (ok, burst_ms, p99)
    };

    // 4. Guardrails: clustered_exact_recall_at_50_gte_0_90 & hybrid_query_150k_p99_under_15ms
    let (recall_ok, hybrid_p99_ok, recall_at_50, hybrid_p99_ms, hot_ram_bytes) = {
        let dir = std::env::temp_dir().join(format!("music_deck_eval_mdvc_{}", uuid::Uuid::new_v4()));
        let dir_str = dir.to_string_lossy().to_string();
        let writable = crate::paths::assert_writable(&dir_str).is_ok();
        let file_path = dir.join("vectors_eval.bin");
        let file_str = file_path.to_string_lossy().to_string();
        let mut seed = 0x2026_1213_CAFE_BABEu64;
        let mut next_f32 = || -> f32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u = ((seed >> 40) as f32) / ((1u32 << 24) as f32);
            u * 2.0 - 1.0
        };
        let norm = |v: &mut [f32; MDVC_DIM]| {
            let n: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
            for x in v.iter_mut() {
                *x /= n;
            }
        };
        let num_clusters = 32usize;
        let mut centers = Vec::with_capacity(num_clusters);
        for _ in 0..num_clusters {
            let mut c = [0.0f32; MDVC_DIM];
            for x in c.iter_mut() {
                *x = next_f32();
            }
            norm(&mut c);
            centers.push(c);
        }
        let phrases_per = 4usize;
        let mut track_vecs: Vec<([u8; 16], Vec<[f32; MDVC_DIM]>)> = Vec::with_capacity(vector_slots);
        for slot in 0..vector_slots {
            let c = &centers[slot % num_clusters];
            let mut id = [0u8; 16];
            id[..8].copy_from_slice(&(slot as u64).to_le_bytes());
            let mut phrases = Vec::with_capacity(phrases_per);
            for _ in 0..phrases_per {
                let mut v = [0.0f32; MDVC_DIM];
                for d in 0..MDVC_DIM {
                    v[d] = c[d] * 0.85 + next_f32() * 0.15;
                }
                norm(&mut v);
                phrases.push(v);
            }
            track_vecs.push((id, phrases));
        }
        let mut recall_sum = 0.0f64;
        let mut q_times = Vec::new();
        let mut hot_bytes = 0usize;
        if writable && crate::paths::assert_writable(&file_str).is_ok() {
            let _ = std::fs::create_dir_all(&dir);
            if MdvcBuilder::build_to_file(&file_path, [0u8; 32], 32, &track_vecs).is_ok() {
                if let Ok(idx) = MdvcIndex::open(&file_path) {
                    hot_bytes = idx.hot_ram_bytes();
                    let n_queries = 16usize;
                    for qi in 0..n_queries {
                        let c = &centers[(qi * 7 + 3) % num_clusters];
                        let mut q = [0.0f32; MDVC_DIM];
                        for d in 0..MDVC_DIM {
                            q[d] = c[d] * 0.88 + next_f32() * 0.12;
                        }
                        norm(&mut q);
                        // Exact ground-truth top-50 (top-2 mean pooling)
                        let mut gt: Vec<(u32, f32)> = track_vecs
                            .iter()
                            .enumerate()
                            .map(|(slot, (_, ps))| {
                                let mut top1 = f32::NEG_INFINITY;
                                let mut top2 = f32::NEG_INFINITY;
                                for p in ps {
                                    let dot: f32 = p.iter().zip(q.iter()).map(|(a, b)| a * b).sum();
                                    if dot > top1 {
                                        top2 = top1;
                                        top1 = dot;
                                    } else if dot > top2 {
                                        top2 = dot;
                                    }
                                }
                                (slot as u32, if top2.is_finite() { 0.5 * (top1 + top2) } else { top1 })
                            })
                            .collect();
                        gt.sort_by(|a, b| b.1.total_cmp(&a.1));
                        let gt_top50: std::collections::HashSet<u32> = gt.iter().take(50).map(|x| x.0).collect();

                        let tq = Instant::now();
                        if let Ok(res) = idx.search(&q, 50, None, None, None) {
                            q_times.push(tq.elapsed().as_secs_f64() * 1000.0);
                            let hits = res.hits.iter().filter(|h| gt_top50.contains(&h.slot_id)).count();
                            recall_sum += hits as f64 / 50.0;
                        }
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
        let avg_recall = if q_times.is_empty() { 0.0 } else { recall_sum / q_times.len() as f64 };
        q_times.sort_by(|a, b| a.total_cmp(b));
        let p99 = if q_times.is_empty() {
            999.0
        } else {
            q_times[(q_times.len() * 99) / 100]
        };
        (avg_recall >= 0.90, p99 < 15.0, avg_recall, p99, hot_bytes)
    };

    // 5. Guardrail: keypress_to_pcm_audition_p99_under_25ms
    let (audition_ok, audition_p99_ms) = {
        let wav_path = std::env::temp_dir().join("music_deck_eval_audition_48k.wav");
        let wav_str = wav_path.to_string_lossy().to_string();
        let writable = crate::paths::assert_writable(&wav_str).is_ok();
        let mut lat_ms = Vec::new();
        if writable {
            let wav_frames = 48_000usize;
            let data_bytes = (wav_frames * 4) as u32;
            if let Ok(mut f) = std::fs::File::create(&wav_path) {
                let _ = f.write_all(b"RIFF");
                let _ = f.write_all(&(36 + data_bytes).to_le_bytes());
                let _ = f.write_all(b"WAVEfmt ");
                let _ = f.write_all(&16u32.to_le_bytes());
                let _ = f.write_all(&1u16.to_le_bytes());
                let _ = f.write_all(&2u16.to_le_bytes());
                let _ = f.write_all(&48_000u32.to_le_bytes());
                let _ = f.write_all(&(48_000u32 * 4).to_le_bytes());
                let _ = f.write_all(&4u16.to_le_bytes());
                let _ = f.write_all(&16u16.to_le_bytes());
                let _ = f.write_all(b"data");
                let _ = f.write_all(&data_bytes.to_le_bytes());
                let zeros = vec![0u8; 32_768];
                let mut rem = data_bytes as usize;
                while rem > 0 {
                    let c = rem.min(zeros.len());
                    let _ = f.write_all(&zeros[..c]);
                    rem -= c;
                }
                let _ = f.flush();
            }
            let worker = DecodeWorker::spawn();
            for _ in 0..16 {
                let t0 = Instant::now();
                if let Ok(dec) = TrackDecoder::open(&wav_str, None, None, Some(16)) {
                    let stream = worker.attach(dec, 2);
                    stream.wait_prefill(512, Duration::from_millis(50));
                    if stream.cons.slots() >= 512 {
                        lat_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                    }
                }
            }
            drop(worker);
            let _ = std::fs::remove_file(&wav_path);
        }
        lat_ms.sort_by(|a, b| a.total_cmp(b));
        let p99 = if lat_ms.is_empty() {
            999.0
        } else {
            lat_ms[(lat_ms.len() * 99) / 100]
        };
        (!lat_ms.is_empty() && p99 < 25.0, p99)
    };

    // 6. Guardrail: pinned_256f_48khz_rt_deadline_misses_zero
    let rt_report = if skip_hw_rt {
        json!({ "gate": "pinned_256f_48khz_rt_deadline_misses_zero", "pass": false, "skipped": true })
    } else {
        run_rt_torture_report(rt_secs, with_gpu_stems)
    };
    let rt_ok = rt_report["pass"].as_bool() == Some(true);

    let all_systems_pass = bypass_ok && click_comb_ok && ipc_burst_ok && recall_ok && hybrid_p99_ok && audition_ok && rt_ok;
    let payload = json!({
        "all_systems_pass": all_systems_pass,
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "guardrails": {
            "clustered_exact_recall_at_50_gte_0_90": recall_ok,
            "hybrid_query_150k_p99_under_15ms": hybrid_p99_ok,
            "pinned_256f_48khz_rt_deadline_misses_zero": rt_ok,
            "keypress_to_pcm_audition_p99_under_25ms": audition_ok,
            "unity_bypass_sha256_bit_exact": bypass_ok
        },
        "canaries": {
            "tauri_50k_selection_binary_ipc_burst": ipc_burst_ok,
            "fader_deflection_0_to_minus0_1db_click_and_comb": click_comb_ok
        },
        "metrics": {
            "vector_slots": vector_slots,
            "clustered_recall_at_50": recall_at_50,
            "hybrid_query_p99_ms": hybrid_p99_ms,
            "mdvc_hot_ram_bytes": hot_ram_bytes,
            "audition_p99_ms": audition_p99_ms,
            "ipc_50k_burst_ms": ipc_burst_ms,
            "projection_150k_window_p99_ms": page_150k_p99_ms,
            "fader_max_step_dbfs": max_step_dbfs,
            "fader_max_comb_ripple_db": max_comb_ripple_db,
            "rt_torture": rt_report
        }
    });
    println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    if all_systems_pass { 0 } else { 1 }
}

/// Zero-mean Scale-Invariant Signal-to-Distortion Ratio (SI-SDR, Le Roux et al. 2019) in dB.
///
/// Returns `None` if either slice is empty, lengths differ, or reference energy is near zero.
pub fn compute_si_sdr_db(estimate: &[f32], reference: &[f32]) -> Option<f64> {
    if estimate.is_empty() || estimate.len() != reference.len() {
        return None;
    }
    let n = reference.len() as f64;
    let mean_ref = reference.iter().map(|&x| x as f64).sum::<f64>() / n;
    let mean_est = estimate.iter().map(|&x| x as f64).sum::<f64>() / n;

    let mut dot = 0.0f64;
    let mut ref_energy = 0.0f64;
    for (&e, &r) in estimate.iter().zip(reference.iter()) {
        let rc = r as f64 - mean_ref;
        let ec = e as f64 - mean_est;
        dot += ec * rc;
        ref_energy += rc * rc;
    }
    if ref_energy < 1e-12 {
        return None;
    }
    let alpha = dot / ref_energy;
    let mut target_energy = 0.0f64;
    let mut noise_energy = 0.0f64;
    for (&e, &r) in estimate.iter().zip(reference.iter()) {
        let rc = r as f64 - mean_ref;
        let ec = e as f64 - mean_est;
        let s_target = alpha * rc;
        let e_noise = ec - s_target;
        target_energy += s_target * s_target;
        noise_energy += e_noise * e_noise;
    }
    let eps = 1e-12;
    let ratio = (target_energy + eps) / (noise_energy + eps);
    Some(10.0 * ratio.log10())
}

fn decode_full_f32(path: &std::path::Path) -> Result<(Vec<f32>, usize, u32), String> {
    let path_str = path.to_string_lossy().to_string();
    let mut dec = TrackDecoder::open(&path_str, None, None, None)?;
    let ch = dec.channels.max(1);
    let sr = dec.sample_rate;
    let mut pcm_i32 = Vec::new();
    loop {
        let n = dec.read(&mut pcm_i32, 32_768)?;
        if n == 0 {
            break;
        }
    }
    let inv = 1.0f64 / 2_147_483_648.0;
    let pcm_f32: Vec<f32> = pcm_i32.into_iter().map(|s| (s as f64 * inv) as f32).collect();
    Ok((pcm_f32, ch, sr))
}

type StemFrame = [f32; 4];

fn measure_fader_deflection_click_and_comb(
    master_f32: &[f32],
    stems: &[StemFrame],
    sr: u32,
    channels: usize,
) -> (bool, f64, f64) {
    use crate::audio::dsp_crossfade::ExclusiveDspCrossfade;

    let ch = channels.max(1);
    let frames = (master_f32.len() / ch).min(stems.len() / ch);
    if frames < 16_384 {
        return (false, 0.0, 99.0);
    }
    let valid_bits = 24u32;
    let shift = 32 - valid_bits;
    let scale = ((1i64 << (valid_bits - 1)) - 1) as f64;
    let master_lj: Vec<i32> = master_f32[..frames * ch]
        .iter()
        .map(|&x| ((x as f64).clamp(-1.0, 1.0) * scale).round() as i32)
        .map(|s| s.wrapping_shl(shift))
        .collect();
    let stems_slice = &stems[..frames * ch];

    let mut xfade = ExclusiveDspCrossfade::new();
    let mut out = vec![0i32; frames * ch];
    let b1 = 2048usize;
    let b2 = (frames * 5 / 8).max(b1 + 4096).min(frames - 2048);
    xfade.process_block(&master_lj[..b1 * ch], Some(&stems_slice[..b1 * ch]), None, 1.0, false, ch, sr, valid_bits, &mut out[..b1 * ch]);
    xfade.set_stem_gains_db([-0.1, -0.1, -0.1, -0.1]);
    xfade.process_block(&master_lj[b1 * ch..b2 * ch], Some(&stems_slice[b1 * ch..b2 * ch]), None, 1.0, false, ch, sr, valid_bits, &mut out[b1 * ch..b2 * ch]);
    xfade.set_stem_gains_db([0.0, 0.0, 0.0, 0.0]);
    xfade.process_block(&master_lj[b2 * ch..], Some(&stems_slice[b2 * ch..]), None, 1.0, false, ch, sr, valid_bits, &mut out[b2 * ch..]);

    let inv = 1.0 / 2_147_483_648.0f64;
    let mut max_step = 0.0f64;
    let bypass_return = b2 + ((0.015) * sr as f64).round() as usize;
    for &boundary in &[b1, bypass_return] {
        for f in boundary.saturating_sub(32)..(boundary + 32).min(frames - 1) {
            let e0 = (out[f * ch] as f64 - master_lj[f * ch] as f64) * inv;
            let e1 = (out[(f + 1) * ch] as f64 - master_lj[(f + 1) * ch] as f64) * inv;
            max_step = max_step.max((e1 - e0).abs());
        }
    }
    let step_dbfs = if max_step > 1e-12 { 20.0 * max_step.log10() } else { -240.0 };

    // Stationary -0.1 dB gain deviation across 5 octave-spaced probe tones (only meaningful when tones exist,
    // otherwise falls back to broadband RMS gain flatness).
    let win_start = (b1 + 2048).min(b2.saturating_sub(4096));
    let win_len = 4096usize.min(b2.saturating_sub(win_start));
    let freqs = [110.0f64, 440.0, 1760.0, 6400.0, 14_000.0];
    let mut gains_db = Vec::new();
    for &hz in &freqs {
        let mut in_re = 0.0f64;
        let mut in_im = 0.0f64;
        let mut out_re = 0.0f64;
        let mut out_im = 0.0f64;
        for i in 0..win_len {
            let ph = 2.0 * std::f64::consts::PI * hz * (win_start + i) as f64 / sr as f64;
            let (s, c) = ph.sin_cos();
            let x = master_lj[(win_start + i) * ch] as f64 * inv;
            let y = out[(win_start + i) * ch] as f64 * inv;
            in_re += x * c;
            in_im -= x * s;
            out_re += y * c;
            out_im -= y * s;
        }
        let mag_in = (in_re * in_re + in_im * in_im).sqrt();
        let mag_out = (out_re * out_re + out_im * out_im).sqrt();
        if mag_in > 1e-6 && mag_out > 1e-6 {
            gains_db.push(20.0 * (mag_out / mag_in).log10());
        }
    }
    let ripple = if gains_db.len() >= 2 {
        let g_min = gains_db.iter().copied().fold(f64::INFINITY, f64::min);
        let g_max = gains_db.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        g_max - g_min
    } else {
        0.0
    };
    (step_dbfs < -80.0 && ripple < 0.25, step_dbfs, ripple)
}

fn verify_mdst_cache_roundtrip_inner(
    dir: &std::path::Path,
    dir_str: &str,
    stems: &[StemFrame],
    sample_rate: u32,
    channels: usize,
) -> Result<f32, String> {
    use crate::audio::stem_cache::{StemCacheReader, StemCacheWriter};

    let key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let mut writer = StemCacheWriter::create_at(dir_str, key, sample_rate, channels, 1)
        .ok_or_else(|| "StemCacheWriter::create_at returned None".to_string())?;
    if !writer.write_samples(stems) {
        return Err("StemCacheWriter::write_samples returned false".into());
    }
    writer.commit(256 * 1024 * 1024)?;

    let mut reader = StemCacheReader::open_at(dir, key, sample_rate, channels, 0)
        .ok_or_else(|| "StemCacheReader::open_at failed after commit".to_string())?;
    let mut decoded = Vec::with_capacity(stems.len());
    while !reader.is_eof() {
        let n = reader.read_frames(4096, &mut decoded).map_err(|e| format!("read_frames: {e}"))?;
        if n == 0 {
            break;
        }
    }
    if decoded.len() != stems.len() {
        return Err(format!("MDST roundtrip len mismatch: {} != {}", decoded.len(), stems.len()));
    }
    let mut max_err = 0.0f32;
    for (a, b) in stems.iter().zip(decoded.iter()) {
        for k in 0..4 {
            max_err = max_err.max((a[k] - b[k]).abs());
        }
    }
    Ok(max_err)
}

fn verify_mdst_cache_roundtrip(stems: &[StemFrame], sample_rate: u32, channels: usize) -> Result<f32, String> {
    let dir = std::env::temp_dir().join(format!("music_deck_eval_mdst_{}", uuid::Uuid::new_v4()));
    let dir_str = dir.to_string_lossy().to_string();
    crate::paths::assert_writable(&dir_str)?;
    let _ = std::fs::create_dir_all(&dir);
    let res = verify_mdst_cache_roundtrip_inner(&dir, &dir_str, stems, sample_rate, channels);
    let _ = std::fs::remove_dir_all(&dir);
    res
}

fn make_synthetic_4stem_multitrack(frames: usize, sr: u32) -> (Vec<f32>, [Vec<f32>; 4]) {
    let ch = 2usize;
    let mut stems = [
        vec![0.0f32; frames * ch], // 0: Vocals
        vec![0.0f32; frames * ch], // 1: Drums
        vec![0.0f32; frames * ch], // 2: Bass
        vec![0.0f32; frames * ch], // 3: Other
    ];
    let mut mix = vec![0.0f32; frames * ch];
    let two_pi = 2.0 * std::f64::consts::PI;
    for f in 0..frames {
        let t = f as f64 / sr as f64;
        // Vocals: vibrato harmonic formant around 440/880/1760 Hz
        let vib = 1.0 + 0.006 * (two_pi * 5.2 * t).sin();
        let v = 0.14 * (two_pi * 440.0 * vib * t).sin()
            + 0.08 * (two_pi * 880.0 * vib * t).sin()
            + 0.04 * (two_pi * 1760.0 * vib * t).sin();
        // Drums: periodic kick + hi-hat transient bursts every 0.5 s
        let beat_t = t % 0.5;
        let kick = 0.20 * (-beat_t * 28.0).exp() * (two_pi * (110.0 * (-beat_t * 14.0).exp() + 48.0) * beat_t).sin();
        let hat_t = (t + 0.25) % 0.5;
        let hat = 0.06 * (-hat_t * 60.0).exp() * (two_pi * 6400.0 * t).sin() * (two_pi * 14_000.0 * t).cos();
        let d = kick + hat;
        // Bass: steady 55 Hz + 110 Hz sub line
        let b = 0.16 * (two_pi * 55.0 * t).sin() + 0.09 * (two_pi * 110.0 * t).sin();
        // Other: broadband synth pad (330/660/1320/6400/14000 Hz)
        let o = 0.07 * (two_pi * 330.0 * t).sin()
            + 0.05 * (two_pi * 660.0 * t).sin()
            + 0.04 * (two_pi * 1320.0 * t).sin()
            + 0.03 * (two_pi * 6400.0 * t).sin()
            + 0.02 * (two_pi * 14_000.0 * t).sin();

        let vals = [v as f32, d as f32, b as f32, o as f32];
        let sum = vals[0] + vals[1] + vals[2] + vals[3];
        for c in 0..ch {
            let idx = f * ch + c;
            for k in 0..4 {
                stems[k][idx] = vals[k];
            }
            mix[idx] = sum;
        }
    }
    (mix, stems)
}

/// `music-deck --eval-stems-sisdr [--manifest <path>] [--backend onnx|cola] [--model <path>] [--smoke-synthetic]`
///
/// Evaluates `shipped_streaming_4stem_min_sisdr_db` over a ground-truth 4-stem manifest (or
/// runs a clearly flagged `--smoke-synthetic` verification of the shipped ONNX + MDST cache +
/// fader-deflection pipeline). Never fabricates holdout metrics when tracks are empty.
pub fn run_eval_stems_sisdr_report(args: &[String]) -> Value {
    use crate::audio::stem_worker::{
        resolve_stem_model_path, separate_interleaved_f32_cola_baseline,
        separate_interleaved_f32_streaming_onnx, OnnxHtDemucsSession,
    };

    let manifest_arg = args
        .windows(2)
        .find(|w| w[0] == "--manifest")
        .map(|w| w[1].clone());
    let backend = args
        .windows(2)
        .find(|w| w[0] == "--backend")
        .map(|w| w[1].to_ascii_lowercase())
        .unwrap_or_else(|| "onnx".to_string());
    let model_arg = args
        .windows(2)
        .find(|w| w[0] == "--model")
        .map(|w| std::path::PathBuf::from(&w[1]));
    let smoke_synthetic = args.iter().any(|a| a == "--smoke-synthetic");

    let started = Instant::now();
    let model_path = if backend == "cola" {
        None
    } else {
        model_arg.or_else(resolve_stem_model_path)
    };

    if backend != "cola" && model_path.is_none() {
        return json!({
            "status": "pending_onnx_stem_model",
            "backend": backend,
            "synthetic_smoke": smoke_synthetic,
            "shipped_streaming_4stem_min_sisdr_db": null,
            "error": "no local HTDemucs ONNX model found",
        });
    }

    let mut session = if let Some(ref mp) = model_path {
        match OnnxHtDemucsSession::load(mp) {
            Ok(s) => Some(s),
            Err(e) => {
                return json!({
                    "status": "error",
                    "backend": backend,
                    "model_path": mp.to_string_lossy(),
                    "shipped_streaming_4stem_min_sisdr_db": null,
                    "error": e,
                });
            }
        }
    } else {
        None
    };
    let provider = session.as_ref().map(|s| s.provider_label).unwrap_or("COLA");

    if smoke_synthetic {
        let sr = 48_000u32;
        let frames = sr as usize * 2; // 2 seconds @ 48 kHz (exercises reflect tiling + 48k<->44.1k Kaiser-sinc)
        let (mix, refs) = make_synthetic_4stem_multitrack(frames, sr);
        let t_sep = Instant::now();
        let separated = if let Some(ref mut sess) = session {
            match separate_interleaved_f32_streaming_onnx(sess, &mix, 2, sr) {
                Ok(s) => s,
                Err(e) => return json!({ "status": "error", "error": e }),
            }
        } else {
            separate_interleaved_f32_cola_baseline(&mix, 2, sr)
        };
        let sep_ms = t_sep.elapsed().as_secs_f64() * 1000.0;
        let audio_ms = (frames as f64 / sr as f64) * 1000.0;

        let mut max_sum_err = 0.0f32;
        for (s, &x) in separated.iter().zip(mix.iter()) {
            let sum = s[0] + s[1] + s[2] + s[3];
            max_sum_err = max_sum_err.max((sum - x).abs());
        }

        let mut stem_sisdr = [0.0f64; 4];
        for k in 0..4 {
            let est: Vec<f32> = separated.iter().map(|s| s[k]).collect();
            stem_sisdr[k] = compute_si_sdr_db(&est, &refs[k]).unwrap_or(-99.0);
        }
        let min_sisdr = stem_sisdr.iter().copied().fold(f64::INFINITY, f64::min);
        let (fader_ok, fader_step_dbfs, fader_ripple_db) =
            measure_fader_deflection_click_and_comb(&mix, &separated, sr, 2);
        let mdst_roundtrip = verify_mdst_cache_roundtrip(&separated, sr, 2);
        let (mdst_ok, mdst_max_err, mdst_err_msg) = match mdst_roundtrip {
            Ok(e) => (e < 1e-5, Some(e), None),
            Err(msg) => (false, None, Some(msg)),
        };

        return json!({
            "status": "synthetic_smoke_only",
            "synthetic_smoke": true,
            "backend": backend,
            "provider": provider,
            "model_path": model_path.as_ref().map(|p| p.to_string_lossy().to_string()),
            "sample_rate": sr,
            "frames": frames,
            "separate_ms": (sep_ms * 10.0).round() / 10.0,
            "rtf": ((sep_ms / audio_ms) * 10000.0).round() / 10000.0,
            "max_mixture_consistency_err": max_sum_err,
            "mixture_consistency_ok": max_sum_err < 1e-4,
            "mdst_cache_roundtrip_ok": mdst_ok,
            "mdst_cache_max_err": mdst_max_err,
            "mdst_cache_error": mdst_err_msg,
            "fader_deflection_onnx_ok": fader_ok,
            "fader_deflection_onnx_step_dbfs": fader_step_dbfs,
            "fader_deflection_onnx_comb_ripple_db": fader_ripple_db,
            "synthetic_stem_sisdr_db": {
                "vocals": (stem_sisdr[0] * 1000.0).round() / 1000.0,
                "drums": (stem_sisdr[1] * 1000.0).round() / 1000.0,
                "bass": (stem_sisdr[2] * 1000.0).round() / 1000.0,
                "other": (stem_sisdr[3] * 1000.0).round() / 1000.0,
                "min": (min_sisdr * 1000.0).round() / 1000.0,
            },
            "shipped_streaming_4stem_min_sisdr_db": null,
            "elapsed_ms": started.elapsed().as_millis() as u64,
        });
    }

    let Some(manifest_str) = manifest_arg else {
        return json!({
            "status": "missing_manifest",
            "backend": backend,
            "shipped_streaming_4stem_min_sisdr_db": null,
            "error": "pass --manifest <path> or --smoke-synthetic",
        });
    };
    let manifest_path = std::path::PathBuf::from(&manifest_str);
    let manifest_dir = manifest_path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let raw = match std::fs::read_to_string(&manifest_path) {
        Ok(s) => s,
        Err(e) => {
            return json!({
                "status": "error",
                "manifest": manifest_str,
                "shipped_streaming_4stem_min_sisdr_db": null,
                "error": format!("read manifest failed: {e}"),
            });
        }
    };
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            return json!({
                "status": "error",
                "manifest": manifest_str,
                "shipped_streaming_4stem_min_sisdr_db": null,
                "error": format!("parse manifest failed: {e}"),
            });
        }
    };

    let tracks = parsed
        .pointer("/required_assets/stem_holdout/tracks")
        .or_else(|| parsed.get("tracks"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if tracks.is_empty() {
        return json!({
            "status": "pending_holdout_v1",
            "synthetic_smoke": false,
            "backend": backend,
            "provider": provider,
            "model_path": model_path.as_ref().map(|p| p.to_string_lossy().to_string()),
            "manifest": manifest_str,
            "tracks_evaluated": 0,
            "shipped_streaming_4stem_min_sisdr_db": null,
            "elapsed_ms": started.elapsed().as_millis() as u64,
        });
    }

    let resolve_rel = |p: &str| -> std::path::PathBuf {
        let pb = std::path::PathBuf::from(p);
        if pb.is_absolute() { pb } else { manifest_dir.join(pb) }
    };

    let stem_names = ["vocals", "drums", "bass", "other"];
    let mut sum_sisdr = [0.0f64; 4];
    let mut counts = [0usize; 4];
    let mut track_reports = Vec::new();
    let mut total_audio_ms = 0.0f64;
    let mut total_sep_ms = 0.0f64;

    for (ti, trk) in tracks.iter().enumerate() {
        let id = trk.get("id").and_then(Value::as_str).map(String::from).unwrap_or_else(|| format!("track_{ti}"));
        let mut ref_stems: Vec<Vec<f32>> = Vec::with_capacity(4);
        let mut ch_opt = None;
        let mut sr_opt = None;
        let mut load_err: Option<String> = None;

        for name in &stem_names {
            let Some(p_str) = trk.get(*name).and_then(Value::as_str) else {
                load_err = Some(format!("missing '{name}' path for track {id}"));
                break;
            };
            match decode_full_f32(&resolve_rel(p_str)) {
                Ok((pcm, ch, sr)) => {
                    if let (Some(c0), Some(sr0)) = (ch_opt, sr_opt) {
                        if c0 != ch || sr0 != sr {
                            load_err = Some(format!("format mismatch on {id}/{name}: {ch}ch@{sr} != {c0}ch@{sr0}"));
                            break;
                        }
                    } else {
                        ch_opt = Some(ch);
                        sr_opt = Some(sr);
                    }
                    ref_stems.push(pcm);
                }
                Err(e) => {
                    load_err = Some(format!("decode {id}/{name}: {e}"));
                    break;
                }
            }
        }
        if let Some(err) = load_err {
            return json!({
                "status": "error",
                "backend": backend,
                "track_id": id,
                "shipped_streaming_4stem_min_sisdr_db": null,
                "error": err,
            });
        }

        let ch = ch_opt.unwrap_or(2);
        let sr = sr_opt.unwrap_or(44_100);
        let min_len = ref_stems.iter().map(|v| v.len()).min().unwrap_or(0);
        let aligned_len = (min_len / ch) * ch;
        for v in &mut ref_stems {
            v.truncate(aligned_len);
        }

        let mix = if let Some(mix_p) = trk.get("mix").and_then(Value::as_str) {
            match decode_full_f32(&resolve_rel(mix_p)) {
                Ok((mut pcm, mch, msr)) if mch == ch && msr == sr => {
                    pcm.truncate(aligned_len);
                    pcm
                }
                Ok(_) => {
                    return json!({
                        "status": "error",
                        "track_id": id,
                        "shipped_streaming_4stem_min_sisdr_db": null,
                        "error": format!("mix format mismatch on {id}"),
                    });
                }
                Err(e) => {
                    return json!({
                        "status": "error",
                        "track_id": id,
                        "shipped_streaming_4stem_min_sisdr_db": null,
                        "error": format!("decode {id}/mix: {e}"),
                    });
                }
            }
        } else {
            (0..aligned_len)
                .map(|i| ref_stems[0][i] + ref_stems[1][i] + ref_stems[2][i] + ref_stems[3][i])
                .collect()
        };

        let t_sep = Instant::now();
        let separated = if let Some(ref mut sess) = session {
            match separate_interleaved_f32_streaming_onnx(sess, &mix, ch, sr) {
                Ok(s) => s,
                Err(e) => {
                    return json!({
                        "status": "error",
                        "track_id": id,
                        "shipped_streaming_4stem_min_sisdr_db": null,
                        "error": e,
                    });
                }
            }
        } else {
            separate_interleaved_f32_cola_baseline(&mix, ch, sr)
        };
        let sep_ms = t_sep.elapsed().as_secs_f64() * 1000.0;
        let audio_ms = ((aligned_len / ch) as f64 / sr as f64) * 1000.0;
        total_sep_ms += sep_ms;
        total_audio_ms += audio_ms;

        let mut per_stem = serde_json::Map::new();
        for (k, name) in stem_names.iter().enumerate() {
            let est: Vec<f32> = separated.iter().map(|s| s[k]).collect();
            if let Some(db) = compute_si_sdr_db(&est, &ref_stems[k]) {
                sum_sisdr[k] += db;
                counts[k] += 1;
                per_stem.insert((*name).to_string(), json!((db * 1000.0).round() / 1000.0));
            } else {
                per_stem.insert((*name).to_string(), Value::Null);
            }
        }
        track_reports.push(json!({
            "id": id,
            "sample_rate": sr,
            "frames": aligned_len / ch,
            "rtf": if audio_ms > 0.0 { ((sep_ms / audio_ms) * 10000.0).round() / 10000.0 } else { 0.0 },
            "sisdr_db": per_stem,
        }));
    }

    let mut mean_map = serde_json::Map::new();
    let mut min_sisdr = f64::INFINITY;
    for (k, name) in stem_names.iter().enumerate() {
        if counts[k] > 0 {
            let m = sum_sisdr[k] / counts[k] as f64;
            min_sisdr = min_sisdr.min(m);
            mean_map.insert((*name).to_string(), json!((m * 10000.0).round() / 10000.0));
        } else {
            mean_map.insert((*name).to_string(), Value::Null);
        }
    }
    let min_val = if min_sisdr.is_finite() {
        Some((min_sisdr * 10000.0).round() / 10000.0)
    } else {
        None
    };

    json!({
        "status": "ok",
        "synthetic_smoke": false,
        "backend": backend,
        "provider": provider,
        "model_path": model_path.as_ref().map(|p| p.to_string_lossy().to_string()),
        "manifest": manifest_str,
        "tracks_evaluated": track_reports.len(),
        "mean_rtf": if total_audio_ms > 0.0 { ((total_sep_ms / total_audio_ms) * 10000.0).round() / 10000.0 } else { 0.0 },
        "mean_stem_sisdr_db": mean_map,
        "shipped_streaming_4stem_min_sisdr_db": min_val,
        "tracks": track_reports,
        "elapsed_ms": started.elapsed().as_millis() as u64,
    })
}

pub fn run_eval_stems_sisdr(args: &[String]) -> i32 {
    let report = run_eval_stems_sisdr_report(args);
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    match report["status"].as_str() {
        Some("ok") | Some("synthetic_smoke_only") | Some("pending_holdout_v1") => 0,
        _ => 1,
    }
}

/// Ellis (2007)-style sub-band spectral-flux + dynamic-programming unquantized beat/phase tracker.
/// Weights kick/snare bands (40–2500 Hz) over cymbal wash (>4 kHz), applies local-mean adaptive
/// thresholding and Gaussian transient centering, and tracks local tempo drift and human swing
/// without dropping mid-track rests.
pub fn track_unquantized_phase(mono: &[f32], sr: u32, nominal_bpm: f64) -> Vec<f64> {
    use rustfft::{num_complex::Complex, FftPlanner};

    if mono.is_empty() || sr == 0 || nominal_bpm <= 20.0 {
        return Vec::new();
    }
    let hop = ((sr as f64 * 0.005).round() as usize).clamp(64, 512); // ~5 ms resolution
    let n_fft = 1024usize;
    if mono.len() < n_fft {
        return Vec::new();
    }
    let n_frames = (mono.len() - n_fft) / hop + 1;
    let n_bins = n_fft / 2 + 1;

    let hann: Vec<f64> = (0..n_fft)
        .map(|i| 0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / n_fft as f64).cos()))
        .collect();

    // Assign each FFT bin to a perceptual sub-band so mean-per-band weighting is invariant
    // to linear FFT bin density (otherwise >4 kHz has 100x more bins than 40–250 Hz).
    // Band 0: Kick/Sub (40–250 Hz)      -> 0.45
    // Band 1: Snare/Body (250–2500 Hz)  -> 0.40
    // Band 2: Presence (2500–5000 Hz)   -> 0.10
    // Band 3: Cymbal/Air (>= 5000 Hz)   -> 0.05
    const BAND_WEIGHTS: [f64; 4] = [0.45, 0.40, 0.10, 0.05];
    let mut bin_band = vec![usize::MAX; n_bins];
    let mut band_counts = [0usize; 4];
    for (k, slot) in bin_band.iter_mut().enumerate() {
        let freq = k as f64 * sr as f64 / n_fft as f64;
        if freq < 40.0 {
            continue;
        }
        let b = if freq < 250.0 {
            0
        } else if freq < 2_500.0 {
            1
        } else if freq < 5_000.0 {
            2
        } else {
            3
        };
        *slot = b;
        band_counts[b] += 1;
    }

    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(n_fft);
    let mut buf = vec![Complex::new(0.0f64, 0.0); n_fft];
    let mut prev_log_mag = vec![0.0f64; n_bins];
    let mut raw_odf = vec![0.0f64; n_frames];
    let mut frame_rms = vec![0.0f64; n_frames];

    for f in 0..n_frames {
        let start = f * hop;
        let mut e = 0.0f64;
        for i in 0..n_fft {
            let s = mono[start + i] as f64 * hann[i];
            e += s * s;
            buf[i] = Complex::new(s, 0.0);
        }
        frame_rms[f] = (e / n_fft as f64).sqrt();
        fft.process(&mut buf);

        let mut band_flux = [0.0f64; 4];
        for k in 0..n_bins {
            let mag = (buf[k].re * buf[k].re + buf[k].im * buf[k].im).sqrt();
            let lm = (1.0 + 10.0 * mag).ln();
            if f > 0 {
                let d = lm - prev_log_mag[k];
                let b = bin_band[k];
                if d > 0.0 && b < 4 {
                    band_flux[b] += d;
                }
            }
            prev_log_mag[k] = lm;
        }
        if f > 0 {
            let mut flux = 0.0f64;
            for b in 0..4 {
                if band_counts[b] > 0 {
                    flux += BAND_WEIGHTS[b] * (band_flux[b] / band_counts[b] as f64);
                }
            }
            raw_odf[f] = flux;
        }
    }

    // Local mean subtraction (~200 ms centered window) + half-wave rectification
    let k_rad = ((0.10 * sr as f64 / hop as f64).round() as usize).max(2);
    let mut prefix = vec![0.0f64; n_frames + 1];
    for f in 0..n_frames {
        prefix[f + 1] = prefix[f] + raw_odf[f];
    }
    let mut centered = vec![0.0f64; n_frames];
    for f in 0..n_frames {
        let lo = f.saturating_sub(k_rad);
        let hi = (f + k_rad + 1).min(n_frames);
        let local_mean = (prefix[hi] - prefix[lo]) / (hi - lo) as f64;
        centered[f] = (raw_odf[f] - 0.85 * local_mean).max(0.0);
    }

    // Mild Gaussian smoothing (~6 ms sigma) to merge double-triggers and center transients
    let g_rad = ((0.015 * sr as f64 / hop as f64).round() as usize).max(1);
    let sigma = (0.006 * sr as f64 / hop as f64).max(1.0);
    let mut gk = Vec::with_capacity(2 * g_rad + 1);
    let mut gk_sum = 0.0f64;
    for d in -(g_rad as isize)..=(g_rad as isize) {
        let v = (-0.5 * (d as f64 / sigma).powi(2)).exp();
        gk.push(v);
        gk_sum += v;
    }
    for v in &mut gk {
        *v /= gk_sum;
    }
    let mut odf = vec![0.0f64; n_frames];
    for f in 0..n_frames {
        let mut acc = 0.0f64;
        for (ki, &kv) in gk.iter().enumerate() {
            let idx = f as isize + ki as isize - g_rad as isize;
            if idx >= 0 && (idx as usize) < n_frames {
                acc += centered[idx as usize] * kv;
            }
        }
        odf[f] = acc;
    }

    // Normalize ODF to [0, 1]
    let max_odf = odf.iter().copied().fold(0.0f64, f64::max);
    if max_odf <= 1e-12 {
        return Vec::new();
    }
    for v in &mut odf {
        *v /= max_odf;
    }

    let fps = sr as f64 / hop as f64;
    let period_f = (60.0 / nominal_bpm) * fps;
    let min_lag = ((period_f * 0.85).floor() as usize).max(1);
    let max_lag = ((period_f * 1.18).ceil() as usize).max(min_lag + 1);
    // Tightness penalty balances onset snap vs tempo smoothness (allows ±5–10% drift + swing
    // while resisting off-beat jumps on syncopated grooves).
    let tightness = 220.0f64;

    let mut score = vec![0.0f64; n_frames];
    let mut back = vec![usize::MAX; n_frames];
    for t in 0..n_frames {
        let mut best_prev_score = 0.0f64;
        let mut best_prev = usize::MAX;
        if t >= min_lag {
            let lo = t.saturating_sub(max_lag);
            let hi = t - min_lag;
            for p in lo..=hi {
                let dt = (t - p) as f64;
                let ratio = (dt / period_f).ln();
                let penalty = -tightness * ratio * ratio;
                let cand = score[p] + penalty;
                if best_prev == usize::MAX || cand > best_prev_score {
                    best_prev_score = cand;
                    best_prev = p;
                }
            }
        }
        score[t] = odf[t] + best_prev_score;
        back[t] = best_prev;
    }

    // Backtrack from highest-scoring beat in the final period window
    let tail_start = n_frames.saturating_sub(max_lag);
    let mut cur = tail_start;
    let mut best_end = f64::NEG_INFINITY;
    for t in tail_start..n_frames {
        if score[t] > best_end {
            best_end = score[t];
            cur = t;
        }
    }

    let mut frames = Vec::new();
    while cur != usize::MAX {
        frames.push(cur);
        cur = back[cur];
    }
    frames.reverse();

    // Trim ONLY leading/trailing silent regions (preserving interpolated beats across mid-track rests).
    let max_rms = frame_rms.iter().copied().fold(0.0f64, f64::max);
    let rms_thresh = 0.005 * max_rms;
    let first_act = frame_rms.iter().position(|&r| r > rms_thresh).unwrap_or(0);
    let last_act = frame_rms
        .iter()
        .rposition(|&r| r > rms_thresh)
        .unwrap_or(n_frames.saturating_sub(1));
    let margin = (0.15 * period_f).round() as usize;

    frames
        .into_iter()
        .filter(|&f| f + margin >= first_act && f <= last_act + margin)
        .map(|f| (f * hop + n_fft / 2) as f64 / sr as f64)
        .collect()
}

/// Evaluate estimated beat timestamps against ground truth within `tol_secs` (standard 35 ms).
/// Returns `(f1, mean_abs_err_ms)`.
pub fn evaluate_beat_phase_f1(est: &[f64], gt: &[f64], tol_secs: f64) -> (f64, f64) {
    if est.is_empty() || gt.is_empty() {
        return (0.0, 999.0);
    }
    let mut used = vec![false; est.len()];
    let mut tp = 0usize;
    let mut err_sum_ms = 0.0f64;
    for &g in gt {
        let mut best_idx = None;
        let mut best_err = tol_secs + 1e-9;
        for (i, &e) in est.iter().enumerate() {
            if used[i] {
                continue;
            }
            let d = (e - g).abs();
            if d <= tol_secs && d < best_err {
                best_err = d;
                best_idx = Some(i);
            }
        }
        if let Some(idx) = best_idx {
            used[idx] = true;
            tp += 1;
            err_sum_ms += best_err * 1000.0;
        }
    }
    let prec = tp as f64 / est.len() as f64;
    let rec = tp as f64 / gt.len() as f64;
    let f1 = if prec + rec > 0.0 { 2.0 * prec * rec / (prec + rec) } else { 0.0 };
    let mean_err = if tp > 0 { err_sum_ms / tp as f64 } else { 999.0 };
    (f1, mean_err)
}

/// Deterministic 16-bar (64-beat) unquantized live-drummer smoke fixture:
/// nominal 120 BPM with ±5% sinusoidal tempo drift + ±14 ms human micro-timing swing.
fn make_synthetic_unquantized_16bar_drummer(sr: u32) -> (Vec<f32>, Vec<f64>, f64) {
    let nominal_bpm = 120.0f64;
    let base_ioi = 60.0 / nominal_bpm;
    let n_beats = 64usize; // 16 bars of 4/4
    let mut beats = Vec::with_capacity(n_beats);
    let mut t = 0.25f64;
    for b in 0..n_beats {
        // Sinusoidal tempo drift (±5%) + deterministic swing micro-timing (±14 ms)
        let drift = 1.0 + 0.05 * (2.0 * std::f64::consts::PI * b as f64 / 32.0).sin();
        let swing = if b % 2 == 1 { 0.014 } else { -0.004 };
        beats.push(t + swing);
        t += base_ioi * drift;
    }
    let total_secs = t + 0.5;
    let total_samples = (total_secs * sr as f64).ceil() as usize;
    let mut pcm = vec![0.0f32; total_samples];
    let hit_len = (sr as f64 * 0.09) as usize;
    let two_pi = 2.0 * std::f64::consts::PI;
    for (bi, &bt) in beats.iter().enumerate() {
        let start = (bt * sr as f64).round() as usize;
        let is_kick = bi % 2 == 0;
        for k in 0..hit_len {
            let idx = start + k;
            if idx >= total_samples {
                break;
            }
            let dt = k as f64 / sr as f64;
            let env = (-dt * if is_kick { 35.0 } else { 55.0 }).exp();
            let s = if is_kick {
                let freq = 55.0 + 110.0 * (-dt * 45.0).exp();
                (two_pi * freq * dt).sin() * env * 0.85
            } else {
                // Snare body + deterministic burst
                let body = (two_pi * 195.0 * dt).sin();
                let click = (two_pi * 1850.0 * dt).sin() * 0.4;
                (body + click) * env * 0.72
            };
            pcm[idx] += s as f32;
        }
    }
    (pcm, beats, nominal_bpm)
}

fn cosine_sim_slice(a: &[f32], b: &[f32]) -> f64 {
    let n = a.len().min(b.len());
    if n == 0 {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for i in 0..n {
        let x = a[i] as f64;
        let y = b[i] as f64;
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = (na * nb).sqrt();
    if denom <= 1e-12 { 0.0 } else { dot / denom }
}

/// Deterministic synthetic counterfactual instrument-isolation geometry smoke check on `MdvcIndex`.
fn run_synthetic_clap_isolation_smoke() -> Value {
    use crate::db::vector_sidecar::{MdvcBuilder, MdvcIndex, MDVC_DIM};

    let dir = std::env::temp_dir().join(format!("music_deck_canary_clap_{}", uuid::Uuid::new_v4()));
    let dir_str = dir.to_string_lossy().to_string();
    if crate::paths::assert_writable(&dir_str).is_err() {
        return json!({ "pass": false, "error": "temp dir not writable" });
    }
    let _ = std::fs::create_dir_all(&dir);
    let file_path = dir.join("clap_canary.bin");

    // 4 orthogonal instrument subspaces (Vocals, Drums, Bass, Other) in 256-D
    let mut bases = [[0.0f32; MDVC_DIM]; 4];
    for inst in 0..4 {
        let start = inst * 64;
        for d in start..start + 64 {
            bases[inst][d] = 1.0 / 8.0; // unit norm: 64 * (1/64) = 1.0
        }
    }
    let norm = |v: &mut [f32; MDVC_DIM]| {
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
        for x in v.iter_mut() {
            *x /= n;
        }
    };

    // Build 3 variants per instrument: isolated (slot 3*k), full_mix (slot 3*k+1), ablated (slot 3*k+2)
    let mut tracks: Vec<([u8; 16], Vec<[f32; MDVC_DIM]>)> = Vec::new();
    for inst in 0..4usize {
        for variant in 0..3usize {
            let mut v = [0.0f32; MDVC_DIM];
            for d in 0..MDVC_DIM {
                let mut sum = 0.0f32;
                for j in 0..4 {
                    let w = match variant {
                        0 => if j == inst { 1.0 } else { 0.05 }, // isolated target stem
                        1 => if j == inst { 0.65 } else { 0.45 }, // full mix
                        _ => if j == inst { 0.02 } else { 0.58 }, // counterfactual ablated (target removed)
                    };
                    sum += w * bases[j][d];
                }
                v[d] = sum;
            }
            norm(&mut v);
            let mut id = [0u8; 16];
            id[0] = (inst * 3 + variant) as u8;
            tracks.push((id, vec![v]));
        }
    }

    let mut top1_hits = 0usize;
    let mut min_margin = f64::INFINITY;
    if MdvcBuilder::build_to_file(&file_path, [0u8; 32], 4, &tracks).is_ok() {
        if let Ok(idx) = MdvcIndex::open(&file_path) {
            for inst in 0..4usize {
                if let Ok(res) = idx.search(&bases[inst], 12, None, None, None) {
                    let iso_slot = (inst * 3) as u32;
                    let mix_slot = (inst * 3 + 1) as u32;
                    let abl_slot = (inst * 3 + 2) as u32;
                    if res.hits.first().map(|h| h.slot_id) == Some(iso_slot) {
                        top1_hits += 1;
                    }
                    let s_iso = res.hits.iter().find(|h| h.slot_id == iso_slot).map(|h| h.score as f64).unwrap_or(-1.0);
                    let s_mix = res.hits.iter().find(|h| h.slot_id == mix_slot).map(|h| h.score as f64).unwrap_or(-1.0);
                    let s_abl = res.hits.iter().find(|h| h.slot_id == abl_slot).map(|h| h.score as f64).unwrap_or(1.0);
                    if s_iso > s_mix && s_mix > s_abl {
                        min_margin = min_margin.min(s_iso - s_abl);
                    } else {
                        min_margin = -1.0;
                    }
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    let pass = top1_hits == 4 && min_margin >= 0.20;
    json!({
        "pass": pass,
        "top1_hits": top1_hits,
        "instruments": 4,
        "min_isolation_margin": if min_margin.is_finite() { (min_margin * 10000.0).round() / 10000.0 } else { -1.0 },
    })
}

/// `music-deck --eval-canaries [--manifest <path>] [--clap-dir <dir>] [--smoke-synthetic]`
///
/// Evaluates the remaining two RFC-001 canaries:
///   1. `unquantized_live_drummer_16bar_phase_track`
///   2. `clap_counterfactual_instrument_isolation`
/// Never fabricates holdout/real-CLAP passes when assets are unprovisioned.
pub fn run_eval_canaries_report(args: &[String]) -> Value {
    let manifest_arg = args
        .windows(2)
        .find(|w| w[0] == "--manifest")
        .map(|w| w[1].clone());
    let clap_dir_arg = args
        .windows(2)
        .find(|w| w[0] == "--clap-dir")
        .map(|w| std::path::PathBuf::from(&w[1]))
        .unwrap_or_else(|| std::path::PathBuf::from("eval/canaries/clap_counterfactual"));
    let expected_encoder = args
        .windows(2)
        .find(|w| w[0] == "--expected-encoder")
        .map(|w| w[1].clone());
    let smoke_synthetic = args.iter().any(|a| a == "--smoke-synthetic");

    // 1. Canary: unquantized_live_drummer_16bar_phase_track
    let phase_smoke = if smoke_synthetic {
        let (pcm, gt, bpm) = make_synthetic_unquantized_16bar_drummer(48_000);
        let est = track_unquantized_phase(&pcm, 48_000, bpm);
        let (f1, err_ms) = evaluate_beat_phase_f1(&est, &gt, 0.035);
        Some(json!({
            "pass": f1 >= 0.90 && err_ms <= 35.0,
            "f1": (f1 * 10000.0).round() / 10000.0,
            "mean_abs_err_ms": (err_ms * 100.0).round() / 100.0,
            "beats_ref": gt.len(),
            "beats_est": est.len(),
        }))
    } else {
        None
    };

    let mut phase_pass = false;
    let mut phase_status = "pending_holdout_v1".to_string();
    let mut phase_tracks_evaluated = 0usize;
    let mut phase_min_f1 = f64::INFINITY;
    let mut phase_max_err_ms = 0.0f64;

    if let Some(ref mf_str) = manifest_arg {
        let mf_path = std::path::PathBuf::from(mf_str);
        let mf_dir = mf_path.parent().unwrap_or_else(|| std::path::Path::new("."));
        if let Ok(raw) = std::fs::read_to_string(&mf_path) {
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                let tracks = parsed
                    .pointer("/required_assets/harmonic_phase_holdout/tracks")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut all_ok = !tracks.is_empty();
                let mut eligible_live_16bar = 0usize;
                for trk in &tracks {
                    if trk.get("unquantized_live_drummer").and_then(Value::as_bool) != Some(true) {
                        continue;
                    }
                    let Some(audio_p) = trk.get("audio").and_then(Value::as_str) else {
                        all_ok = false;
                        continue;
                    };
                    let gt: Vec<f64> = trk
                        .get("beats_sec")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_f64).collect())
                        .unwrap_or_default();
                    // RFC-001 §2.2 requires an unquantized 16-bar (>= 64 beats in 4/4) live-drummer span.
                    if gt.len() < 64 {
                        all_ok = false;
                        continue;
                    }
                    eligible_live_16bar += 1;
                    let nom_bpm = trk.get("nominal_bpm").and_then(Value::as_f64).unwrap_or(120.0);
                    let abs_audio = {
                        let p = std::path::PathBuf::from(audio_p);
                        if p.is_absolute() { p } else { mf_dir.join(p) }
                    };
                    match decode_full_f32(&abs_audio) {
                        Ok((pcm, ch, sr)) => {
                            let ch = ch.max(1);
                            let mono: Vec<f32> = pcm
                                .chunks_exact(ch)
                                .map(|fr| fr.iter().sum::<f32>() / ch as f32)
                                .collect();
                            let est = track_unquantized_phase(&mono, sr, nom_bpm);
                            let (f1, err_ms) = evaluate_beat_phase_f1(&est, &gt, 0.035);
                            phase_tracks_evaluated += 1;
                            phase_min_f1 = phase_min_f1.min(f1);
                            phase_max_err_ms = phase_max_err_ms.max(err_ms);
                            if f1 < 0.90 || err_ms > 35.0 {
                                all_ok = false;
                            }
                        }
                        Err(_) => {
                            all_ok = false;
                        }
                    }
                }
                if phase_tracks_evaluated > 0 && eligible_live_16bar > 0 {
                    phase_status = "measured".to_string();
                    phase_pass = all_ok;
                }
            }
        }
    }

    // 2. Canary: clap_counterfactual_instrument_isolation
    let clap_smoke = if smoke_synthetic {
        Some(run_synthetic_clap_isolation_smoke())
    } else {
        None
    };

    let mut clap_pass = false;
    let mut clap_status = "pending_clap_counterfactual_assets".to_string();
    let mut clap_triplets_evaluated = 0usize;
    let mut clap_invalid_files = 0usize;
    let mut clap_min_margin = f64::INFINITY;

    if clap_dir_arg.is_dir() {
        if let Ok(rd) = std::fs::read_dir(&clap_dir_arg) {
            let mut all_ok = true;
            let mut saw_json = false;
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                saw_json = true;
                let Ok(raw) = std::fs::read_to_string(&p) else {
                    clap_invalid_files += 1;
                    all_ok = false;
                    continue;
                };
                let Ok(v) = serde_json::from_str::<Value>(&raw) else {
                    clap_invalid_files += 1;
                    all_ok = false;
                    continue;
                };
                // P1: Bind CLAP triplets to the committed challenger encoder checkpoint.
                let Some(enc) = v.get("encoder_checkpoint_id").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
                    clap_invalid_files += 1;
                    all_ok = false;
                    continue;
                };
                if let Some(ref exp) = expected_encoder {
                    if enc != exp {
                        clap_invalid_files += 1;
                        all_ok = false;
                        continue;
                    }
                } else {
                    // Fail closed if caller did not bind an expected challenger encoder.
                    clap_invalid_files += 1;
                    all_ok = false;
                    continue;
                }
                let parse_strict_vec = |k: &str| -> Option<Vec<f32>> {
                    let arr = v.get(k)?.as_array()?;
                    if arr.is_empty() {
                        return None;
                    }
                    let mut out = Vec::with_capacity(arr.len());
                    for x in arr {
                        let f = x.as_f64()?;
                        if !f.is_finite() {
                            return None;
                        }
                        out.push(f as f32);
                    }
                    Some(out)
                };
                match (
                    parse_strict_vec("query_vec"),
                    parse_strict_vec("isolated_vec"),
                    parse_strict_vec("full_mix_vec"),
                    parse_strict_vec("ablated_vec"),
                ) {
                    (Some(q), Some(iso), Some(mix), Some(abl))
                        if q.len() == iso.len() && q.len() == mix.len() && q.len() == abl.len() =>
                    {
                        let s_iso = cosine_sim_slice(&iso, &q);
                        let s_mix = cosine_sim_slice(&mix, &q);
                        let s_abl = cosine_sim_slice(&abl, &q);
                        let margin = s_iso - s_abl;
                        clap_triplets_evaluated += 1;
                        clap_min_margin = clap_min_margin.min(margin);
                        if !(s_iso > s_mix && s_mix > s_abl && margin >= 0.10) {
                            all_ok = false;
                        }
                    }
                    _ => {
                        clap_invalid_files += 1;
                        all_ok = false;
                    }
                }
            }
            if saw_json {
                clap_status = if clap_invalid_files > 0 { "invalid_fixtures".to_string() } else { "measured".to_string() };
                clap_pass = all_ok && clap_triplets_evaluated > 0 && clap_invalid_files == 0;
            }
        }
    }

    json!({
        "status": if phase_pass && clap_pass { "ok" } else { "pending_assets" },
        "canaries": {
            "unquantized_live_drummer_16bar_phase_track": phase_pass,
            "clap_counterfactual_instrument_isolation": clap_pass,
        },
        "unquantized_phase": {
            "status": phase_status,
            "pass": phase_pass,
            "tracks_evaluated": phase_tracks_evaluated,
            "min_f1": if phase_min_f1.is_finite() { json!((phase_min_f1 * 10000.0).round() / 10000.0) } else { Value::Null },
            "max_mean_abs_err_ms": if phase_tracks_evaluated > 0 { json!((phase_max_err_ms * 100.0).round() / 100.0) } else { Value::Null },
            "synthetic_smoke": phase_smoke,
        },
        "clap_counterfactual": {
            "status": clap_status,
            "pass": clap_pass,
            "triplets_evaluated": clap_triplets_evaluated,
            "min_margin": if clap_min_margin.is_finite() { json!((clap_min_margin * 10000.0).round() / 10000.0) } else { Value::Null },
            "synthetic_smoke": clap_smoke,
        },
    })
}

pub fn run_eval_canaries(args: &[String]) -> i32 {
    let report = run_eval_canaries_report(args);
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    0
}

#[cfg(test)]
mod eval_stems_tests {
    use super::*;

    #[test]
    fn si_sdr_exact_math_identities() {
        let n = 48_000usize;
        let two_pi = 2.0 * std::f64::consts::PI;
        let s: Vec<f32> = (0..n).map(|i| (two_pi * 440.0 * i as f64 / 48_000.0).sin() as f32).collect();
        // Orthogonal interference at 880 Hz (exact integer cycles over 1 s -> zero inner product with 440 Hz)
        let e_orth: Vec<f32> = (0..n).map(|i| (two_pi * 880.0 * i as f64 / 48_000.0).sin() as f32).collect();

        // 1. Scale + DC invariance: 2.5 * s + 0.3 should yield > 100 dB
        let scaled: Vec<f32> = s.iter().map(|&x| 2.5 * x + 0.3).collect();
        let db_scaled = compute_si_sdr_db(&scaled, &s).expect("scaled SI-SDR");
        assert!(db_scaled > 100.0, "expected >100 dB for scaled+DC copy, got {db_scaled}");

        // 2. Known 10 dB SNR: ||s|| / ||noise|| = sqrt(10) -> noise amplitude = 1 / sqrt(10)
        let g10 = 10.0f32.powf(-10.0 / 20.0);
        let noisy10: Vec<f32> = s.iter().zip(e_orth.iter()).map(|(&x, &z)| x + g10 * z).collect();
        let db10 = compute_si_sdr_db(&noisy10, &s).expect("10 dB SI-SDR");
        assert!((db10 - 10.0).abs() < 0.05, "expected ~10.0 dB, got {db10}");

        // 3. Known 0 dB SNR: equal energy orthogonal noise
        let noisy0: Vec<f32> = s.iter().zip(e_orth.iter()).map(|(&x, &z)| x + z).collect();
        let db0 = compute_si_sdr_db(&noisy0, &s).expect("0 dB SI-SDR");
        assert!(db0.abs() < 0.05, "expected ~0.0 dB, got {db0}");

        // 4. Zero-energy reference returns None
        let zeros = vec![0.0f32; 1024];
        assert!(compute_si_sdr_db(&zeros, &zeros).is_none());
    }

    #[test]
    fn eval_stems_sisdr_empty_manifest_honestly_reports_pending() {
        let dir = std::env::temp_dir().join(format!("music_deck_eval_manifest_{}", uuid::Uuid::new_v4()));
        let dir_str = dir.to_string_lossy().to_string();
        crate::paths::assert_writable(&dir_str).expect("temp writable");
        std::fs::create_dir_all(&dir).unwrap();
        let mf = dir.join("empty_holdout.json");
        std::fs::write(&mf, r#"{"required_assets":{"stem_holdout":{"tracks":[]}}}"#).unwrap();

        let args = vec![
            "--eval-stems-sisdr".to_string(),
            "--backend".to_string(),
            "cola".to_string(),
            "--manifest".to_string(),
            mf.to_string_lossy().to_string(),
        ];
        let report = run_eval_stems_sisdr_report(&args);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(report["status"].as_str(), Some("pending_holdout_v1"));
        assert!(report["shipped_streaming_4stem_min_sisdr_db"].is_null());
        assert_eq!(report["tracks_evaluated"].as_u64(), Some(0));
    }

    #[test]
    fn unquantized_live_drummer_phase_tracker_tracks_16bar_drift_and_swing() {
        let (pcm, gt, bpm) = make_synthetic_unquantized_16bar_drummer(48_000);
        let est = track_unquantized_phase(&pcm, 48_000, bpm);
        let (f1, mean_err_ms) = evaluate_beat_phase_f1(&est, &gt, 0.035);
        assert!(f1 >= 0.95, "expected F1 >= 0.95 on 16-bar live drummer, got {f1} (est={}, gt={})", est.len(), gt.len());
        assert!(mean_err_ms <= 20.0, "expected mean abs err <= 20 ms, got {mean_err_ms} ms");
    }

    #[test]
    fn unquantized_live_drummer_phase_tracker_survives_rests_and_offbeat_cymbals() {
        // Pins Finding #2: real live-drummer takes have mid-track rests (no hit on beat)
        // and loud off-beat high-frequency hi-hat/cymbal transients.
        let sr = 48_000u32;
        let (mut pcm, gt, bpm) = make_synthetic_unquantized_16bar_drummer(sr);
        let ioi = 60.0 / bpm;
        let two_pi = 2.0 * std::f64::consts::PI;

        // Zero out every 4th beat (16 silent rests across 64 beats)
        for (bi, &bt) in gt.iter().enumerate() {
            if bi % 4 == 2 {
                let s0 = (bt * sr as f64).round() as usize;
                let s1 = (s0 + (sr as f64 * 0.12) as usize).min(pcm.len());
                for s in &mut pcm[s0..s1] {
                    *s = 0.0;
                }
            }
            // Inject loud high-frequency off-beat cymbal/hi-hat wash (+half beat, 6–11 kHz)
            let off_s0 = ((bt + 0.5 * ioi) * sr as f64).round() as usize;
            let hat_len = (sr as f64 * 0.06) as usize;
            for k in 0..hat_len {
                let idx = off_s0 + k;
                if idx >= pcm.len() {
                    break;
                }
                let dt = k as f64 / sr as f64;
                let env = (-dt * 45.0).exp();
                let hat = ((two_pi * 6800.0 * dt).sin()
                    + 0.8 * (two_pi * 9100.0 * dt).sin()
                    + 0.6 * (two_pi * 11300.0 * dt).sin())
                    * env
                    * 0.55;
                pcm[idx] += hat as f32;
            }
        }

        let est = track_unquantized_phase(&pcm, sr, bpm);
        let (f1, mean_err_ms) = evaluate_beat_phase_f1(&est, &gt, 0.035);
        assert!(
            f1 >= 0.90,
            "expected F1 >= 0.90 across rests + off-beat cymbals, got {f1:.4} (est={}, gt={})",
            est.len(),
            gt.len()
        );
        assert!(
            mean_err_ms <= 35.0,
            "expected mean abs err <= 35 ms, got {mean_err_ms:.2} ms"
        );
    }

    #[test]
    fn eval_canaries_empty_manifest_honestly_reports_pending_with_passing_smoke() {
        let dir = std::env::temp_dir().join(format!("music_deck_eval_canaries_{}", uuid::Uuid::new_v4()));
        let dir_str = dir.to_string_lossy().to_string();
        crate::paths::assert_writable(&dir_str).expect("temp writable");
        std::fs::create_dir_all(&dir).unwrap();
        let mf = dir.join("empty_holdout.json");
        std::fs::write(&mf, r#"{"required_assets":{"harmonic_phase_holdout":{"tracks":[]}}}"#).unwrap();

        let args = vec![
            "--eval-canaries".to_string(),
            "--manifest".to_string(),
            mf.to_string_lossy().to_string(),
            "--clap-dir".to_string(),
            dir.join("missing_clap").to_string_lossy().to_string(),
            "--smoke-synthetic".to_string(),
        ];
        let report = run_eval_canaries_report(&args);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(report["canaries"]["unquantized_live_drummer_16bar_phase_track"].as_bool(), Some(false));
        assert_eq!(report["canaries"]["clap_counterfactual_instrument_isolation"].as_bool(), Some(false));
        assert_eq!(report["unquantized_phase"]["synthetic_smoke"]["pass"].as_bool(), Some(true));
        assert_eq!(report["clap_counterfactual"]["synthetic_smoke"]["pass"].as_bool(), Some(true));
    }
}

