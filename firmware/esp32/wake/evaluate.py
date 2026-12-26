#!/usr/bin/env python3
"""Evaluate a streaming microWakeWord model on held-out audio."""

import argparse
import hashlib
import io
import json
import random
import time
import wave
from collections import defaultdict
from pathlib import Path

import numpy as np

from features import WAKE, classify_transcript, parquet_rows, read_audio, recording_split
from metrics import (detections, false_activations_per_hour, operating_point,
                     parse_recording)


TAIL_MS = 500
TAIL_SAMPLES = 8000
BOARD_CUTOFF = 250
BOARD_WINDOW = 5


class Scores(list):
    """Dequantized probabilities with the raw bytes used by the board detector."""

    def __init__(self):
        super().__init__()
        self.board_values = []


def parse_clip_name(filename):
    path = Path(filename)
    parts = path.stem.split("_", 2)
    if path.suffix.lower() != ".wav" or len(parts) != 3 or parts[1] not in {
            "spanish", "libritts", "romance"}:
        raise ValueError(f"Invalid generated clip name: {path.name}")
    return parts[0], parts[1]


def mix_snr(signal, noise, snr, tail_samples=0):
    if not len(signal) or not len(noise):
        raise ValueError("Empty signal or noise")
    signal = np.asarray(signal, dtype=np.float32)
    signal_rms = float(np.sqrt(np.mean(signal ** 2)))
    noise = np.resize(noise, len(signal) + tail_samples).astype(np.float32)
    noise_rms = float(np.sqrt(np.mean(noise[:len(signal)] ** 2)))
    if tail_samples:
        signal = np.concatenate((signal, np.zeros(tail_samples, dtype=np.float32)))
    if signal_rms == 0 or noise_rms == 0:
        raise ValueError("Silent signal or noise")
    mixed = signal + noise * (signal_rms / noise_rms) * 10 ** (-snr / 20)
    peak = float(np.max(np.abs(mixed)))
    return mixed * min(1.0, 0.999 / peak)


def wav_pcm(path):
    with wave.open(str(path), "rb") as wav:
        if (wav.getframerate(), wav.getnchannels(), wav.getsampwidth(), wav.getcomptype()) != (
                16000, 1, 2, "NONE"):
            raise ValueError(f"Expected 16 kHz mono PCM16: {path}")
        return np.frombuffer(wav.readframes(wav.getnframes()), dtype="<i2").copy()


class Stream:
    def __init__(self, path):
        from ai_edge_litert.interpreter import Interpreter
        from pymicro_features import MicroFrontend

        self.model = Interpreter(model_path=str(path), num_threads=1)
        self.model.allocate_tensors()
        self.input = self.model.get_input_details()[0]
        self.output = self.model.get_output_details()[0]
        if tuple(self.input["shape"]) != (1, 3, 40) or self.input["dtype"] != np.int8:
            raise ValueError("Expected quantized [1,3,40] model input")
        self.input_scale, self.input_zero = self.input["quantization"]
        self.output_scale, self.output_zero = self.output["quantization"]
        if self.input_scale <= 0 or self.output_scale <= 0:
            raise ValueError("Missing model quantization")
        self.frontend = MicroFrontend()
        self.audio = bytearray()
        self.frames = []

    def push(self, samples):
        self.audio.extend(np.asarray(samples, dtype="<i2").tobytes())
        probabilities = Scores()
        while len(self.audio) >= 320:
            result = self.frontend.process_samples(bytes(self.audio[:320]))
            consumed = result.samples_read * 2
            if consumed <= 0:
                raise ValueError("Frontend did not consume samples")
            del self.audio[:consumed]
            if not result.features:
                continue
            self.frames.append(result.features)
            if len(self.frames) != 3:
                continue
            values = np.asarray(self.frames, dtype=np.float32)
            quantized = np.clip(values / self.input_scale + self.input_zero, -128, 127)
            self.model.set_tensor(self.input["index"], quantized.astype(np.int8).reshape(1, 3, 40))
            self.model.invoke()
            output = int(self.model.get_tensor(self.output["index"])[0, 0])
            probabilities.append((output - self.output_zero) * self.output_scale)
            probabilities.board_values.append(output & 255)
            self.frames.clear()
        return probabilities


