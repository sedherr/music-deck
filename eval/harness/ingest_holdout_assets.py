#!/usr/bin/env python3
"""RFC-001 Slice 5B — Holdout v1 Audio Asset Ingest & Normalizer.

Converts raw uncontaminated multitracks and live-drummer recordings into the exact
layout required by `eval/harness/provision_holdout.mjs`:
  1. `moisesdb`: Maps MoisesDB held-out song folders -> 4-stem WAVs + `meta.json`.
  2. `daw`:      Maps a private DAW stem bounce folder -> 4-stem WAVs + `meta.json`.
  3. `live-drummer`: Converts audio + beat timestamps (`.mid`, `.txt`, `.csv`) ->
                     `audio.wav` + `ground_truth.json` (>= 64 beats).

Run with the local `music-core` venv (which already has numpy + soundfile + scipy):
  ..\\music-core\\.venv\\Scripts\\python.exe eval/harness/ingest_holdout_assets.py --help
"""

from __future__ import annotations

import argparse
import json
import re
import struct
import sys
from math import gcd
from pathlib import Path

import numpy as np
import soundfile as sf

TARGET_SR = 48_000
FORBIDDEN_SOURCES = ("musdb18", "musdb18-hq", "harmonix", "giantsteps", "fma", "musiccaps")

MOISESDB_STEM_MAP: dict[str, str] = {
    "vocals": "vocals",
    "drums": "drums",
    "percussion": "drums",
    "bass": "bass",
    # Everything else collapses to "other"
}


def is_contaminated(text: str) -> str | None:
    lower = (text or "").lower()
    for bad in FORBIDDEN_SOURCES:
        if bad in lower:
            return bad
    return None


def sanitize_id(name: str) -> str:
    slug = re.sub(r"[^a-zA-Z0-9_-]+", "_", name.strip()).strip("_")
    return slug or "track"


