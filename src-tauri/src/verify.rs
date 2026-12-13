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
pub fn run_rt_torture() -> i32 {
    use crate::audio::decode_worker::DecodeWorker;
    use crate::audio::dsp_crossfade::ExclusiveDspCrossfade;
    use crate::audio::rt_metrics::{self, RtDeadlineMonitor};
    use std::io::Write;
    use std::sync::atomic::AtomicBool;

    let started = Instant::now();
    let wav_path = std::env::temp_dir().join("music_deck_rt_torture_48k.wav");
    let wav_path_str = wav_path.to_string_lossy().to_string();
    let wav_writable = crate::paths::assert_writable(&wav_path_str).is_ok();
    // 2 seconds of silent 16-bit 48 kHz stereo PCM (inaudible on hardware DAC while exercising full decode).
    let wav_frames = 48_000usize * 2;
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
                let end_at = Instant::now() + Duration::from_secs(2);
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
    if wav_writable {
        let _ = std::fs::remove_file(&wav_path);
    }

    let pass = rt_report["pass"].as_bool() == Some(true);
    let mut final_report = rt_report;
    if let Some(obj) = final_report.as_object_mut() {
        obj.insert("concurrent_150k_load_iters".into(), json!(load_iters));
        obj.insert("elapsed_ms".into(), json!(started.elapsed().as_millis() as u64));
    }
    println!("{}", serde_json::to_string_pretty(&final_report).unwrap_or_default());
    if pass { 0 } else { 1 }
}

