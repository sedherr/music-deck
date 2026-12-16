#!/usr/bin/env python3
"""RFC-001 Slice 5B — Automated Uncontaminated Eval Asset Fetcher.

Fetches real, uncontaminated audio directly into gitignored `eval/holdout_v1_data/`:
  1. `--gmd`: Partial HTTP-Range fetch of Magenta Groove MIDI Dataset (GMD)
     unquantized 16-bar+ live drummer WAV+MIDI pairs -> `harmonic_phase_holdout/`.
  2. `--moisesdb`: Fetch MoisesDB23 held-out 4-stem multitracks
     (`TGBN/moisesdb23_bleeding_v1.0_sample`) -> `stem_holdout/` (`moisesdb_heldout`).
  3. `--multitrack2026`: Fetch post-cutoff 2026 studio multitracks
     (`fattyyyyyyyyyy/free_multitrack_2026`), group tracks into 4 linear stems ->
     `stem_holdout/` (`public_post_cutoff_2026`).

Usage:
  ..\\music-core\\.venv\\Scripts\\python.exe eval/harness/fetch_public_eval_assets.py --gmd --moisesdb --multitrack2026
"""

from __future__ import annotations

import argparse
import csv
import io
import json
import re
import struct
import sys
import urllib.parse
import urllib.request
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import numpy as np
import soundfile as sf

sys.path.insert(0, str(Path(__file__).resolve().parent))
from ingest_holdout_assets import (  # noqa: E402
    TARGET_SR,
    is_contaminated,
    load_stereo_48k,
    sanitize_id,
    trim_and_normalize_stems,
    write_stem_pack,
)

GMD_ZIP_URL = "https://storage.googleapis.com/magentadata/datasets/groove/groove-v1.0.0.zip"
HF_MOISESDB_REPO = "TGBN/moisesdb23_bleeding_v1.0_sample"
HF_MULTITRACK_REPO = "fattyyyyyyyyyy/free_multitrack_2026"


