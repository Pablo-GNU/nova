"""Pure helpers for speaker isolation and recording-level evaluation."""

import hashlib
from pathlib import Path


PHRASES = {"hola-nova": "hola nova", "hey-nova": "hey nova", "oye-nova": "oye nova"}


def split_voice(voice):
    """Assign all clips from a voice or speaker to the same split."""
    bucket = int.from_bytes(hashlib.sha256(voice.encode("utf-8")).digest()[:8], "big") % 100
    return "training" if bucket < 80 else "validation" if bucket < 90 else "testing"


def parse_recording(filename):
    """Parse <speaker>_<phrase>_<distance>_<n>.wav, using hyphens in phrases."""
    path = Path(filename)
    parts = path.stem.split("_")
    if (path.suffix.lower() != ".wav" or len(parts) != 4 or not parts[0]
            or parts[1] not in PHRASES or not parts[2] or not parts[3].isdigit()):
        raise ValueError(f"Invalid recording name: {path.name}")
    return parts[0], PHRASES[parts[1]], parts[2]


def false_activations_per_hour(count, duration_seconds):
    if count < 0 or duration_seconds <= 0:
        raise ValueError("Count must be nonnegative and duration must be positive")
    return count * 3600 / duration_seconds


def merge_detections(times, gap_seconds):
    """Coalesce consecutive detections separated by at most gap_seconds."""
    if gap_seconds < 0:
        raise ValueError("Gap must be nonnegative")
    result = []
    previous = None
    for time in times:
        if previous is not None and time < previous:
            raise ValueError("Detection times must be sorted")
        if previous is None or time - previous > gap_seconds:
            result.append(time)
        previous = time
    return result