def load_stereo_48k(path: Path) -> np.ndarray:
    data, sr = sf.read(path, dtype="float32", always_2d=True)
    if data.shape[1] == 1:
        data = np.repeat(data, 2, axis=1)
    elif data.shape[1] > 2:
        data = data[:, :2]
    if sr != TARGET_SR:
        try:
            import soxr  # type: ignore

            data = soxr.resample(data, sr, TARGET_SR, quality="HQ").astype(np.float32)
        except ImportError:
            from scipy.signal import resample_poly  # type: ignore

            g = gcd(sr, TARGET_SR)
            data = resample_poly(data, TARGET_SR // g, sr // g, axis=0).astype(np.float32)
    return data


def trim_and_normalize_stems(stems: dict[str, np.ndarray], max_sec: float) -> dict[str, np.ndarray]:
    min_len = min(arr.shape[0] for arr in stems.values())
    aligned = {k: v[:min_len] for k, v in stems.items()}

    if max_sec > 0:
        win = int(TARGET_SR * max_sec)
        if min_len > win:
            # Center on highest-energy window of the sum mix so all stems stay sample-aligned.
            mix = aligned["vocals"] + aligned["drums"] + aligned["bass"] + aligned["other"]
            step = max(1, TARGET_SR * 2)
            best_s0 = 0
            best_e = -1.0
            for s0 in range(0, min_len - win + 1, step):
                seg = mix[s0 : s0 + win]
                e = float(np.mean(seg * seg))
                if e > best_e:
                    best_e = e
                    best_s0 = s0
            aligned = {k: v[best_s0 : best_s0 + win] for k, v in aligned.items()}

    # Shared scalar peak normalization preserves exact linearity: sum(4 stems) == mix.
    mix = aligned["vocals"] + aligned["drums"] + aligned["bass"] + aligned["other"]
    peak = max(float(np.max(np.abs(mix))), *(float(np.max(np.abs(v))) for v in aligned.values()))
    target_peak = 10.0 ** (-1.0 / 20.0)  # -1.0 dBFS
    if peak > target_peak:
        gain = target_peak / peak
        aligned = {k: (v * gain).astype(np.float32) for k, v in aligned.items()}
    return aligned


def write_stem_pack(out_dir: Path, stems: dict[str, np.ndarray], meta: dict[str, object]) -> None:
    out_dir.mkdir(parents=True, exist_ok=True)
    for name in ("vocals", "drums", "bass", "other"):
        sf.write(out_dir / f"{name}.wav", stems[name], TARGET_SR, subtype="PCM_24")
    (out_dir / "meta.json").write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8")


def cmd_moisesdb(args: argparse.Namespace) -> int:
    src: Path = args.src
    if not src.is_dir():
        print(f"ERROR: MoisesDB directory not found: {src}", file=sys.stderr)
        return 1

    # Support pointing at either moisesdb_v0.1/ or its parent.
    song_dirs = [p.parent for p in sorted(src.rglob("data.json"))]
    if not song_dirs:
        print(f"ERROR: No MoisesDB song folders (containing data.json) found under {src}", file=sys.stderr)
        return 1

    ingested = []
    skipped = []
    for song_dir in song_dirs:
        if args.limit > 0 and len(ingested) >= args.limit:
            break
        data_meta = json.loads((song_dir / "data.json").read_text(encoding="utf-8"))
        track_id = sanitize_id(f"moisesdb_{song_dir.name}")
        if is_contaminated(track_id):
            skipped.append({"dir": song_dir.name, "reason": "contaminated"})
            continue

        buckets: dict[str, list[np.ndarray]] = {"vocals": [], "drums": [], "bass": [], "other": []}
        for child in sorted(song_dir.iterdir()):
            if not child.is_dir():
                continue
            target = MOISESDB_STEM_MAP.get(child.name.lower(), "other")
            for audio_file in sorted(child.iterdir()):
                if audio_file.suffix.lower() in (".wav", ".flac"):
                    buckets[target].append(load_stereo_48k(audio_file))

        if not all(buckets[k] for k in ("vocals", "drums", "bass", "other")):
            skipped.append({"dir": song_dir.name, "reason": "missing one of vocals/drums/bass/other"})
            continue

        min_len = min(arr.shape[0] for grp in buckets.values() for arr in grp)
        summed = {
            k: np.sum([arr[:min_len] for arr in grp], axis=0, dtype=np.float32)
            for k, grp in buckets.items()
        }
        stems = trim_and_normalize_stems(summed, args.max_sec)
        meta = {
            "source": "moisesdb_heldout",
            "moisesdb_id": song_dir.name,
            "genre": data_meta.get("genre"),
        }
        out_dir = args.dst / track_id
        write_stem_pack(out_dir, stems, meta)
        ingested.append({"id": track_id, "frames": int(stems["vocals"].shape[0]), "out": str(out_dir)})

    print(json.dumps({"status": "ok", "ingested": ingested, "skipped": skipped}, indent=2))
    return 0


def match_daw_stem(folder: Path, patterns: tuple[str, ...]) -> Path | None:
    audio_files = [p for p in sorted(folder.iterdir()) if p.is_file() and p.suffix.lower() in (".wav", ".flac")]
    for p in audio_files:
        stem = p.stem.lower()
        if any(pat in stem for pat in patterns):
            return p
    return None


def cmd_daw(args: argparse.Namespace) -> int:
    src: Path = args.src
    if not src.is_dir():
        print(f"ERROR: DAW folder not found: {src}", file=sys.stderr)
        return 1
    track_id = sanitize_id(args.id)
    bad = is_contaminated(track_id) or is_contaminated(str(src))
    if bad:
        print(f"ERROR: M1 contamination guard rejected '{bad}'", file=sys.stderr)
        return 2

    found = {
        "vocals": match_daw_stem(src, ("vocal", "vox", "voice", "sing")),
        "drums": match_daw_stem(src, ("drum", "perc", "kit", "beat")),
        "bass": match_daw_stem(src, ("bass", "sub", "808")),
        "other": match_daw_stem(src, ("other", "inst", "music", "synth", "guitar", "keys", "chord", "pad")),
    }
    missing = [k for k, v in found.items() if v is None]
    if missing:
        print(
            json.dumps({"status": "error", "missing_stems": missing, "matched": {k: str(v) for k, v in found.items()}}, indent=2),
            file=sys.stderr,
        )
        return 2

    loaded = {k: load_stereo_48k(v) for k, v in found.items() if v is not None}
    stems = trim_and_normalize_stems(loaded, args.max_sec)
    meta = {
        "source": "private_daw_2026",
        "bpm": args.bpm,
        "camelot_key": args.key,
    }
    out_dir = args.dst / track_id
    write_stem_pack(out_dir, stems, meta)
    print(json.dumps({"status": "ok", "id": track_id, "frames": int(stems["vocals"].shape[0]), "out": str(out_dir)}, indent=2))
    return 0


def _read_vlq(buf: bytes, pos: int) -> tuple[int, int]:
    val = 0
    while True:
        b = buf[pos]
        pos += 1
        val = (val << 7) | (b & 0x7F)
        if not (b & 0x80):
            return val, pos


def parse_midi_beat_seconds(midi_path: Path) -> list[float]:
    """Minimal Standard MIDI File (Type 0/1) parser extracting note-on timestamps in seconds."""
    raw = midi_path.read_bytes()
    if raw[:4] != b"MThd":
        raise ValueError("Not a valid Standard MIDI File (missing MThd header)")
    hdr_len = struct.unpack(">I", raw[4:8])[0]
    _fmt, n_tracks, division = struct.unpack(">HHH", raw[8:14])
    if division & 0x8000:
        raise ValueError("SMPTE MIDI time division is not supported; export using PPQN ticks.")
    ppqn = division

    pos = 8 + hdr_len
    tempo_events: list[tuple[int, int]] = [(0, 500_000)]  # (tick, us_per_quarter)
    note_ticks: list[int] = []

    for _ in range(n_tracks):
        if raw[pos : pos + 4] != b"MTrk":
            raise ValueError("Malformed MIDI track chunk (missing MTrk)")
        trk_len = struct.unpack(">I", raw[pos + 4 : pos + 8])[0]
        end = pos + 8 + trk_len
        pos += 8
        tick = 0
        running_status = 0
        while pos < end:
            delta, pos = _read_vlq(raw, pos)
            tick += delta
            b = raw[pos]
            if b >= 0x80:
                status = b
                pos += 1
                if status < 0xF0:
                    running_status = status
            else:
                status = running_status

            if status == 0xFF:
                meta_type = raw[pos]
                pos += 1
                mlen, pos = _read_vlq(raw, pos)
                mdata = raw[pos : pos + mlen]
                pos += mlen
                if meta_type == 0x51 and mlen == 3:
                    us_per_q = (mdata[0] << 16) | (mdata[1] << 8) | mdata[2]
                    tempo_events.append((tick, us_per_q))
            elif status in (0xF0, 0xF7):
                slen, pos = _read_vlq(raw, pos)
                pos += slen
            else:
                ev_type = status & 0xF0
                if ev_type in (0xC0, 0xD0):
                    pos += 1
                else:
                    _d1, d2 = raw[pos], raw[pos + 1]
                    pos += 2
                    if ev_type == 0x90 and d2 > 0:
                        note_ticks.append(tick)

    tempo_events.sort(key=lambda x: x[0])
    note_ticks = sorted(set(note_ticks))

    beats_sec: list[float] = []
    t_idx = 0
    cur_tick = 0
    cur_sec = 0.0
    cur_us = 500_000
    for nt in note_ticks:
        while t_idx + 1 < len(tempo_events) and tempo_events[t_idx + 1][0] <= nt:
            next_tick, next_us = tempo_events[t_idx + 1]
            cur_sec += ((next_tick - cur_tick) / ppqn) * (cur_us / 1_000_000.0)
            cur_tick = next_tick
            cur_us = next_us
            t_idx += 1
        sec = cur_sec + ((nt - cur_tick) / ppqn) * (cur_us / 1_000_000.0)
        beats_sec.append(round(sec, 6))
    return beats_sec


def parse_text_beat_seconds(beats_path: Path) -> list[float]:
    beats: list[float] = []
    for line in beats_path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        first = re.split(r"[\s,;]+", line)[0]
        try:
            v = float(first)
            if np.isfinite(v) and v >= 0.0:
                beats.append(round(v, 6))
        except ValueError:
            continue
    return sorted(set(beats))


def cmd_live_drummer(args: argparse.Namespace) -> int:
    audio_path: Path = args.audio
    beats_path: Path = args.beats
    if not audio_path.is_file() or not beats_path.is_file():
        print("ERROR: --audio and --beats files must exist", file=sys.stderr)
        return 1

    track_id = sanitize_id(args.id)
    bad = is_contaminated(track_id) or is_contaminated(args.source)
    if bad:
        print(f"ERROR: M1 contamination guard rejected '{bad}'", file=sys.stderr)
        return 2

    if beats_path.suffix.lower() in (".mid", ".midi"):
        beats_sec = parse_midi_beat_seconds(beats_path)
    else:
        beats_sec = parse_text_beat_seconds(beats_path)

    if len(beats_sec) < 64:
        print(
            f"ERROR: RFC-001 requires >= 64 beats (16 bars in 4/4) for unquantized live drummer, got {len(beats_sec)}",
            file=sys.stderr,
        )
        return 2

    audio = load_stereo_48k(audio_path)
    out_dir = args.dst / track_id
    out_dir.mkdir(parents=True, exist_ok=True)
    sf.write(out_dir / "audio.wav", audio, TARGET_SR, subtype="PCM_24")

    gt = {
        "source": args.source,
        "nominal_bpm": args.bpm,
        "camelot_key": args.key,
        "unquantized_live_drummer": True,
        "beats_sec": beats_sec,
    }
    (out_dir / "ground_truth.json").write_text(json.dumps(gt, indent=2) + "\n", encoding="utf-8")
    print(
        json.dumps(
            {
                "status": "ok",
                "id": track_id,
                "beats_count": len(beats_sec),
                "duration_sec": round(audio.shape[0] / TARGET_SR, 2),
                "out": str(out_dir),
            },
            indent=2,
        )
    )
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Ingest RFC-001 holdout_v1 audio assets.")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_m = sub.add_parser("moisesdb", help="Ingest MoisesDB held-out multitracks into stem_holdout/")
    p_m.add_argument("--src", type=Path, required=True, help="Path to unpacked MoisesDB directory")
    p_m.add_argument("--dst", type=Path, default=Path("eval/holdout_v1_data/stem_holdout"))
    p_m.add_argument("--limit", type=int, default=10, help="Max tracks to ingest (0 = all)")
    p_m.add_argument("--max-sec", type=float, default=60.0, help="Trim window in seconds (0 = full song)")
    p_m.set_defaults(fn=cmd_moisesdb)

    p_d = sub.add_parser("daw", help="Ingest a private post-cutoff DAW 4-stem bounce folder")
    p_d.add_argument("--src", type=Path, required=True, help="Folder containing vocals/drums/bass/other WAV/FLACs")
    p_d.add_argument("--id", type=str, required=True, help="Unique track ID (e.g. daw_2026_01)")
    p_d.add_argument("--dst", type=Path, default=Path("eval/holdout_v1_data/stem_holdout"))
    p_d.add_argument("--bpm", type=float, default=120.0)
    p_d.add_argument("--key", type=str, default=None)
    p_d.add_argument("--max-sec", type=float, default=0.0, help="Optional trim window in seconds (0 = full)")
    p_d.set_defaults(fn=cmd_daw)

    p_l = sub.add_parser("live-drummer", help="Ingest an unquantized 16-bar live drummer track + beat timestamps")
    p_l.add_argument("--audio", type=Path, required=True, help="WAV/FLAC recording")
    p_l.add_argument("--beats", type=Path, required=True, help="Beat timestamps (.mid click track or .txt/.csv seconds)")
    p_l.add_argument("--id", type=str, required=True, help="Unique track ID (e.g. live_drummer_01)")
    p_l.add_argument("--dst", type=Path, default=Path("eval/holdout_v1_data/harmonic_phase_holdout"))
    p_l.add_argument("--bpm", type=float, default=120.0)
    p_l.add_argument("--key", type=str, default=None)
    p_l.add_argument("--source", type=str, default="private_daw_midi")
    p_l.set_defaults(fn=cmd_live_drummer)

    args = ap.parse_args()
    return int(args.fn(args))


if __name__ == "__main__":
    sys.exit(main())