class RemoteZipFile:
    """Minimal HTTP Range-backed reader for random-access ZIP extraction without downloading the full archive."""

    def __init__(self, url: str) -> None:
        self.url = url
        req = urllib.request.Request(url, method="HEAD")
        with urllib.request.urlopen(req, timeout=20) as r:
            self.size = int(r.headers["Content-Length"])
        self._entries: dict[str, tuple[int, int, int, int]] = {}  # name -> (comp_method, comp_size, uncomp_size, local_hdr_off)
        self._load_central_directory()

    def _read_range(self, start: int, end_inclusive: int) -> bytes:
        req = urllib.request.Request(self.url, headers={"Range": f"bytes={start}-{end_inclusive}"})
        with urllib.request.urlopen(req, timeout=60) as r:
            if getattr(r, "status", None) != 206:
                raise RuntimeError(f"Expected HTTP 206 Partial Content for range request, got {getattr(r, 'status', None)}")
            return r.read()

    def _load_central_directory(self) -> None:
        tail_len = min(self.size, 65536 + 128)
        tail = self._read_range(self.size - tail_len, self.size - 1)
        eocd = tail.rfind(b"PK\x05\x06")
        if eocd < 0:
            raise RuntimeError("ZIP EOCD signature not found")
        _disk, _cd_disk, _n_disk, _n_tot, cd_size, cd_off = struct.unpack_from("<HHHHII", tail, eocd + 4)
        # ZIP64 End of Central Directory Locator (PK\x06\x07) sits 20 bytes before EOCD
        if cd_off == 0xFFFFFFFF or cd_size == 0xFFFFFFFF:
            loc = tail.rfind(b"PK\x06\x07", 0, eocd)
            if loc < 0:
                raise RuntimeError("ZIP64 locator not found")
            z64_eocd_off = struct.unpack_from("<Q", tail, loc + 8)[0]
            z64 = self._read_range(z64_eocd_off, z64_eocd_off + 56 - 1)
            if z64[:4] != b"PK\x06\x06":
                raise RuntimeError("ZIP64 EOCD signature not found")
            cd_size, cd_off = struct.unpack_from("<QQ", z64, 40)

        cd = self._read_range(cd_off, cd_off + cd_size - 1)
        pos = 0
        while pos < len(cd):
            if cd[pos : pos + 4] != b"PK\x01\x02":
                break
            comp_method = struct.unpack_from("<H", cd, pos + 10)[0]
            comp_size, uncomp_size = struct.unpack_from("<II", cd, pos + 20)
            name_len, extra_len, comment_len = struct.unpack_from("<HHH", cd, pos + 28)
            local_off = struct.unpack_from("<I", cd, pos + 42)[0]
            name = cd[pos + 46 : pos + 46 + name_len].decode("utf-8", errors="replace")
            extra = cd[pos + 46 + name_len : pos + 46 + name_len + extra_len]
            if uncomp_size == 0xFFFFFFFF or comp_size == 0xFFFFFFFF or local_off == 0xFFFFFFFF:
                ep = 0
                while ep + 4 <= len(extra):
                    hid, hsz = struct.unpack_from("<HH", extra, ep)
                    ep += 4
                    if hid == 0x0001:
                        zp = ep
                        if uncomp_size == 0xFFFFFFFF and zp + 8 <= ep + hsz:
                            uncomp_size = struct.unpack_from("<Q", extra, zp)[0]
                            zp += 8
                        if comp_size == 0xFFFFFFFF and zp + 8 <= ep + hsz:
                            comp_size = struct.unpack_from("<Q", extra, zp)[0]
                            zp += 8
                        if local_off == 0xFFFFFFFF and zp + 8 <= ep + hsz:
                            local_off = struct.unpack_from("<Q", extra, zp)[0]
                            zp += 8
                        break
                    ep += hsz
            self._entries[name] = (comp_method, comp_size, uncomp_size, local_off)
            pos += 46 + name_len + extra_len + comment_len

    def read_entry(self, name: str) -> bytes:
        import zlib

        comp_method, comp_size, _uncomp_size, local_off = self._entries[name]
        # Fetch local header + payload in one range request (overshoot header by 512B for variable name/extra)
        hdr = self._read_range(local_off, local_off + 30 - 1)
        if hdr[:4] != b"PK\x03\x04":
            raise RuntimeError(f"Bad local header for {name}")
        name_len, extra_len = struct.unpack_from("<HH", hdr, 26)
        if comp_size == 0:
            return b""
        data_start = local_off + 30 + name_len + extra_len
        raw = self._read_range(data_start, data_start + comp_size - 1)
        if comp_method == 0:
            return raw
        if comp_method == 8:
            return zlib.decompress(raw, -zlib.MAX_WBITS)
        raise RuntimeError(f"Unsupported ZIP compression method {comp_method}")

    def has_entry(self, name: str) -> bool:
        return name in self._entries


