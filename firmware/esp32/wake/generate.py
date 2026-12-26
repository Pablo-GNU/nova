#!/usr/bin/env python3
"""Generate isolated-speaker synthetic wake-word clips."""

import argparse
import array
import hashlib
import io
import json
import os
import random
import tempfile
import time
import unicodedata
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
ROMANCE_VOICES = {
    "ca_ES-upc_ona-medium": "training", "ca_ES-upc_ona-x_low": "training",
    "ca_ES-upc_pau-x_low": "validation", "el_GR-joy-medium": "training",
    "el_GR-rapunzelina-low": "validation", "el_GR-rapunzelina-medium": "validation",
    "it_IT-paola-medium": "training", "it_IT-riccardo-x_low": "testing",
    "it_IT-serena-medium": "testing", "pt_BR-cadu-medium": "training",
    "pt_BR-edresson-medium": "training", "pt_BR-faber-medium": "training",
    "pt_BR-jeff-medium": "validation", "pt_PT-tugão-medium": "testing",
    "ro_RO-mihai-medium": "training",
}
POSITIVE = [("oye-nova", "oye nova")]
LIBRITTS_POSITIVE = {
    "hola-nova": ("ˈoʊlɑː nˈoʊvɑː", "ˈoʊlə nˈoʊvə"),
    "hey-nova": ("hˈeɪ nˈoʊvə", "ˈeɪ nˈoʊvə"),
    "oye-nova": ("ˈoʊjɛ nˈoʊvə", "ˈoʊjeɪ nˈoʊvɑː"),
}
ROMANCE_POSITIVE = {
    "hola-nova": ("ˈola nˈoβa", "ˈola nˈoba"),
    "hey-nova": ("ˈei nˈoβa", "xˈei nˈoba"),
    "oye-nova": ("ˈoje nˈoβa", "ˈoʝe nˈoba"),
}
NEGATIVE_DATA = [
    ("hola nova", "ˈoʊlə nˈoʊvə", "ˈola nˈoβa"),
    ("hey nova", "hˈeɪ nˈoʊvə", "ˈei nˈoβa"),
    ("oye no vamos", "ˈoʊjɛ noʊ vˈɑːmoʊs", "ˈoje no ˈβamos"),
    ("oye nueva", "ˈoʊjɛ nˈweɪvə", "ˈoje ˈnweβa"),
    ("oye mamá", "ˈoʊjɛ mˈɑːmɑː", "ˈoje maˈma"),
    ("oye Magnet", "ˈoʊjɛ mˈɑːɹkoʊs", "ˈoje ˈmaɾkos"),
    ("bueno va", "bwˈeɪnoʊ vɑː", "ˈbweno ˈβa"),
    ("te amo mucho", "tɛ ˈɑːmoʊ mˈuːtʃoʊ", "te ˈamo ˈmutʃo"),
    ("saluda", "sɑːlˈuːdə", "saˈluða"),
    ("hola", "ˈoʊlə", "ˈola"), ("hola nora", "ˈoʊlə nˈoʊɹə", "ˈola ˈnoɾa"),
    ("hola mamá", "ˈoʊlə mˈɑːmɑː", "ˈola maˈma"), ("oye", "ˈoʊjɛ", "ˈoje"),
    ("oye novia", "ˈoʊjɛ nˈoʊviə", "ˈoje ˈnoβia"),
    ("nueva", "nˈweɪvə", "ˈnweβa"), ("innova", "ɪnˈoʊvə", "inˈnoβa"),
    ("Casanova", "kɑːsə nˈoʊvə", "kasaˈnoβa"),
    ("renovar", "ɹɛnˈoʊvɑːɹ", "renoˈβaɾ"), ("hey", "hˈeɪ", "ˈei"),
    ("no va", "nˈoʊ vɑː", "no ˈβa"),
    ("ahora no va", "ɑːˈoʊɹə nˈoʊ vɑː", "aˈoɾa no ˈβa"),
    ("hola nuevo", "ˈoʊlə nˈweɪvoʊ", "ˈola ˈnweβo"),
    ("oye Nora", "ˈoʊjɛ nˈoʊɹə", "ˈoje ˈnoɾa"),
]
NEGATIVE = [(text.replace(" ", "-"), text) for text, _, _ in NEGATIVE_DATA]
LIBRITTS_NEGATIVE = {text.replace(" ", "-"): (english,)
                     for text, english, _ in NEGATIVE_DATA}
ROMANCE_NEGATIVE = {text.replace(" ", "-"): (romance,)
                    for text, _, romance in NEGATIVE_DATA}


