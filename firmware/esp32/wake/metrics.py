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


def sliding_mean(probs, window):
    if window < 1:
        raise ValueError("Window must be positive")
    values = list(probs)
    return [sum(values[i - window + 1:i + 1]) / window
            for i in range(window - 1, len(values))]


def detections(probs, cutoff, window, refractory):
    """Return original probability indices; refractory is measured in strides."""
    if refractory < 1:
        raise ValueError("Refractory must be positive")
    result = []
    next_allowed = 0
    for index, value in enumerate(sliding_mean(probs, window), start=window - 1):
        if index >= next_allowed and value > cutoff:
            result.append(index)
            next_allowed = index + refractory
    return result


def operating_point(ambient_probs, seconds, positive_probs, window, limit):
    """Find the lowest cutoff meeting the FAPH limit; streams reset between lists."""
    if seconds <= 0 or limit < 0 or not positive_probs:
        raise ValueError("Positive duration, nonnegative limit and positive clips required")
    ambient = [list(stream) for stream in ambient_probs]
    positives = [list(stream) for stream in positive_probs]
    result = None
    for index in range(50, 100):
        cutoff = index / 100
        count = sum(len(detections(stream, cutoff, window, 25)) for stream in ambient)
        faph = false_activations_per_hour(count, seconds)
        recall = sum(bool(detections(stream, cutoff, window, 25)) for stream in positives)
        result = {"cutoff": cutoff, "faph": faph, "recall": recall / len(positives),
                  "qualified": faph <= limit}
        if result["qualified"]:
            return result
    return result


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