def extract_midi_quarter_beat_grid(
    midi_bytes: bytes,
    duration_sec: float,
    fallback_bpm: float,
) -> tuple[list[float], float]:
    """Extract true unquantized live-drummer quarter-note beat timestamps in seconds from a
    Standard MIDI File by snapping each active quarter-note grid position to the
    velocity-weighted centroid of MIDI drum hits within +-70 ms (falling back to the
    tempo map on silent rests) and trimming silent lead-in before the first hit.
    Returns `(beats_sec, on_to_off_ratio)`."""
    if midi_bytes[:4] != b"MThd":
        raise ValueError("Invalid MIDI header")
    hdr_len = struct.unpack(">I", midi_bytes[4:8])[0]
    _fmt, n_tracks, division = struct.unpack(">HHH", midi_bytes[8:14])
    if division & 0x8000:
        raise ValueError("SMPTE MIDI not supported")
    ppqn = division

    def read_vlq(buf: bytes, p: int) -> tuple[int, int]:
        v = 0
        while True:
            b = buf[p]
            p += 1
            v = (v << 7) | (b & 0x7F)
            if not (b & 0x80):
                return v, p

    pos = 8 + hdr_len
    tempo_events: list[tuple[int, int]] = [(0, int(round(60_000_000.0 / max(fallback_bpm, 40.0))))]
    note_events: list[tuple[int, int, int]] = []  # (tick, pitch, velocity)
    for _ in range(n_tracks):
        if midi_bytes[pos : pos + 4] != b"MTrk":
            break
        trk_len = struct.unpack(">I", midi_bytes[pos + 4 : pos + 8])[0]
        end = pos + 8 + trk_len
        pos += 8
        tick = 0
        running = 0
        while pos < end:
            delta, pos = read_vlq(midi_bytes, pos)
            tick += delta
            b = midi_bytes[pos]
            if b >= 0x80:
                status = b
                pos += 1
                if status < 0xF0:
                    running = status
            else:
                status = running
            if status == 0xFF:
                mtype = midi_bytes[pos]
                pos += 1
                mlen, pos = read_vlq(midi_bytes, pos)
                mdata = midi_bytes[pos : pos + mlen]
                pos += mlen
                if mtype == 0x51 and mlen == 3:
                    us = (mdata[0] << 16) | (mdata[1] << 8) | mdata[2]
                    if tick == 0:
                        tempo_events[0] = (0, us)
                    else:
                        tempo_events.append((tick, us))
            elif status in (0xF0, 0xF7):
                slen, pos = read_vlq(midi_bytes, pos)
                pos += slen
            else:
                ev = status & 0xF0
                if ev in (0xC0, 0xD0):
                    pos += 1
                else:
                    pitch, vel = midi_bytes[pos], midi_bytes[pos + 1]
                    pos += 2
                    if ev == 0x90 and vel > 0:
                        note_events.append((tick, pitch, vel))

    tempo_events.sort(key=lambda x: x[0])
    note_events.sort(key=lambda x: x[0])

    # Convert MIDI note-on ticks to seconds
    notes_sec: list[tuple[float, int, int]] = []
    t_idx = 0
    cur_tick = 0
    cur_sec = 0.0
    cur_us = tempo_events[0][1]
    for nt, pitch, vel in note_events:
        while t_idx + 1 < len(tempo_events) and tempo_events[t_idx + 1][0] <= nt:
            nxt_t, nxt_us = tempo_events[t_idx + 1]
            cur_sec += ((nxt_t - cur_tick) / ppqn) * (cur_us / 1_000_000.0)
            cur_tick = nxt_t
            cur_us = nxt_us
            t_idx += 1
        sec = cur_sec + ((nt - cur_tick) / ppqn) * (cur_us / 1_000_000.0)
        if sec <= duration_sec:
            notes_sec.append((sec, pitch, vel))

    first_note = notes_sec[0][0] if notes_sec else 0.0
    ioi = 60.0 / max(fallback_bpm, 40.0)
    on_w = sum(v for t, p, v in notes_sec if p in (35, 36, 38, 40) and abs(((t / ioi + 0.25) % 1.0) - 0.25) < 0.15)
    off_w = sum(v for t, p, v in notes_sec if p in (35, 36, 38, 40) and abs(((t / ioi + 0.25) % 1.0) - 0.75) < 0.15)
    on_off_ratio = (on_w + 1.0) / (off_w + 1.0)

    beats: list[float] = []
    beat_idx = 0
    t_idx = 0
    cur_tick = 0
    cur_sec = 0.0
    cur_us = tempo_events[0][1]
    while True:
        target_tick = beat_idx * ppqn
        while t_idx + 1 < len(tempo_events) and tempo_events[t_idx + 1][0] <= target_tick:
            nt, nus = tempo_events[t_idx + 1]
            cur_sec += ((nt - cur_tick) / ppqn) * (cur_us / 1_000_000.0)
            cur_tick = nt
            cur_us = nus
            t_idx += 1
        sec = cur_sec + ((target_tick - cur_tick) / ppqn) * (cur_us / 1_000_000.0)
        if sec > duration_sec - 0.05:
            break
        if sec >= first_note - 0.07:
            near = [(t, v) for t, _p, v in notes_sec if abs(t - sec) <= 0.070 and v >= 30]
            if near:
                wsum = sum(v for _, v in near)
                beat_t = sum(t * v for t, v in near) / wsum
            else:
                beat_t = sec
            beats.append(round(beat_t, 6))
        beat_idx += 1
    return beats, on_off_ratio