def source_counts(total):
    weights = {"spanish": 35, "romance": 30, "libritts": 35}
    result = {key: total * value // 100 for key, value in weights.items()}
    order = sorted(weights, key=lambda key: -(total * weights[key] % 100))
    for key in order[:total - sum(result.values())]:
        result[key] += 1
    return result


def variant_for_attempt(variants, index, attempt):
    return variants[(index + attempt) % len(variants)]


def spanish_text(token, index):
    if token == "hey-nova":
        return ("ey nova", "jey nova")[index % 2]
    if token in ("hola-nova", "oye-nova"):
        word = token.split("-")[0]
        return word + (", nova" if index % 3 == 2 else " nova")
    raise ValueError(f"Unknown positive phrase: {token}")


def validate_phonemes(variants, phoneme_map):
    missing = sorted({c for text in variants for c in unicodedata.normalize("NFD", text)
                      if c not in phoneme_map})
    if missing:
        raise ValueError(f"Phoneme map is missing: {''.join(missing)}")


def compatible_variants(variants, phoneme_map):
    result = []
    for variant in variants:
        candidates = [variant.replace("β", consonant).replace("ʝ", palatal)
                      for consonant in ("β", "b", "v") for palatal in ("ʝ", "j")]
        for candidate in candidates:
            if all(c in phoneme_map for c in unicodedata.normalize("NFD", candidate)):
                result.append(candidate)
                break
    return tuple(result)


def spanish_split(voice):
    if voice not in VOICES:
        raise ValueError(f"Unknown Spanish voice: {voice}")
    return VOICES[voice]


def spanish_voice(index, phrase_count):
    return list(VOICES)[(index if phrase_count == 1 else index + index // phrase_count)
                        % len(VOICES)]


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


def clip_seed(seed, kind, source, index, attempt):
    value = f"{seed}:{kind}:{source}:{index}:{attempt}".encode("utf-8")
    return int.from_bytes(hashlib.sha256(value).digest()[:8], "big")


def valid_clip(path, positive):
    try:
        with wave.open(str(path), "rb") as wav:
            if (wav.getframerate(), wav.getnchannels(), wav.getsampwidth(), wav.getcomptype()) != (
                    16000, 1, 2, "NONE"):
                return False
            frames = wav.getnframes()
            if frames < 1 or frames > 160000 or (positive and not 6400 <= frames <= 40000):
                return False
            data = wav.readframes(frames)
            if len(data) != frames * 2:
                return False
            samples = array.array("h", data)
            peak = max(abs(value) for value in samples)
            return 32 < peak < 32767
    except (OSError, EOFError, wave.Error, ValueError):
        return False


def scan_existing(root, kind, source, phrases, wanted):
    found = {}
    for path in (root / kind).glob("*/*.wav"):
        parts = path.stem.split("_", 2)
        if len(parts) != 3 or parts[1] != source:
            continue
        try:
            identity, number = parts[2].rsplit("_", 1)
            index = int(number)
        except ValueError as exc:
            raise ValueError(f"Invalid existing clip name: {path}") from exc
        if (index < 0 or index >= wanted or parts[0] != phrases[index % len(phrases)][0]
                or index in found):
            raise ValueError(f"Unexpected or duplicate existing clip: {path}")
        try:
            name, speaker_text = identity.rsplit("-speaker", 1)
            speaker = int(speaker_text)
            expected = (spanish_split(name) if source == "spanish" else
                        ROMANCE_VOICES[name] if source == "romance" else
                        generator_split(speaker) if name == "libritts" else None)
        except (ValueError, KeyError) as exc:
            raise ValueError(f"Invalid existing voice identity: {path}") from exc
        if speaker < 0 or path.parent.name != expected:
            raise ValueError(f"Existing clip has an invalid speaker split: {path}")
        found[index] = (path, valid_clip(path, kind == "positive"))
    return found


def write_clip_atomic(path, pcm):
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=".clip-", suffix=".partial", dir=path.parent)
    with os.fdopen(fd, "wb") as handle:
        with wave.open(handle, "wb") as wav:
            wav.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
            wav.writeframes(pcm)
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temporary, path)


def write_json_atomic(path, value):
    fd, temporary = tempfile.mkstemp(prefix=".state-", suffix=".partial", dir=path.parent)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        json.dump(value, handle, ensure_ascii=False, indent=2)
        handle.write("\n")
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temporary, path)