def warm(stream):
    stream.push(np.zeros(16000, dtype=np.int16))


def classify_clip(path, model):
    stream = Stream(model)
    warm(stream)
    return stream.push(np.concatenate((wav_pcm(path), np.zeros(TAIL_SAMPLES, dtype=np.int16))))


def agreement(paths, model):
    from microwakeword.inference import Model

    largest = 0.0
    checked = 0
    for path in paths[:20]:
        audio = np.concatenate((np.zeros(16000, dtype=np.int16), wav_pcm(path)))
        # The upstream helper excludes the final chunk when it ends exactly at the boundary.
        frames = (len(audio) - 1) // 160
        ours = Stream(model).push(audio[:frames * 160])
        reference = Model(str(model), stride=3).predict_clip(audio, step_ms=10)
        if len(ours) != len(reference):
            raise ValueError(f"Streaming length mismatch for {path.name}: "
                             f"{len(ours)} != {len(reference)}")
        if ours:
            largest = max(largest, float(np.max(np.abs(np.asarray(ours) - reference))))
        checked += 1
    return {"clips": checked, "max_absolute_difference": largest,
            "note": "microWakeWord dequantizes by 255; this evaluator uses model output scale"}


def group_recall(records, cutoff, window, field, board=False):
    groups = defaultdict(lambda: [0, 0])
    for record in records:
        key = record[field]
        groups[key][1] += 1
        scores = record["probs"]
        if board:
            scores = getattr(scores, 'board_values', None) or [
                round(value * 255) for value in scores]
            cutoff = BOARD_CUTOFF
        groups[key][0] += bool(detections(scores, cutoff, window, 25))
    return {key: {"hits": value[0], "total": value[1], "recall": value[0] / value[1]}
            for key, value in sorted(groups.items())}


def get_ambient(model, hours):
    stream = Stream(model)
    warm(stream)
    scores = []
    samples = skipped = 0
    digest = hashlib.sha256()
    target = int(hours * 3600 * 16000)
    paths = sorted((WAKE / "data/mls").glob("test-*.parquet"))
    if not paths:
        raise ValueError("No MLS test parquet")
    for row in parquet_rows(paths, ["audio", "transcript"]):
        if classify_transcript(row["transcript"])[1]:
            skipped += 1
            continue
        data = read_audio(io.BytesIO(row["audio"]["bytes"]))
        data = data[:target - samples]
        pcm = np.clip(data * 32768, -32768, 32767).astype(np.int16)
        digest.update(pcm.astype('<i2', copy=False).tobytes())
        scores.extend(stream.push(pcm))
        samples += len(pcm)
        if samples >= target:
            break
    return scores, samples / 16000, skipped, digest.hexdigest()


def long_wavs(directory, model):
    streams = []
    seconds = 0.0
    for path in sorted(directory.glob("*.wav")):
        stream = Stream(model)
        warm(stream)
        scores = []
        with wave.open(str(path), "rb") as wav:
            if (wav.getframerate(), wav.getnchannels(), wav.getsampwidth(), wav.getcomptype()) != (
                    16000, 1, 2, "NONE"):
                raise ValueError(f"Expected 16 kHz mono PCM16: {path}")
            while data := wav.readframes(16000 * 10):
                pcm = np.frombuffer(data, dtype="<i2")
                seconds += len(pcm) / 16000
                scores.extend(stream.push(pcm))
        streams.append(scores)
    if not streams or not seconds:
        raise ValueError(f"No long WAV audio: {directory}")
    return streams, seconds


def input_digest(paths):
    digest = hashlib.sha256()
    for path in sorted(paths):
        digest.update(str(path).encode('utf-8'))
        digest.update(b'\0')
        with path.open('rb') as audio:
            while chunk := audio.read(1024 * 1024):
                digest.update(chunk)
    return digest.hexdigest()