def fetch_gmd(data_dir: Path, count: int, rebuild: bool = False) -> dict[str, object]:
    dl_dir = data_dir / "_downloads" / "gmd"
    out_root = data_dir / "harmonic_phase_holdout"
    dl_dir.mkdir(parents=True, exist_ok=True)
    out_root.mkdir(parents=True, exist_ok=True)
    if rebuild:
        import shutil
        for old in out_root.iterdir():
            if old.is_dir() and old.name.startswith("gmd_"):
                shutil.rmtree(old, ignore_errors=True)

    rz = RemoteZipFile(GMD_ZIP_URL)
    info_csv = rz.read_entry("groove/info.csv").decode("utf-8", errors="replace")
    rows = list(csv.DictReader(io.StringIO(info_csv)))

    # Select unquantized 4-4 live drummer beats with >= 42s duration and distinct drummers
    # (prefer standard on-beat 4/4 grooves over inverted off-beat marches).
    ingested = []
    seen_drummers: set[str] = set()
    for row in rows:
        if len(ingested) >= count:
            break
        if row.get("beat_type") != "beat" or row.get("time_signature") != "4-4":
            continue
        style = (row.get("style") or "").lower()
        if "secondline" in style:
            continue
        audio_rel = row.get("audio_filename", "")
        midi_rel = row.get("midi_filename", "")
        if not audio_rel or not midi_rel:
            continue
        try:
            dur = float(row.get("duration", "0"))
            bpm = float(row.get("bpm", "0"))
        except ValueError:
            continue
        if dur < 42.0 or bpm < 90.0 or bpm > 140.0:
            continue
        if not (rz.has_entry(f"groove/{audio_rel}") and rz.has_entry(f"groove/{midi_rel}")):
            continue
        drummer = row.get("drummer", "")
        if drummer in seen_drummers:
            continue

        track_id = sanitize_id(f"gmd_{row['drummer']}_{row['id']}")
        out_dir = out_root / track_id
        if not rebuild and (out_dir / "audio.wav").is_file() and (out_dir / "ground_truth.json").is_file():
            seen_drummers.add(drummer)
            ingested.append({"id": track_id, "status": "cached"})
            continue

        raw_wav = dl_dir / f"{track_id}.wav"
        raw_mid = dl_dir / f"{track_id}.mid"
        if not raw_mid.is_file():
            raw_mid.write_bytes(rz.read_entry(f"groove/{row['midi_filename']}"))
        mid_bytes = raw_mid.read_bytes()

        bpm = float(row["bpm"])
        beats_sec, on_off_ratio = extract_midi_quarter_beat_grid(mid_bytes, min(dur, 60.0), bpm)
        if len(beats_sec) < 64 or on_off_ratio < 1.15:
            continue

        if not raw_wav.is_file():
            raw_wav.write_bytes(rz.read_entry(f"groove/{row['audio_filename']}"))

        audio = load_stereo_48k(raw_wav)
        # Trim to 60s max while preserving >= 64 beats
        max_frames = TARGET_SR * 60
        if audio.shape[0] > max_frames:
            audio = audio[:max_frames]
        dur_sec = audio.shape[0] / TARGET_SR
        beats_sec, on_off_ratio = extract_midi_quarter_beat_grid(mid_bytes, dur_sec, bpm)
        if len(beats_sec) < 64:
            continue

        seen_drummers.add(drummer)
        out_dir.mkdir(parents=True, exist_ok=True)
        sf.write(out_dir / "audio.wav", audio, TARGET_SR, subtype="PCM_24")
        gt = {
            "source": "magenta_gmd_live_drummer_v1",
            "drummer": row.get("drummer"),
            "style": row.get("style"),
            "nominal_bpm": bpm,
            "camelot_key": None,
            "unquantized_live_drummer": True,
            "beats_sec": beats_sec,
        }
        (out_dir / "ground_truth.json").write_text(json.dumps(gt, indent=2) + "\n", encoding="utf-8")
        ingested.append({"id": track_id, "style": row.get("style"), "bpm": bpm, "beats": len(beats_sec), "on_off_ratio": round(on_off_ratio, 2), "duration_sec": round(dur_sec, 2)})

    return {"status": "ok", "count": len(ingested), "tracks": ingested}