def load_generator(path, device="cpu"):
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
    if device == "cuda":
        if not torch.cuda.is_available():
            raise ValueError("CUDA was requested but is unavailable")
        torch.cuda.set_per_process_memory_fraction(0.4)
        return model.cuda()
    return model


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--positive", type=int, default=300, help="Total positive clips")
    parser.add_argument("--near-miss", type=int, default=150, help="Total near-miss clips")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--output", type=Path, default=WAKE / "run")
    parser.add_argument("--device", choices=("cpu", "cuda"), default="cpu")
    parser.add_argument("--resume", action="store_true", help="Continue an existing run")
    parser.add_argument("--max-new", type=int, help="Stop after this many newly written clips")
    args = parser.parse_args()
    if args.positive < 18 or args.near_miss < 2 or (args.max_new is not None and args.max_new < 1):
        parser.error("Require at least 18 positives, 2 near misses and a positive --max-new")
    output = args.output.resolve()
    if not output.is_relative_to((WAKE / "run").resolve()):
        parser.error("Output must be inside target/wake/run")
    clips = output / "clips"
    listen = output / "listen"
    if not args.resume and (clips.exists() or listen.exists()):
        parser.error("Output already exists; use --resume or choose a fresh output")
    if args.device == "cpu":
        os.environ["CUDA_VISIBLE_DEVICES"] = "-1"

    import numpy as np
    import onnxruntime as ort
    import torch
    from piper import PiperVoice, SynthesisConfig
    from piper.config import PiperConfig
    from piper_sample_generator.__main__ import generate_audio, get_phonemes
    from scipy.signal import resample_poly

    random.seed(args.seed)
    np.random.seed(args.seed)
    ort.set_seed(args.seed)
    torch.manual_seed(args.seed)
    torch.set_num_threads(2)
    torch.set_num_interop_threads(1)
    config_path = WAKE / "src/psg/models/en_US-libritts_r-medium.pt.json"
    config = json.loads(config_path.read_text())
    validate_phonemes((v for variants in (*LIBRITTS_POSITIVE.values(),
                                          *LIBRITTS_NEGATIVE.values()) for v in variants),
                      config["phoneme_id_map"])
    romance_maps = {}
    skipped = {}
    for name in ROMANCE_VOICES:
        path = WAKE / "voices" / f"{name}.onnx.json"
        if not path.is_file() or not (WAKE / "voices" / f"{name}.onnx").is_file():
            skipped[name] = "model or config unavailable"
            continue
        phoneme_map = json.loads(path.read_text())["phoneme_id_map"]
        mapping = {token: compatible_variants(variants, phoneme_map)
                   for token, variants in {**ROMANCE_POSITIVE, **ROMANCE_NEGATIVE}.items()}
        missing = [token for token, variants in mapping.items() if not variants]
        if missing:
            skipped[name] = f"missing required phonemes for {', '.join(missing)}"
        else:
            romance_maps[name] = mapping
    for split in ("training", "validation", "testing"):
        identities = {name.rsplit('-', 1)[0] for name in romance_maps
                      if ROMANCE_VOICES[name] == split}
        if len(identities) < (2 if split != "training" else 1):
            raise ValueError(f"Insufficient romance voices for {split}: {sorted(identities)}; "
                             f"skipped: {skipped}")
    print("Skipped romance voices:", skipped, flush=True)
    output.mkdir(parents=True, exist_ok=True)
    run_config = {"seed": args.seed, "positive": args.positive, "near_miss": args.near_miss,
                  "romance_voices": list(romance_maps)}
    config_file = output / "generation_config.json"
    if config_file.exists():
        if json.loads(config_file.read_text()) != run_config:
            parser.error("Existing generation configuration does not match these arguments")
    else:
        write_json_atomic(config_file, run_config)
    model = load_generator(WAKE / "models/en_US-libritts_r-medium.pt", args.device)
    options = ort.SessionOptions()
    options.intra_op_num_threads = 1
    options.inter_op_num_threads = 1
    voice_configs = {}
    for name in (*VOICES, *romance_maps):
        path = WAKE / "voices" / f"{name}.onnx.json"
        voice_configs[name] = PiperConfig.from_dict(json.loads(path.read_text()))

    def make_voice(name, sample_seed):
        # ONNX Runtime keeps random-operator state in a session. A fresh, seeded session
        # makes each clip reproducible without replaying prior clips after an interruption.
        ort.set_seed(sample_seed % (2 ** 31))
        path = WAKE / "voices" / f"{name}.onnx"
        return PiperVoice(session=ort.InferenceSession(str(path), sess_options=options,
                                                       providers=["CPUExecutionProvider"]),
                          config=voice_configs[name])
    clips.mkdir(parents=True, exist_ok=True)
    listen.mkdir(parents=True, exist_ok=True)
    stats_path = output / "generation_stats.json"
    stats = (json.loads(stats_path.read_text()) if stats_path.exists() else
             {source: {"clips": 0, "cpu_seconds": 0.0} for source in source_counts(0)})
    rejection = Counter()
    newly_written = 0
    start = time.monotonic()
    interrupted = False
    for kind, total, phrases in (("positive", args.positive, POSITIVE),
                                 ("near_miss", args.near_miss, NEGATIVE)):
        for source in ("spanish", "romance", "libritts"):
            wanted = source_counts(total)[source]
            existing = scan_existing(clips, kind, source, phrases, wanted)
            for index in range(wanted):
                old = existing.get(index)
                if old and old[1]:
                    continue
                if args.max_new is not None and newly_written >= args.max_new:
                    interrupted = True
                    break
                token, text = phrases[index % len(phrases)]
                variant_index = index // len(phrases)
                old_identity = old[0].stem.split("_", 2)[2].rsplit("_", 1)[0] if old else None
                cpu_start = time.process_time()
                for attempt in range(10):
                    sample_seed = clip_seed(args.seed, kind, source, index, attempt)
                    rng = random.Random(sample_seed)
                    np.random.seed(sample_seed % (2 ** 32))
                    torch.manual_seed(sample_seed % (2 ** 63))
                    length = rng.uniform(0.85, 1.2)
                    noise = rng.uniform(0.55, 0.9)
                    width = rng.uniform(0.6, 0.95)
                    if source == "spanish":
                        name = (old_identity.rsplit("-speaker", 1)[0] if old_identity else
                                spanish_voice(index, len(phrases)))
                        voice = make_voice(name, sample_seed)
                        speaker = (int(old_identity.rsplit("-speaker", 1)[1]) if old_identity else
                                   rng.randrange(voice.config.num_speakers))
                        split = spanish_split(name)
                        if kind == "positive":
                            text = spanish_text(token, variant_index)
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
                    elif source == "romance":
                        names = list(romance_maps)
                        name = (old_identity.rsplit("-speaker", 1)[0] if old_identity else
                                names[(index + index // len(phrases)) % len(names)])
                        if name not in romance_maps:
                            raise ValueError(f"Existing voice no longer eligible: {name}")
                        voice = make_voice(name, sample_seed)
                        speaker = (int(old_identity.rsplit("-speaker", 1)[1]) if old_identity else
                                   rng.randrange(voice.config.num_speakers))
                        split = ROMANCE_VOICES[name]
                        variants = romance_maps[name][token]
                        phonemes = variant_for_attempt(variants, variant_index, attempt)
                        ids = voice.phonemes_to_ids(list(unicodedata.normalize("NFD", phonemes)))
                        audio = voice.phoneme_ids_to_audio(ids, SynthesisConfig(
                            speaker_id=speaker, length_scale=length, noise_scale=noise,
                            noise_w_scale=width))
                        rate = voice.config.sample_rate
                        identity = f"{name}-speaker{speaker}"
                    else:
                        speaker = (int(old_identity.rsplit("-speaker", 1)[1]) if old_identity else
                                   generator_speaker(index))
                        split = generator_split(speaker)
                        identity = f"libritts-speaker{speaker}"
                        variants = (LIBRITTS_POSITIVE if kind == "positive"
                                    else LIBRITTS_NEGATIVE)[token]
                        phonemes = variant_for_attempt(variants, variant_index, attempt)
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
                    audio = resample_poly(audio, 100, rng.randint(95, 105))
                    error = "nonfinite" if not np.isfinite(audio).all() else None
                    peak = float(np.max(np.abs(audio))) if len(audio) else 0
                    if peak > 0.95:
                        audio = audio * (0.95 / peak)
                    error = error or audio_error(audio, kind == "positive")
                    if error:
                        rejection[f"{kind}/{source}/{error}"] += 1
                        continue
                    path = (old[0] if old else clips / kind / split /
                            f"{token}_{source}_{identity}_{index:06d}.wav")
                    pcm = (audio * 32767).astype("<i2").tobytes()
                    write_clip_atomic(path, pcm)
                    if kind == "positive" and variant_index < 3:
                        write_clip_atomic(listen / f"{token}_{source}_{variant_index}.wav", pcm)
                    stats[source]["clips"] += 1
                    stats[source]["cpu_seconds"] += time.process_time() - cpu_start
                    write_json_atomic(stats_path, stats)
                    newly_written += 1
                    print(f"{kind}/{source} {index + 1}/{wanted}: {path.name}", flush=True)
                    break
                else:
                    raise RuntimeError(f"Ten rejected attempts for {kind}/{source}/{index}: "
                                       f"{rejection}")
            if interrupted:
                break
        if interrupted:
            break
    counts = {}
    for kind, total, phrases in (("positive", args.positive, POSITIVE),
                                 ("near_miss", args.near_miss, NEGATIVE)):
        for source, wanted in source_counts(total).items():
            existing = scan_existing(clips, kind, source, phrases, wanted)
            counts[f"{kind}/{source}"] = sum(valid for _, valid in existing.values())
    print(json.dumps({"counts": counts, "rejected": rejection, "skipped_voices": skipped,
                      "incomplete": interrupted, "newly_written": newly_written,
                      "wall_seconds": time.monotonic() - start, "cpu_stats": stats,
                      "cpu_seconds_per_1000": {s: 1000 * v["cpu_seconds"] / v["clips"]
                                               for s, v in stats.items() if v["clips"]}}, indent=2))


if __name__ == "__main__":
    main()
