#!/usr/bin/env python3
"""Prepare augmentation audio and microWakeWord training features."""

import argparse
import io
import json
import math
import random
import re
import time
import unicodedata
import wave
from pathlib import Path

from metrics import parse_recording, split_voice

ROOT = Path(__file__).resolve().parents[3]
WAKE = ROOT / "target/wake"
RUN = WAKE / "run"


def classify_transcript(text):
    text = unicodedata.normalize("NFKC", text or "").casefold()
    words = re.findall(r"\w+", text)
    return "nova" in text, any(a == "oye" and b == "nova"
                               for a, b in zip(words, words[1:]))


def recording_split(filename):
    parse_recording(filename)
    return split_voice(Path(filename).name)


def source_split(filename):
    name = Path(filename).name
    for prefix, split in (("train-", "training"), ("dev-", "validation_ambient"),
                          ("test-", "testing_ambient")):
        if name.startswith(prefix):
            return split
    raise ValueError(f"Unknown MLS shard: {name}")


def clip_window_ms(longest_seconds):
    if longest_seconds <= 0:
        raise ValueError("Positive duration must be positive")
    return math.ceil((longest_seconds + 0.205 + 0.09) * 100) * 10


def output_path(path):
    path = path.resolve()
    if not path.is_relative_to(RUN.resolve()):
        raise ValueError("Output must be inside target/wake/run")
    return path