def hf_list_tree(repo: str, subdir: str = "", recursive: bool = False) -> list[dict[str, object]]:
    path_part = f"/{urllib.parse.quote(subdir)}" if subdir else ""
    q = "?recursive=true" if recursive else ""
    url = f"https://huggingface.co/api/datasets/{repo}/tree/main{path_part}{q}"
    with urllib.request.urlopen(url, timeout=30) as r:
        return json.loads(r.read().decode("utf-8"))


def safe_child_path(base: Path, rel: str) -> Path:
    """Resolve `rel` under `base` and reject absolute paths or `..` traversal escapes."""
    rel_path = Path(rel)
    if rel_path.is_absolute() or ".." in rel_path.parts:
        raise ValueError(f"Unsafe relative path rejected: {rel!r}")
    base_res = base.resolve()
    dest = (base_res / rel_path).resolve()
    if not dest.is_relative_to(base_res):
        raise ValueError(f"Path traversal escaped {base_res}: {rel!r}")
    return dest


def hf_download_file(repo: str, rel_path: str, dest: Path) -> Path:
    if dest.is_file() and dest.stat().st_size > 44:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    url = f"https://huggingface.co/datasets/{repo}/resolve/main/{urllib.parse.quote(rel_path)}"
    tmp = dest.with_suffix(dest.suffix + ".part")
    with urllib.request.urlopen(url, timeout=180) as r, tmp.open("wb") as f:
        while True:
            chunk = r.read(1024 * 1024)
            if not chunk:
                break
            f.write(chunk)
    tmp.replace(dest)
    return dest


def fetch_moisesdb(data_dir: Path, count: int, max_sec: float) -> dict[str, object]:
    dl_dir = data_dir / "_downloads" / "moisesdb23"
    out_root = data_dir / "stem_holdout"
    out_root.mkdir(parents=True, exist_ok=True)

    top = [it["path"] for it in hf_list_tree(HF_MOISESDB_REPO) if it.get("type") == "directory"]
    ingested = []
    for song_id in top[:count]:
        track_id = sanitize_id(f"moisesdb23_{song_id[:12]}")
        out_dir = out_root / track_id
        if all((out_dir / f"{s}.wav").is_file() for s in ("vocals", "drums", "bass", "other")) and (out_dir / "meta.json").is_file():
            ingested.append({"id": track_id, "status": "cached"})
            continue

        def _dl(stem: str) -> tuple[str, Path]:
            dest = safe_child_path(dl_dir, f"{song_id}/{stem}.wav")
            return stem, hf_download_file(HF_MOISESDB_REPO, f"{song_id}/{stem}.wav", dest)

        with ThreadPoolExecutor(max_workers=4) as ex:
            files = dict(ex.map(_dl, ("vocals", "drums", "bass", "other")))

        loaded = {s: load_stereo_48k(p) for s, p in files.items()}
        stems = trim_and_normalize_stems(loaded, max_sec)
        meta = {
            "source": "moisesdb_heldout",
            "origin": f"huggingface:{HF_MOISESDB_REPO}/{song_id}",
            "moisesdb_id": song_id,
        }
        write_stem_pack(out_dir, stems, meta)
        ingested.append({"id": track_id, "frames": int(stems["vocals"].shape[0])})

    return {"status": "ok", "count": len(ingested), "tracks": ingested}


