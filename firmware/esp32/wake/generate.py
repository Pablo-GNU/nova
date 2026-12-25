#!/usr/bin/env python3
"""Generate isolated-speaker synthetic wake-word clips."""

import argparse
import hashlib
import io
import json
import random
import time
import wave
from collections import Counter
from pathlib import Path

from metrics import split_voice

ROOT = Path(__file__).resolve().parents[3]
WAKE = ROOT / "target/wake"
CHECKPOINT_SHA256 = "e95ee53770bf598c354a6e6dbfc95ccb259aeeb501d35a86be8a767429ab0ff6"
VOICES = {
    "es_AR-daniela-high": "training",
    "es_ES-carlfm-medium": "validation",
    "es_ES-davefx-medium": "training",
    "es_ES-sharvard-medium": "training",
    "es_MX-ald-medium": "training",
    "es_MX-ald-x_low": "training",
    "es_MX-claude-high": "testing",
}
POSITIVE = [("hola-nova", "hola nova", "ola noba"),
            ("hey-nova", "hey nova", "ei noba"),
            ("oye-nova", "oye nova", "oje noba")]
NEGATIVE = [(s.replace(" ", "-"), s, p) for s, p in [
    ("hola", "ola"), ("hola nora", "ola nora"), ("hola mamá", "ola mama"),
    ("oye", "oje"), ("oye novia", "oje nobia"), ("nueva", "nueba"),
    ("innova", "innoba"), ("Casanova", "kasanoba"), ("renovar", "renobar"),
    ("hey", "ei"), ("no va", "no ba"), ("ahora no va", "aora no ba"),
    ("hola nuevo", "ola nuebo"), ("oye Nora", "oje nora")]]


def spanish_split(voice):
    if voice not in VOICES:
        raise ValueError(f"Unknown Spanish voice: {voice}")
    return VOICES[voice]


