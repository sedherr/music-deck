#!/usr/bin/env python3
"""RFC-001 Slice 5B — CLAP Counterfactual Canary Triplet Extractor.

Extracts real 512-D CLAP embedding triplets (`isolated`, `full_mix`, `ablated`)
plus text `query_vec` from uncontaminated 4-stem multitracks using the exact
`laion/larger_clap_music_and_speech` checkpoint paired with `music-core`, and
writes `eval/canaries/clap_counterfactual/<track_id>_<stem>.json`.

Run with the local `music-core` venv (which already has torch + transformers + soundfile):
  ..\\music-core\\.venv\\Scripts\\python.exe eval/harness/extract_clap_canaries.py
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

import numpy as np
import soundfile as sf

DEFAULT_CHECKPOINT_ID = "laion/larger_clap_music_and_speech"
FORBIDDEN_SOURCES = ("musdb18", "musdb18-hq", "harmonix", "giantsteps", "fma", "musiccaps")

STEM_QUERIES: dict[str, str] = {
    "drums": "solo acoustic drum kit percussion beat groove",
    "bass": "solo electric bass guitar and deep sub bassline",
    "vocals": "solo human singing voice lead vocals",
    "other": "solo guitar piano synthesizer melody and chords",
}


def is_contaminated(text: str) -> str | None:
    lower = (text or "").lower()
    for bad in FORBIDDEN_SOURCES:
        if bad in lower:
            return bad
    return None


def resample_to_48k_mono(audio: np.ndarray, sr: int) -> np.ndarray:
    mono = audio.mean(axis=1) if audio.ndim == 2 else audio
    mono = np.asarray(mono, dtype=np.float32)
    if sr == 48_000:
        return mono
    try:
        import soxr  # type: ignore

        return soxr.resample(mono, sr, 48_000, quality="HQ").astype(np.float32)
    except ImportError:
        from math import gcd
        from scipy.signal import resample_poly  # type: ignore

        g = gcd(sr, 48_000)
        return resample_poly(mono, 48_000 // g, sr // g).astype(np.float32)


def select_active_10s_offset(mono_48k: np.ndarray) -> int:
    """Pick the start sample of the highest-energy 10s window so counterfactuals compare the exact same span."""
    win_len = 48_000 * 10
    if mono_48k.size <= win_len:
        return 0
    best_s0 = 0
    best_rms = -1.0
    step = 48_000 * 2
    for s0 in range(0, mono_48k.size - win_len + 1, step):
        cand = mono_48k[s0 : s0 + win_len]
        rms = float(np.sqrt(np.mean(cand * cand) + 1e-12))
        if rms > best_rms:
            best_rms = rms
            best_s0 = s0
    return best_s0


def slice_and_norm_10s_window(mono_48k: np.ndarray, s0: int) -> np.ndarray:
    """Slice a 10s window at `s0` (zero-padding if shorter) and RMS-normalize to -18 dBFS."""
    win_len = 48_000 * 10
    seg = mono_48k[s0 : s0 + win_len]
    if seg.size < win_len:
        seg = np.pad(seg, (0, win_len - seg.size))
    rms = float(np.sqrt(np.mean(seg * seg) + 1e-12))
    if rms > 1e-6:
        seg = np.clip(seg * (0.1259 / rms), -1.0, 1.0)
    return seg.astype(np.float32)


def find_stem_file(track_dir: Path, stem_name: str) -> Path | None:
    for ext in (".wav", ".flac"):
        p = track_dir / f"{stem_name}{ext}"
        if p.is_file() and p.stat().st_size > 44:
            return p
    return None


def main() -> int:
    ap = argparse.ArgumentParser(description="Extract RFC-001 CLAP counterfactual canary triplets.")
    ap.add_argument("--stems-dir", type=Path, default=Path("eval/holdout_v1_data/stem_holdout"))
    ap.add_argument("--out-dir", type=Path, default=Path("eval/canaries/clap_counterfactual"))
    ap.add_argument("--checkpoint-id", type=str, default=DEFAULT_CHECKPOINT_ID)
    ap.add_argument("--device", choices=("auto", "cuda", "cpu"), default="auto")
    ap.add_argument("--max-tracks", type=int, default=8, help="Max multitracks to extract triplets from (0 = all)")
    ap.add_argument("--dry-run", action="store_true", help="Scan candidate tracks without loading CLAP or writing files")
    args = ap.parse_args()

    if not args.stems_dir.is_dir():
        print(json.dumps({"status": "no_stems_dir", "stems_dir": str(args.stems_dir)}, indent=2))
        return 1

    candidates: list[tuple[Path, dict[str, Path], str]] = []
    skipped: list[dict[str, str]] = []
    for entry in sorted(args.stems_dir.iterdir()):
        if not entry.is_dir():
            continue
        meta_path = entry / "meta.json"
        source = ""
        origin = ""
        if meta_path.is_file():
            try:
                meta_obj = json.loads(meta_path.read_text(encoding="utf-8"))
                source = str(meta_obj.get("source", ""))
                origin = str(meta_obj.get("origin", ""))
            except Exception as exc:
                skipped.append({"track": entry.name, "reason": f"invalid meta.json: {exc}"})
                continue
        if "bleeding" in origin.lower() or "bleeding" in entry.name.lower():
            skipped.append({"track": entry.name, "reason": "bleeding stems unsuitable for counterfactual isolation"})
            continue
        bad = is_contaminated(entry.name) or is_contaminated(source) or is_contaminated(origin)
        if bad:
            skipped.append({"track": entry.name, "reason": f"M1 contamination match: {bad}"})
            continue
        files: dict[str, Path] = {}
        missing = []
        for s in ("vocals", "drums", "bass", "other"):
            p = find_stem_file(entry, s)
            if p is None:
                missing.append(s)
            else:
                files[s] = p
        if missing:
            skipped.append({"track": entry.name, "reason": f"missing stems: {','.join(missing)}"})
            continue
        mix_p = find_stem_file(entry, "mix")
        if mix_p is not None:
            files["mix"] = mix_p
        candidates.append((entry, files, source or "unknown"))

    if args.max_tracks > 0:
        candidates = candidates[: args.max_tracks]

    if args.dry_run or not candidates:
        print(
            json.dumps(
                {
                    "status": "dry_run" if args.dry_run else "no_candidate_tracks",
                    "checkpoint_id": args.checkpoint_id,
                    "candidate_tracks": [c[0].name for c in candidates],
                    "skipped": skipped,
                },
                indent=2,
            )
        )
        return 0 if args.dry_run else 2

    import torch
    from transformers import ClapModel, ClapProcessor

    device = ("cuda" if torch.cuda.is_available() else "cpu") if args.device == "auto" else args.device
    processor = ClapProcessor.from_pretrained(args.checkpoint_id)
    model = ClapModel.from_pretrained(args.checkpoint_id).to(device).eval()
    if device == "cuda":
        model = model.half()

    @torch.inference_mode()
    def embed_text(prompt: str) -> np.ndarray:
        tok = processor(text=[prompt], return_tensors="pt", padding=True)
        tok = {k: v.to(device) for k, v in tok.items()}
        emb = model.get_text_features(**tok)
        if hasattr(emb, "pooler_output"):
            emb = emb.pooler_output
        emb = torch.nn.functional.normalize(emb.float(), dim=-1)
        return emb[0].cpu().numpy().astype(np.float32)

    @torch.inference_mode()
    def embed_audio(windows: list[np.ndarray]) -> np.ndarray:
        inp = processor(audio=windows, sampling_rate=48_000, return_tensors="pt", padding=True)
        feat = inp["input_features"].to(device)
        if device == "cuda":
            feat = feat.half()
        emb = model.get_audio_features(input_features=feat)
        if hasattr(emb, "pooler_output"):
            emb = emb.pooler_output
        emb = torch.nn.functional.normalize(emb.float(), dim=-1)
        return emb.cpu().numpy().astype(np.float32)

    query_vecs = {stem: embed_text(prompt) for stem, prompt in STEM_QUERIES.items()}
    args.out_dir.mkdir(parents=True, exist_ok=True)

    written: list[dict[str, object]] = []
    for track_dir, files, source in candidates:
        stems_48k: dict[str, np.ndarray] = {}
        min_len = None
        for s in ("vocals", "drums", "bass", "other"):
            data, sr = sf.read(files[s], dtype="float32", always_2d=False)
            mono = resample_to_48k_mono(data, sr)
            stems_48k[s] = mono
            min_len = mono.size if min_len is None else min(min_len, mono.size)

        assert min_len is not None
        for s in ("vocals", "drums", "bass", "other"):
            stems_48k[s] = stems_48k[s][:min_len]

        if "mix" in files:
            mdata, msr = sf.read(files["mix"], dtype="float32", always_2d=False)
            full_mix = resample_to_48k_mono(mdata, msr)
            min_len = min(min_len, full_mix.size)
            full_mix = full_mix[:min_len]
            for s in ("vocals", "drums", "bass", "other"):
                stems_48k[s] = stems_48k[s][:min_len]
        else:
            full_mix = stems_48k["vocals"] + stems_48k["drums"] + stems_48k["bass"] + stems_48k["other"]

        for stem_name in ("vocals", "drums", "bass", "other"):
            iso = stems_48k[stem_name]
            if float(np.sqrt(np.mean(iso * iso) + 1e-12)) < 1e-4:
                continue
            abl = full_mix - iso
            s0 = select_active_10s_offset(iso)
            wins = [
                slice_and_norm_10s_window(iso, s0),
                slice_and_norm_10s_window(full_mix, s0),
                slice_and_norm_10s_window(abl, s0),
            ]
            vecs = embed_audio(wins)
            q_vec = query_vecs[stem_name]
            s_iso = float(np.dot(vecs[0], q_vec))
            s_mix = float(np.dot(vecs[1], q_vec))
            s_abl = float(np.dot(vecs[2], q_vec))
            margin = s_iso - s_abl
            passed = bool(s_iso > s_mix > s_abl and margin >= 0.10)

            triplet_id = f"{track_dir.name}_{stem_name}_isolation"
            out_file = args.out_dir / f"{triplet_id}.json"
            payload = {
                "id": triplet_id,
                "instrument": stem_name,
                "source_track": track_dir.name,
                "source_provenance": source,
                "encoder_checkpoint_id": args.checkpoint_id,
                "query_text": STEM_QUERIES[stem_name],
                "query_vec": [round(float(x), 6) for x in q_vec.tolist()],
                "isolated_vec": [round(float(x), 6) for x in vecs[0].tolist()],
                "full_mix_vec": [round(float(x), 6) for x in vecs[1].tolist()],
                "ablated_vec": [round(float(x), 6) for x in vecs[2].tolist()],
                "diagnostics": {
                    "cos_isolated": round(s_iso, 4),
                    "cos_full_mix": round(s_mix, 4),
                    "cos_ablated": round(s_abl, 4),
                    "margin": round(margin, 4),
                    "passes_gate": passed,
                },
            }
            out_file.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
            written.append(
                {
                    "file": str(out_file),
                    "instrument": stem_name,
                    "margin": round(margin, 4),
                    "passes_gate": passed,
                }
            )

    summary = {
        "status": "ok",
        "device": device,
        "checkpoint_id": args.checkpoint_id,
        "triplets_written": len(written),
        "triplets_passing_gate": sum(1 for w in written if w["passes_gate"]),
        "skipped": skipped,
        "triplets": written,
    }
    print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