def classify_multitrack_stem(filename: str) -> str | None:
    s = Path(filename).stem.lower()
    # Skip non-musical utility/re-amp tracks (unamped guitar DI re-amp feeds, SFX, click/cue)
    if any(k in s for k in ("sfx", "click", "talkback", "scratch", "countin", "count_in")):
        return None
    if ("gtr" in s or "guitar" in s) and (s.endswith("di") or "_di" in s or "di_" in s or "di1" in s or "di2" in s):
        return None
    if any(k in s for k in ("vox", "vocal", "voice", "sing", "choir", "lyric", "rap", "scream")):
        return "vocals"
    if any(
        k in s
        for k in (
            "kick",
            "snare",
            "tom",
            "hat",
            "hihat",
            "cymb",
            "overhead",
            "oh_",
            "_oh",
            "drum",
            "perc",
            "clap",
            "shaker",
            "tamb",
            "ride",
            "crash",
            "rim",
            "room",
            "kit",
            "bongo",
            "conga",
            "cowbell",
        )
    ):
        return "drums"
    if any(k in s for k in ("bass", "sub", "808")):
        return "bass"
    return "other"


def balance_active_4stem_window(
    stems: dict[str, np.ndarray],
    max_sec: float,
) -> dict[str, np.ndarray] | None:
    """Select the highest joint-activity 4-stem window, RMS-balance stems to a realistic
    music-production mix, and apply shared scalar peak normalization to -1.0 dBFS so
    `vocals + drums + bass + other == mix` linearly."""
    names = ("vocals", "drums", "bass", "other")
    min_len = min(arr.shape[0] for arr in stems.values())
    aligned = {k: v[:min_len] for k, v in stems.items()}
    win = int(TARGET_SR * max_sec) if max_sec > 0 and min_len > int(TARGET_SR * max_sec) else min_len

    best_s0 = 0
    best_score = -1e9
    best_rms: dict[str, float] | None = None
    step = max(1, TARGET_SR * 2)
    for s0 in range(0, max(1, min_len - win + 1), step):
        rms_map: dict[str, float] = {}
        valid = True
        for k in names:
            seg = aligned[k][s0 : s0 + win]
            r = float(np.sqrt(np.mean(seg * seg) + 1e-12))
            rms_map[k] = r
            if r < 1e-4:
                valid = False
        if not valid:
            continue
        score = sum(float(np.log(max(rms_map[k], 1e-6))) for k in names)
        if score > best_score:
            best_score = score
            best_s0 = s0
            best_rms = rms_map

    if best_rms is None:
        return None

    target_rms = {"vocals": 0.14, "drums": 0.14, "bass": 0.13, "other": 0.14}
    balanced = {
        k: (aligned[k][best_s0 : best_s0 + win] * (target_rms[k] / best_rms[k])).astype(np.float32)
        for k in names
    }
    mix = balanced["vocals"] + balanced["drums"] + balanced["bass"] + balanced["other"]
    peak = max(float(np.max(np.abs(mix))), *(float(np.max(np.abs(v))) for v in balanced.values()))
    target_peak = 10.0 ** (-1.0 / 20.0)
    if peak > target_peak:
        gain = target_peak / peak
        balanced = {k: (v * gain).astype(np.float32) for k, v in balanced.items()}
    return balanced