def read_audio(source):
    import numpy as np
    import soundfile as sf
    from scipy.signal import resample_poly

    data, rate = sf.read(source, dtype="float32", always_2d=True)
    data = data.mean(axis=1)
    if rate != 16000:
        divisor = math.gcd(rate, 16000)
        data = resample_poly(data, 16000 // divisor, rate // divisor)
    if not len(data) or not np.isfinite(data).all():
        raise ValueError("Empty or nonfinite audio")
    return data


def parquet_rows(paths, columns):
    import pyarrow.parquet as pq

    for path in paths:
        parquet = pq.ParquetFile(path)
        for batch in parquet.iter_batches(batch_size=8, columns=columns, use_threads=False):
            yield from batch.to_pylist()


def prepare(args):
    import soundfile as sf

    destination = output_path(args.output)
    counts = {}
    start = time.monotonic()
    sources = {
        "audioset": (row["audio"]["bytes"] for row in parquet_rows(
            sorted((WAKE / "data/audioset").glob("*.parquet")), ["audio"])),
        "fma": iter(sorted((WAKE / "data/fma").glob("**/*.mp3"))),
        "rir": iter(sorted((WAKE / "data/rir").glob("**/*.wav"))),
    }
    for name, items in sources.items():
        directory = destination / name
        directory.mkdir(parents=True, exist_ok=True)
        count = skipped = 0
        for index, item in enumerate(items):
            if args.limit is not None and index >= args.limit:
                break
            target = directory / f"{index:08d}.wav"
            if target.exists():
                with sf.SoundFile(target) as existing:
                    if (existing.samplerate, existing.channels, existing.subtype) != (
                            16000, 1, "PCM_16") or not len(existing):
                        raise ValueError(f"Invalid existing output: {target}")
                skipped += 1
                continue
            audio = read_audio(io.BytesIO(item) if isinstance(item, bytes) else item)
            temporary = directory / f"{index:08d}.partial"
            sf.write(temporary, audio, 16000, format="WAV", subtype="PCM_16")
            temporary.rename(target)
            count += 1
        counts[name] = {"written": count, "existing": skipped}
    print(json.dumps({"sources": counts, "seconds": time.monotonic() - start}, indent=2))


class WavClips:
    """The SpectrogramGeneration audio-generator interface, without torchcodec."""

    def __init__(self, path, extra=()):
        self.paths = sorted(path.glob("*.wav")) + list(extra)
        if not self.paths:
            raise ValueError(f"No clips in {path}")

    def audio_generator(self, repeat=1):
        for _ in range(repeat):
            for path in self.paths:
                yield read_audio(path)


def duration_summary(paths):
    import numpy as np

    durations = []
    for path in paths:
        with wave.open(str(path)) as wav:
            if (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) != (16000, 1, 2):
                raise ValueError(f"Invalid input format: {path}")
            durations.append(wav.getnframes() / 16000)
    if not durations:
        raise ValueError("No positive clips")
    return {"count": len(durations), "min": min(durations),
            "p50": float(np.percentile(durations, 50)),
            "p90": float(np.percentile(durations, 90)), "max": max(durations)}


def clips(args):
    import numpy as np
    from mmap_ninja.ragged import RaggedMmap
    from microwakeword.audio.augmentation import Augmentation
    from microwakeword.audio.spectrograms import SpectrogramGeneration

    work = output_path(args.run)
    root = work / "features"
    if (root / "positive").exists() or (root / "near_miss").exists():
        raise ValueError("Clip feature output already exists; choose a fresh run")
    aug = output_path(args.aug)
    for subdir in ("audioset", "fma", "rir"):
        if not any((aug / subdir).glob("*.wav")):
            raise ValueError(f"Missing prepared augmentation WAVs: {aug / subdir}")
    recordings = {kind: {split: [] for split in ("training", "validation", "testing")}
                  for kind in ("positive", "near_miss")}
    if args.recordings:
        paths = sorted(args.recordings.glob("*.wav"))
        if not paths:
            raise ValueError(f"No real recordings: {args.recordings}")
        for path in paths:
            _, phrase, _ = parse_recording(path.name)
            if phrase not in ("oye nova", "other"):
                raise ValueError(f"Invalid training recording phrase: {path.name}")
            with wave.open(str(path), "rb") as wav:
                if (wav.getframerate(), wav.getnchannels(), wav.getsampwidth(),
                        wav.getcomptype()) != (16000, 1, 2, "NONE") or not wav.getnframes():
                    raise ValueError(f"Expected 16 kHz mono PCM16: {path}")
            kind = "positive" if phrase == "oye nova" else "near_miss"
            recordings[kind][recording_split(path.name)].append(path)
    positives = list((work / "clips/positive").glob("*/*.wav"))
    positives.extend(path for paths in recordings["positive"].values() for path in paths)
    stats = duration_summary(positives)
    model_ms = clip_window_ms(stats["max"])
    if model_ms > 3200:
        raise ValueError(f"Positive clip and jitter exceed 3.2 s: {model_ms} ms")
    np.random.seed(args.seed)
    random.seed(args.seed)
    augmenter = Augmentation(
        augmentation_duration_s=3.2,
        augmentation_probabilities={"SevenBandParametricEQ": 0.1, "TanhDistortion": 0.1,
                                    "PitchShift": 0.1, "BandStopFilter": 0.1,
                                    "AddColorNoise": 0.1, "AddBackgroundNoise": 0.75,
                                    "Gain": 1.0, "RIR": 0.5},
        impulse_paths=[str(aug / "rir")],
        background_paths=[str(aug / "audioset"), str(aug / "fma")],
        background_min_snr_db=-5, background_max_snr_db=10,
        min_jitter_s=0.195, max_jitter_s=0.205)
    started = time.monotonic()
    counts = {}
    for kind in ("positive", "near_miss"):
        for split in ("training", "validation", "testing"):
            src = WavClips(work / "clips" / kind / split, recordings[kind][split])
            slide = 1 if split == "testing" else 10
            repeat = 2 if split == "training" else 1
            specs = SpectrogramGeneration(src, augmenter, step_ms=10, slide_frames=slide)
            dest = root / kind / split / "clips_mmap"
            dest.parent.mkdir(parents=True, exist_ok=True)
            RaggedMmap.from_generator(dest, specs.spectrogram_generator(repeat=repeat),
                                      batch_size=20, verbose=False)
            counts[f"{kind}/{split}"] = len(src.paths) * repeat * slide
    result = {"positive_seconds": stats, "model_clip_duration_ms": model_ms,
              "augmentation_seconds": 3.2, "counts": counts,
              "seconds": time.monotonic() - started}
    (root / "clip_info.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result, indent=2))


def speech(args):
    import numpy as np
    from mmap_ninja.ragged import RaggedMmap
    from microwakeword.audio.audio_utils import generate_features_for_clip

    work = output_path(args.run)
    root = work / "features/mls"
    if root.exists():
        raise ValueError("MLS feature output already exists; choose a fresh run")
    all_files = sorted((WAKE / "data/mls").glob("*.parquet"))
    root.mkdir(parents=True)
    stats = {}
    started = time.monotonic()
    for split in ("training", "validation_ambient", "testing_ambient"):
        files = [p for p in all_files if source_split(p.name) == split]
        if not files:
            raise ValueError(f"No MLS files for {split}")
        info = {"seconds": 0.0, "clips": 0, "nova_transcripts": 0, "excluded_wake": 0}

        def features():
            for row in parquet_rows(files, ["audio", "transcript"]):
                nova, wake = classify_transcript(row["transcript"])
                info["nova_transcripts"] += int(nova)
                if wake:
                    info["excluded_wake"] += 1
                    continue
                audio = read_audio(io.BytesIO(row["audio"]["bytes"]))
                info["seconds"] += len(audio) / 16000
                info["clips"] += 1
                yield generate_features_for_clip(np.asarray(audio, dtype=np.float32), step_ms=10)
                if args.hours is not None and info["seconds"] >= args.hours * 3600:
                    break

        dest = root / split / "speech_mmap"
        dest.parent.mkdir(parents=True)
        begin = time.monotonic()
        RaggedMmap.from_generator(dest, features(), batch_size=20, verbose=False)
        info["processing_seconds"] = time.monotonic() - begin
        info["hours"] = info["seconds"] / 3600
        stats[split] = info
    result = {"splits": stats, "seconds": time.monotonic() - started}
    (root / "speech_info.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result, indent=2))


def verify(args):
    import numpy as np
    from microwakeword.data import FeatureHandler

    root = output_path(args.run) / "features"
    info = json.loads((root / "clip_info.json").read_text())
    feature_frames = info["model_clip_duration_ms"] // 10
    config = {"stride": 3, "window_step_ms": 10, "features": []}
    results = {}
    for name, truth, modes in (("positive", True, ("training", "validation", "testing")),
                               ("near_miss", False, ("training", "validation", "testing")),
                               ("mls", False, ("training", "validation_ambient",
                                               "testing_ambient"))):
        config["features"] = [{"features_dir": str(root / name), "truth": truth,
                               "sampling_weight": 1.0, "penalty_weight": 1.0,
                               "truncation_strategy": "truncate_start", "type": "mmap"}]
        handler = FeatureHandler(config)
        provider = handler.feature_providers[0]
        for mode in modes:
            size = provider.get_mode_size(mode)
            if not size:
                raise ValueError(f"Empty feature set {name}/{mode}")
            batch = np.stack([provider.get_random_spectrogram(mode, feature_frames,
                                                               "truncate_start")
                              for _ in range(2)])
            if batch.shape != (2, feature_frames, 40):
                raise ValueError(f"Unexpected feature shape {batch.shape}")
            results[f"{name}/{mode}"] = {"records": size, "batch_shape": list(batch.shape)}
    print(json.dumps(results, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("prepare", help="Decode augmentation audio; existing files are reused")
    p.add_argument("--output", type=Path, default=RUN / "aug")
    p.add_argument("--limit", type=int, help="Maximum source files per category")
    p.set_defaults(func=prepare)
    p = sub.add_parser("clips", help="Augment generated clips into feature mmaps")
    p.add_argument("--run", type=Path, required=True)
    p.add_argument("--aug", type=Path, default=RUN / "aug")
    p.add_argument("--recordings", type=Path, help="Directory of real PCM16 recordings")
    p.add_argument("--seed", type=int, default=42)
    p.set_defaults(func=clips)
    p = sub.add_parser("speech", help="Stream MLS speech into feature mmaps")
    p.add_argument("--run", type=Path, required=True)
    p.add_argument("--hours", type=float, help="Maximum approximate hours per split")
    p.set_defaults(func=speech)
    p = sub.add_parser("verify", help="Load every split with the microWakeWord feature handler")
    p.add_argument("--run", type=Path, required=True)
    p.set_defaults(func=verify)
    args = parser.parse_args()
    if getattr(args, "limit", 1) is not None and getattr(args, "limit", 1) <= 0:
        parser.error("--limit must be positive")
    if getattr(args, "hours", 1) is not None and getattr(args, "hours", 1) <= 0:
        parser.error("--hours must be positive")
    args.func(args)


if __name__ == "__main__":
    main()