def main():
    started = time.monotonic()
    parser = argparse.ArgumentParser(description=__doc__)
    models = parser.add_mutually_exclusive_group(required=True)
    models.add_argument("--model", type=Path)
    models.add_argument("--compare", type=Path, nargs=2, metavar=("A", "B"))
    parser.add_argument("--run", type=Path, required=True)
    parser.add_argument("--ambient-hours", type=float, default=1)
    parser.add_argument("--ambient-wavs", type=Path)
    parser.add_argument("--recordings", type=Path)
    parser.add_argument("--snr", help="Comma-separated SNRs in dB")
    parser.add_argument("--noise-dir", type=Path, default=WAKE / "run/aug")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--window", type=int, default=5)
    parser.add_argument("--limit", "--faph-limit", type=float, default=0.5)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    run = args.run.resolve()
    if not run.is_relative_to((WAKE / "run").resolve()):
        parser.error("--run must be inside target/wake/run")
    output = (args.output or run / "evaluation.json").resolve()
    if not output.is_relative_to(run) or output.exists():
        parser.error("Output must be new and inside the run directory")
    if args.window < 1 or args.ambient_hours <= 0 or args.limit < 0:
        parser.error("Invalid window, ambient duration or false-activation limit")
    if args.compare:
        results = []
        for model in args.compare:
            results.append(evaluate_model(args, run, started, model))
        if (results[0]['mls_seconds'] != results[1]['mls_seconds'] or
                results[0]['negative_inputs'] != results[1]['negative_inputs']):
            raise ValueError('Models did not use the same negative audio')
        result = {'models': results, 'faph_limit': args.limit}
        output.write_text(json.dumps(result, indent=2, ensure_ascii=False) + '\n')
        for item in results:
            print(item['model'], item['recommended'])
        print('JSON:', output)
        return
    result = evaluate_model(args, run, started, args.model)
    output.write_text(json.dumps(result, indent=2, ensure_ascii=False) + '\n')
    print('Recommended:', result['recommended'])
    print('JSON:', output)