def fetch_multitrack2026(data_dir: Path, count: int, max_sec: float, rebuild: bool = False) -> dict[str, object]:
    dl_dir = data_dir / "_downloads" / "free_multitrack_2026"
    out_root = data_dir / "stem_holdout"
    out_root.mkdir(parents=True, exist_ok=True)

    top = [it["path"] for it in hf_list_tree(HF_MULTITRACK_REPO) if it.get("type") == "directory"]
    candidates: list[tuple[int, str, dict[str, list[str]]]] = []
    for song in top:
        if is_contaminated(song):
            continue
        items = hf_list_tree(HF_MULTITRACK_REPO, song, recursive=True)
        wavs = [it for it in items if it.get("type") == "file" and str(it.get("path", "")).lower().endswith((".wav", ".flac"))]
        groups: dict[str, list[str]] = {"vocals": [], "drums": [], "bass": [], "other": []}
        total_bytes = 0
        for it in wavs:
            p = str(it["path"])
            cls = classify_multitrack_stem(p)
            if cls is None:
                continue
            groups[cls].append(p)
            total_bytes += int(it.get("size") or 0)
        if all(groups[k] for k in ("vocals", "drums", "bass", "other")):
            candidates.append((total_bytes, song, groups))

    # Pick smallest complete 4-stem sessions first for fast, bandwidth-efficient download
    candidates.sort(key=lambda x: x[0])

    ingested = []
    skipped = []
    for total_bytes, song, groups in candidates:
        if len(ingested) >= count:
            break
        track_id = sanitize_id(f"mt2026_{song}")
        out_dir = out_root / track_id
        if not rebuild and all((out_dir / f"{s}.wav").is_file() for s in ("vocals", "drums", "bass", "other")) and (out_dir / "meta.json").is_file():
            ingested.append({"id": track_id, "status": "cached"})
            continue

        all_paths = [p for paths in groups.values() for p in paths]

        def _dl_one(rel_p: str) -> tuple[str, Path]:
            return rel_p, hf_download_file(HF_MULTITRACK_REPO, rel_p, safe_child_path(dl_dir, rel_p))

        with ThreadPoolExecutor(max_workers=4) as ex:
            downloaded = dict(ex.map(_dl_one, all_paths))

        # Stream-sum each group into stereo 48 kHz float32
        summed: dict[str, np.ndarray] = {}
        min_len: int | None = None
        for stem_name, rel_list in groups.items():
            acc: np.ndarray | None = None
            for rel_p in rel_list:
                arr = load_stereo_48k(downloaded[rel_p])
                if acc is None:
                    acc = arr
                else:
                    n = min(acc.shape[0], arr.shape[0])
                    acc = acc[:n] + arr[:n]
            assert acc is not None
            summed[stem_name] = acc
            min_len = acc.shape[0] if min_len is None else min(min_len, acc.shape[0])

        assert min_len is not None
        summed = {k: v[:min_len] for k, v in summed.items()}
        stems = balance_active_4stem_window(summed, max_sec)
        if stems is None:
            skipped.append({"id": track_id, "reason": "dead_or_silent_stem"})
            if out_dir.is_dir():
                import shutil
                shutil.rmtree(out_dir, ignore_errors=True)
            continue
        meta = {
            "source": "public_post_cutoff_2026",
            "origin": f"huggingface:{HF_MULTITRACK_REPO}/{song}",
            "raw_mb": round(total_bytes / (1024 * 1024), 1),
            "grouped_tracks": {k: len(v) for k, v in groups.items()},
            "mix_balanced": True,
        }
        write_stem_pack(out_dir, stems, meta)
        ingested.append({"id": track_id, "raw_mb": meta["raw_mb"], "frames": int(stems["vocals"].shape[0])})

    return {"status": "ok", "count": len(ingested), "skipped": skipped, "available_complete_sessions": len(candidates), "tracks": ingested}


def main() -> int:
    ap = argparse.ArgumentParser(description="Fetch uncontaminated public eval assets for RFC-001.")
    ap.add_argument("--data-dir", type=Path, default=Path("eval/holdout_v1_data"))
    ap.add_argument("--gmd", action="store_true", help="Fetch Magenta GMD unquantized live drummers")
    ap.add_argument("--gmd-count", type=int, default=3)
    ap.add_argument("--moisesdb", action="store_true", help="Fetch MoisesDB23 held-out 4-stem tracks")
    ap.add_argument("--moisesdb-count", type=int, default=5)
    ap.add_argument("--multitrack2026", action="store_true", help="Fetch 2026 studio multitracks")
    ap.add_argument("--multitrack-count", type=int, default=15)
    ap.add_argument("--max-sec", type=float, default=45.0, help="Trim window per stem track in seconds")
    ap.add_argument("--rebuild", action="store_true", help="Re-render cached stem packs from downloaded raw tracks")
    args = ap.parse_args()

    report: dict[str, object] = {}
    if args.gmd:
        report["gmd"] = fetch_gmd(args.data_dir, args.gmd_count, rebuild=args.rebuild)
    if args.moisesdb:
        report["moisesdb"] = fetch_moisesdb(args.data_dir, args.moisesdb_count, args.max_sec)
    if args.multitrack2026:
        report["multitrack2026"] = fetch_multitrack2026(args.data_dir, args.multitrack_count, args.max_sec, rebuild=args.rebuild)

    if not report:
        ap.print_help()
        return 2

    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
