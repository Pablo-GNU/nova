#!/usr/bin/env python3
"""Check synthetic wake clips with the locally cached faster-whisper model."""

import argparse
import json
import os
import random
import shutil
import tempfile
import unicodedata
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
WAKE = ROOT / "target/wake"
TARGETS = {"hola-nova": ("olanoba",), "hey-nova": ("einoba", "jeinoba"),
           "oye-nova": ("oienoba",)}
SOURCES = ("spanish", "romance", "libritts")


def normalise(text):
    text = unicodedata.normalize("NFD", text.casefold())
    text = "".join(c for c in text if not unicodedata.combining(c))
    text = "".join(c for c in text if c.isalpha())
    return text.replace("ll", "i").replace("y", "i").replace("v", "b").replace("h", "")


def edit_distance(first, second):
    previous = list(range(len(second) + 1))
    for i, a in enumerate(first, 1):
        current = [i]
        for j, b in enumerate(second, 1):
            current.append(min(current[-1] + 1, previous[j] + 1, previous[j - 1] + (a != b)))
        previous = current
    return previous[-1]


def close_to_phrase(phrase, transcript):
    if phrase not in TARGETS:
        raise ValueError(f"Unknown phrase: {phrase}")
    text = normalise(transcript)
    return min(edit_distance(text, target) for target in TARGETS[phrase]) <= 2


def pending_samples(paths, results):
    seen = [entry["path"] for entry in results]
    if len(seen) != len(set(seen)) or any(path not in paths for path in seen):
        raise ValueError("Report contains unexpected or duplicate samples")
    return [path for path in paths if path not in seen]


def write_report(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=".check-", suffix=".partial", dir=path.parent)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        json.dump(data, handle, ensure_ascii=False, indent=2)
        handle.write("\n")
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temporary, path)


def copy_listen(source, target):
    fd, temporary = tempfile.mkstemp(prefix=".listen-", suffix=".partial", dir=target.parent)
    with os.fdopen(fd, "wb") as handle, source.open("rb") as clip:
        shutil.copyfileobj(clip, handle)
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temporary, target)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", type=Path, required=True)
    parser.add_argument("--count", type=int, default=20, help="Samples per phrase and source")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--source", choices=SOURCES, help="Check one source only")
    parser.add_argument("--phrase", choices=tuple(TARGETS), help="Check one phrase only")
    parser.add_argument("--report", type=Path, help="New JSON path inside the run directory")
    parser.add_argument("--select-listen", action="store_true", help="Copy reviewed examples")
    parser.add_argument("--resume", action="store_true", help="Continue an existing report")
    args = parser.parse_args()
    run = args.run.resolve()
    if not run.is_relative_to((WAKE / "run").resolve()) or args.count < 1:
        parser.error("--run must be inside target/wake/run and --count must be positive")
    report = (args.report or run / "check_clips.json").resolve()
    if not report.is_relative_to(run) or (report.exists() and not args.resume):
        parser.error("Report must be inside the run and new, unless --resume is set")
    phrases = [args.phrase] if args.phrase else list(TARGETS)
    sources = [args.source] if args.source else SOURCES
    selected = {}
    for phrase in phrases:
        for source in sources:
            paths = sorted((run / "clips/positive").glob(f"*/{phrase}_{source}_*.wav"))
            if not paths:
                raise ValueError(f"No clips for {phrase}/{source}")
            rng = random.Random(f"{args.seed}:{phrase}:{source}")
            selected[(phrase, source)] = rng.sample(paths, min(args.count, len(paths)))
    model_dirs = sorted((WAKE / "hf/hub").glob(
        "models--*--faster-whisper-large-v3-turbo/snapshots/*/model.bin"))
    if len(model_dirs) != 1:
        raise ValueError("Expected exactly one cached faster-whisper large-v3-turbo model")
    os.environ["HF_HUB_OFFLINE"] = "1"
    os.environ["HF_HUB_DISABLE_TELEMETRY"] = "1"
    from faster_whisper import WhisperModel
    model = WhisperModel(str(model_dirs[0].parent), device="cpu", compute_type="int8",
                         cpu_threads=2, num_workers=1, local_files_only=True)
    settings = {"seed": args.seed, "count": args.count, "phrases": phrases,
                "sources": list(sources)}
    data = json.loads(report.read_text()) if report.exists() else {"settings": settings, "rows": []}
    if data.get("settings") != settings:
        raise ValueError("Existing report settings differ")
    for (phrase, source), paths in selected.items():
        matches = [row for row in data["rows"] if row["phrase"] == phrase
                   and row["source"] == source]
        if len(matches) > 1:
            raise ValueError("Duplicate report groups")
        if matches:
            row = matches[0]
        else:
            row = {"phrase": phrase, "source": source, "clips": []}
            data["rows"].append(row)
        chosen = [str(path.relative_to(run)) for path in paths]
        for relative in pending_samples(chosen, row["clips"]):
            segments, _ = model.transcribe(str(run / relative), language="es", beam_size=1)
            transcript = " ".join(segment.text.strip() for segment in segments).strip()
            row["clips"].append({"path": relative, "transcript": transcript,
                                 "close": close_to_phrase(phrase, transcript)})
            count = sum(item["close"] for item in row["clips"])
            common = Counter(item["transcript"] for item in row["clips"]).most_common(5)
            row.update({"close": count, "count": len(row["clips"]),
                        "share": count / len(row["clips"]), "common": common})
            write_report(report, data)
            print(f"{phrase}/{source}: {len(row['clips'])}/{len(chosen)}", flush=True)
        results = row["clips"]
        print(f"{phrase:10} {source:9} {row['close']:2}/{len(results):2} "
              f"({row['share']:.1%}) {row['common']}", flush=True)
        if args.select_listen:
            listen = run / "listen"
            listen.mkdir(exist_ok=True)
            ordered = sorted(results, key=lambda item: not item["close"])
            for i, item in enumerate(ordered[:3]):
                copy_listen(run / item["path"], listen / f"{phrase}_{source}_{i}.wav")
    print(f"Report: {report}")


if __name__ == "__main__":
    main()