def evaluate_model(args, run, started, model):
    model = model.resolve()
    positives = []
    negatives = []
    positive_paths = sorted((run / "clips/positive/testing").glob("*.wav"))
    negative_paths = sorted((run / "clips/near_miss/testing").glob("*.wav"))
    if not positive_paths or not negative_paths:
        raise ValueError("Missing positive or near-miss testing clips")
    negative_inputs = negative_paths + [
        path for path in positive_paths if parse_clip_name(path.name)[0] != 'oye-nova']
    if args.ambient_wavs:
        negative_inputs += sorted(args.ambient_wavs.glob('*.wav'))
    if args.recordings:
        negative_inputs += [path for path in sorted(args.recordings.glob('*.wav'))
                            if recording_split(path.name) == 'testing'
                            and parse_recording(path.name)[1] != 'oye nova']
    negative_digest = input_digest(negative_inputs)
    for paths, destination in ((positive_paths, positives), (negative_paths, negatives)):
        for path in paths:
            phrase, source = parse_clip_name(path.name)
            actual = destination if phrase == 'oye-nova' or destination is negatives else negatives
            actual.append({"phrase": phrase, "source": source,
                           "probs": classify_clip(path, model)})
    positive_paths = [path for path in positive_paths
                      if parse_clip_name(path.name)[0] == 'oye-nova']
    if not positives:
        raise ValueError('Missing oye-nova testing clips')
    mls, mls_seconds, skipped, mls_digest = get_ambient(model, args.ambient_hours)
    if not mls_seconds:
        raise ValueError("No MLS ambient audio")
    other = None
    if args.ambient_wavs:
        other = long_wavs(args.ambient_wavs, model)
    real = []
    if args.recordings:
        for path in sorted(args.recordings.glob("*.wav")):
            speaker, phrase, distance = parse_recording(path.name)
            if recording_split(path.name) != 'testing':
                continue
            record = {"speaker": speaker, "phrase": phrase, "distance": distance,
                      "probs": classify_clip(path, model)}
            real.append(record)
            if phrase != 'oye nova':
                negatives.append({**record, 'phrase': phrase.replace(' ', '-')})
        if not real:
            raise ValueError("No real recordings")
    snr_records = {}
    if args.snr:
        noise_paths = sorted(path for kind in ("audioset", "fma")
                             for path in (args.noise_dir / kind).glob("*.wav"))
        if not noise_paths:
            raise ValueError("No noise WAVs")
        rng = random.Random(args.seed)
        for value in args.snr.split(","):
            snr = float(value)
            records = []
            for path in positive_paths:
                noise = read_audio(rng.choice(noise_paths))
                samples = wav_pcm(path).astype(np.float32) / 32768
                mixed = mix_snr(samples, noise, snr, tail_samples=TAIL_SAMPLES)
                stream = Stream(model)
                warm(stream)
                phrase, source = parse_clip_name(path.name)
                records.append({"phrase": phrase, "source": source,
                                "probs": stream.push((mixed * 32767).astype(np.int16))})
            snr_records[value] = records
    rows = []
    for i in range(50, 100):
        cutoff = i / 100
        near = defaultdict(int)
        for record in negatives:
            near[record["phrase"]] += len(detections(record["probs"], cutoff, args.window, 25))
        row = {"cutoff": cutoff,
               "recall_by_phrase": group_recall(positives, cutoff, args.window, "phrase"),
               "recall_by_source": group_recall(positives, cutoff, args.window, "source"),
               "near_miss_triggers": dict(sorted(near.items())),
               "near_miss_rates": group_recall(negatives, cutoff, args.window, "phrase"),
               "mls_faph": false_activations_per_hour(
                   len(detections(mls, cutoff, args.window, 25)), mls_seconds)}
        if other:
            row["wav_faph"] = false_activations_per_hour(sum(
                len(detections(s, cutoff, args.window, 25)) for s in other[0]), other[1])
        if real:
            row["real"] = {key: group_recall(real, cutoff, args.window, key)
                           for key in ("phrase", "speaker", "distance")}
        if snr_records:
            row["snr"] = {snr: group_recall(records, cutoff, args.window, "phrase")
                          for snr, records in snr_records.items()}
        rows.append(row)
    point = operating_point([mls], mls_seconds, [r["probs"] for r in positives],
                            args.window, args.limit)
    selected = rows[round(point['cutoff'] * 100) - 50]
    for key in ('recall_by_phrase', 'recall_by_source', 'near_miss_rates'):
        point[key] = selected[key]
    if input_digest(negative_inputs) != negative_digest:
        raise ValueError('Negative audio changed during evaluation')
    board = {"cutoff": BOARD_CUTOFF / 255, "cutoff_integer": BOARD_CUTOFF,
             "window": BOARD_WINDOW,
             "recall_by_phrase": group_recall(positives, BOARD_CUTOFF / 255,
                                              BOARD_WINDOW, "phrase", board=True),
             "recall_by_source": group_recall(positives, BOARD_CUTOFF / 255,
                                              BOARD_WINDOW, "source", board=True),
             "near_miss_rates": group_recall(negatives, BOARD_CUTOFF / 255,
                                             BOARD_WINDOW, "phrase", board=True)}
    result = {"model": str(model), "window": args.window, "refractory_seconds": 0.75,
              "board": board,
              "tail_ms": TAIL_MS,
              "mls_seconds": mls_seconds, "mls_wake_transcripts_excluded": skipped,
              "negative_inputs": {"clips_and_wavs_sha256": negative_digest,
                                  "mls_pcm_sha256": mls_digest},
              "wav_seconds": other[1] if other else None, "rows": rows, "recommended": point,
              "agreement": agreement(positive_paths, model),
              "elapsed_seconds": time.monotonic() - started,
              "warning": "Smoke figures are not quality evidence"}
    print("cutoff  MLS FAPH  phrase recall  source recall  near-miss triggers")
    for row in rows:
        print(f"{row['cutoff']:.2f}  {row['mls_faph']:.2f}  "
              f"{row['recall_by_phrase']}  {row['recall_by_source']}  "
              f"{row['near_miss_triggers']} rates={row['near_miss_rates']}")
        if 'wav_faph' in row:
            print(f"  long WAV FAPH: {row['wav_faph']:.2f}")
        if 'real' in row:
            print(f"  real: {row['real']}")
        if 'snr' in row:
            print(f"  SNR recall: {row['snr']}")
    print("Recommended:", point)
    print("Board:", board)
    print("Agreement:", result["agreement"])
    print(f"Evaluation seconds: {result['elapsed_seconds']:.2f}")
    return result


if __name__ == "__main__":
    main()