def spanish_voice(index, phrase_count):
    return list(VOICES)[(index + index // phrase_count) % len(VOICES)]


def generator_speaker(index):
    return index % 904


def generator_split(speaker):
    if not 0 <= speaker < 904:
        raise ValueError("Invalid generator speaker")
    return split_voice(f"libritts-{speaker}")


def restricted_getattr(obj, name):
    from piper_train.vits.models import SynthesizerTrn
    if not isinstance(obj, SynthesizerTrn) or name != "infer":
        raise ValueError("Checkpoint attribute access rejected")
    return getattr(obj, name)


def audio_error(samples, positive):
    if positive and not 6400 <= len(samples) <= 40000:
        return "duration"
    if not len(samples) or max(abs(float(x)) for x in samples) < 0.001:
        return "silent"
    if max(abs(float(x)) for x in samples) >= 1.0:
        return "clipped"
    return None


def load_generator(path):
    import torch
    from piper_train.vits import attentions, models, modules
    from torch.nn import Conv1d, ConvTranspose1d, Dropout, Embedding, ModuleList
    from torch.nn.utils.weight_norm import WeightNorm

    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    if digest.hexdigest() != CHECKPOINT_SHA256:
        raise ValueError("Generator checkpoint SHA-256 mismatch")
    classes = [attentions.Encoder, attentions.FFN, attentions.MultiHeadAttention,
               models.Generator, models.PosteriorEncoder, models.ResidualCouplingBlock,
               models.StochasticDurationPredictor, models.SynthesizerTrn, models.TextEncoder,
               modules.ConvFlow, modules.DDSConv, modules.ElementwiseAffine, modules.Flip,
               modules.LayerNorm, modules.Log, modules.ResBlock2, modules.ResidualCouplingLayer,
               modules.WN, ModuleList, Conv1d, ConvTranspose1d, Dropout, Embedding, WeightNorm]
    expected = {f"{c.__module__}.{c.__name__}" for c in classes} | {"builtins.getattr"}
    actual = set(torch.serialization.get_unsafe_globals_in_checkpoint(str(path)))
    if actual != expected:
        raise ValueError(f"Unexpected checkpoint globals: {sorted(actual ^ expected)}")
    with torch.serialization.safe_globals(classes + [(restricted_getattr, "builtins.getattr")]):
        model = torch.load(path, map_location="cpu", weights_only=True)
    model.eval()
    return model.cuda() if torch.cuda.is_available() else model


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--positive", type=int, default=300, help="Total positive clips")
    parser.add_argument("--near-miss", type=int, default=150, help="Total near-miss clips")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--output", type=Path, default=WAKE / "run")
    args = parser.parse_args()
    if args.positive < 18 or args.near_miss < 2:
        parser.error("Require at least 18 positives and 2 near misses")
    output = args.output.resolve()
    if not output.is_relative_to((WAKE / "run").resolve()):
        parser.error("Output must be inside target/wake/run")
    clips = output / "clips"
    listen = output / "listen"
    if clips.exists() or listen.exists():
        parser.error("Output clips or listen directory already exists; choose a fresh output")

    import numpy as np
    import onnxruntime as ort
    import torch
    from piper import PiperVoice, SynthesisConfig
    from piper_sample_generator.__main__ import generate_audio, get_phonemes
    from scipy.signal import resample_poly

    random.seed(args.seed)
    np.random.seed(args.seed)
    ort.set_seed(args.seed)
    torch.manual_seed(args.seed)
    torch.set_num_threads(2)
    model = load_generator(WAKE / "models/en_US-libritts_r-medium.pt")
    config_path = WAKE / "src/psg/models/en_US-libritts_r-medium.pt.json"
    config = json.loads(config_path.read_text())
    voices = {name: PiperVoice.load(str(WAKE / "voices" / f"{name}.onnx")) for name in VOICES}
    clips.mkdir(parents=True)
    listen.mkdir(parents=True)
    counts = Counter()
    rejection = Counter()
    timings = Counter()
    listen_counts = Counter()
    start = time.monotonic()
    for kind, total, phrases in (("positive", args.positive, POSITIVE),
                                 ("near_miss", args.near_miss, NEGATIVE)):
        for source in ("spanish", "libritts"):
            wanted = total // 2 + (total % 2 if source == "spanish" else 0)
            done = attempts = 0
            started = time.monotonic()
            while done < wanted:
                attempts += 1
                if attempts > wanted * 10:
                    raise RuntimeError(f"Too many rejected clips for {kind}/{source}: {rejection}")
                token, text, phonemes = phrases[done % len(phrases)]
                length = random.uniform(0.85, 1.2)
                noise = random.uniform(0.55, 0.9)
                width = random.uniform(0.6, 0.95)
                if source == "spanish":
                    name = spanish_voice(done, len(phrases))
                    voice = voices[name]
                    speaker = random.randrange(voice.config.num_speakers)
                    split = spanish_split(name)
                    buf = io.BytesIO()
                    with wave.open(buf, "wb") as wav:
                        voice.synthesize_wav(text, wav, syn_config=SynthesisConfig(
                            speaker_id=speaker, length_scale=length, noise_scale=noise,
                            noise_w_scale=width))
                    buf.seek(0)
                    with wave.open(buf, "rb") as wav:
                        rate = wav.getframerate()
                        samples = np.frombuffer(wav.readframes(wav.getnframes()), dtype="<i2")
                    audio = samples.astype(np.float32) / 32768
                    identity = f"{name}-speaker{speaker}"
                else:
                    speaker = generator_speaker(done)
                    split = generator_split(speaker)
                    identity = f"libritts-speaker{speaker}"
                    ids = get_phonemes("en-us", config, phonemes, phoneme_input=True)
                    with torch.no_grad():
                        audio_tensor, lengths = generate_audio(
                            model, torch.tensor([speaker]), torch.tensor([speaker]), [ids],
                            0.0, noise, width, length, None)
                    size = int(lengths[0].sum().item())
                    audio = audio_tensor[0, 0, :size].cpu().numpy()
                    rate = config["audio"]["sample_rate"]
                from math import gcd
                divisor = gcd(rate, 16000)
                audio = resample_poly(audio, 16000 // divisor, rate // divisor)
                # Small speed changes vary pitch as well as length without adding dependencies.
                audio = resample_poly(audio, 100, random.randint(95, 105))
                if not np.isfinite(audio).all():
                    rejection[f"{kind}/{source}/nonfinite"] += 1
                    continue
                peak = float(np.max(np.abs(audio))) if len(audio) else 0
                if peak > 0.95:
                    audio = audio * (0.95 / peak)
                error = audio_error(audio, kind == "positive")
                if error:
                    rejection[f"{kind}/{source}/{error}"] += 1
                    continue
                path = clips / kind / split / f"{token}_{source}_{identity}_{done:06d}.wav"
                path.parent.mkdir(parents=True, exist_ok=True)
                pcm = (audio * 32767).astype("<i2").tobytes()
                with wave.open(str(path), "wb") as wav:
                    wav.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
                    wav.writeframes(pcm)
                key = (token, source)
                if kind == "positive" and listen_counts[key] < 3:
                    import shutil
                    shutil.copyfile(path, listen / f"{token}_{source}_{listen_counts[key]}.wav")
                    listen_counts[key] += 1
                done += 1
                counts[f"{kind}/{source}"] += 1
            timings[source] += time.monotonic() - started
    print(json.dumps({"counts": counts, "rejected": rejection, "seconds": timings,
                      "total_seconds": time.monotonic() - start,
                      "seconds_per_1000": {s: timings[s] * 1000 / sum(
                          n for k, n in counts.items() if k.endswith("/" + s))
                          for s in timings}}, indent=2))


if __name__ == "__main__":
    main()
