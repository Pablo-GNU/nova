# Wake-word data preparation

These commands generate synthetic audio and features; they do not train a model.
Run from the repository root with the prepared `target/wake/tts`, `src/psg`, `voices`,
and `models` inputs. The English checkpoint must match the pinned official release SHA-256;
loading uses PyTorch weights-only mode and a restricted explicit allowlist. Do not replace
this with unrestricted pickle loading. The Spanish ONNX voices and the checkpoint configuration
are read in place. No downloaded data is modified.

```sh
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH="$PWD/target/wake/src/psg" OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/tts/bin/python firmware/esp32/wake/generate.py --positive 300 --near-miss 150 --seed 42 --output target/wake/run/example
```

The output path must be inside `target/wake/run`. The command refuses to overwrite an existing
`clips` or `listen` directory. Choose a new output directory to rerun. Clip names include the
phrase token, source and voice/speaker. All clips from a Spanish voice or a LibriTTS speaker
are assigned to the same split, including near misses. The two `ald` variants are kept together.
The English generator uses a single speaker per clip, not blended speakers. Audio is resampled
to 16 kHz mono PCM16, with randomized synthesis parameters and small speed/pitch changes.
Rejected clips are counted in the final JSON report; the requested counts are accepted clips.

Listen to `target/wake/run/finished/listen/`: it contains three examples of each positive phrase
from each source type from the latest smoke run. Synthetic pronunciation needs human review,
especially the Spanish-like phonemes used with the English generator.

For later real recordings, use `<speaker>_<phrase>_<distance>_<n>.wav` with phrase tokens
`hola-nova`, `hey-nova`, and `oye-nova`, for example `speaker1_oye-nova_2m_1.wav`. The generator's
clip names are a separate format. These recordings must be 16 kHz mono PCM16.

Full generation (45,000 clips; run later):

```sh
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH="$PWD/target/wake/src/psg" OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/tts/bin/python firmware/esp32/wake/generate.py --positive 30000 --near-miss 15000 --seed 42 --output target/wake/run/full
```

The smoke run extrapolates to roughly 33 minutes of generation and 1.08 GB of WAV data; hardware
load, initialization, rejection and differing clip lengths can change both figures. This is not
a model-quality measurement.

## Feature preparation

The commands below use the prepared microWakeWord environment from the repository root. CPU
processing avoids holding GPU memory; TensorFlow memory growth is also enabled. The first command
is resumable. `--limit` caps each source category, not the combined count. Omit it for all available
augmentation inputs. WAVs are written to `target/wake/run/aug`, never into downloaded data.

```sh
PYTHONDONTWRITEBYTECODE=1 OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/features.py prepare --limit 500
PYTHONDONTWRITEBYTECODE=1 TF_FORCE_GPU_ALLOW_GROWTH=true CUDA_VISIBLE_DEVICES=-1 OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/features.py clips --run target/wake/run/finished
PYTHONDONTWRITEBYTECODE=1 TF_FORCE_GPU_ALLOW_GROWTH=true CUDA_VISIBLE_DEVICES=-1 OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/features.py speech --run target/wake/run/finished --hours 1
PYTHONDONTWRITEBYTECODE=1 TF_FORCE_GPU_ALLOW_GROWTH=true CUDA_VISIBLE_DEVICES=-1 OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/features.py verify --run target/wake/run/finished
```

The `clips` and `speech` commands refuse to overwrite existing output. Their destinations are
`features/{positive,near_miss,mls}/<split>/*_mmap/` under the selected run. The two clip classes
remain separate; each uses the original speaker split. Training uses two augmentation repetitions
and ten sliding feature offsets, validation one repetition and ten offsets, and testing one of
each. The 3.2-second augmentation pads on the left with 195–205 ms of right jitter. The recommended
model window, computed from the longest positive plus jitter and sliding margin, is recorded in
`features/clip_info.json`; use that value in the later training configuration. `verify` draws from
all nine sets via microWakeWord's feature handler. The installed `datasets` audio decoder needs
unavailable torchcodec, so a streaming soundfile WAV adapter feeds microWakeWord's augmentation
and spectrogram classes instead.

MLS parquet is read in batches of eight rows. Train shards feed `training`, dev feeds
`validation_ambient`, and test feeds `testing_ambient`. `speech_info.json` records actual decoded
hours, transcript counts containing `nova`, and excluded transcripts containing a wake phrase.
The hour limit is approximate because utterances are not cut. An absence of matching transcripts
is not proof that the audio itself contains no wake phrase. The ambient splits are for later
false-activation measurements; synthetic figures are not real-world quality evidence.

After the full clips have been generated and approved, prepare all sources and feature sets with:

```sh
PYTHONDONTWRITEBYTECODE=1 OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/features.py prepare
PYTHONDONTWRITEBYTECODE=1 TF_FORCE_GPU_ALLOW_GROWTH=true CUDA_VISIBLE_DEVICES=-1 OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/features.py clips --run target/wake/run/full
PYTHONDONTWRITEBYTECODE=1 TF_FORCE_GPU_ALLOW_GROWTH=true CUDA_VISIBLE_DEVICES=-1 OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/features.py speech --run target/wake/run/full
PYTHONDONTWRITEBYTECODE=1 TF_FORCE_GPU_ALLOW_GROWTH=true CUDA_VISIBLE_DEVICES=-1 OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/features.py verify --run target/wake/run/full
```

Rough extrapolation from this smoke run: about 21 minutes and 37 GB for 45,000 clip features,
about 10 minutes and 4.7 GB for the available 81.3 hours of MLS, and roughly 0.6 GB for prepared
augmentation audio. These estimates exclude input audio, can vary with clip lengths and disk speed,
and are not a guarantee of peak memory for a full run.

## Sources and licenses

License details below describe the cited source data or model cards, not a legal clearance for a
trained model. Check the original terms, base-model rights, individual recordings and redistribution
conditions before use. Some ready-made negatives include non-commercial-only material.

* Spanish MLS: [Multilingual LibriSpeech](https://www.openslr.org/94/), CC BY 4.0.
* AudioSet: [AudioSet](https://research.google.com/audioset/); underlying YouTube recordings have
  individual rights and terms, and the local parquet has no verified blanket audio license.
* FMA: [Free Music Archive dataset](https://github.com/mdeff/fma); licenses vary by track, including
  Creative Commons variants with non-commercial restrictions. Check each track's metadata.
* Room responses: notebook source [MIT environmental impulse responses](https://huggingface.co/datasets/davidscripka/MIT_environmental_impulse_responses);
  the local files have no license metadata, so their license and redistribution rights remain unverified.
* Ready-made microWakeWord negative features: [source](https://huggingface.co/datasets/kahrendt/microwakeword);
  mixed upstream sources, including WHAM! non-commercial data. Treat as non-commercial until each
  source is checked. These files are not produced or consumed by the commands above.
* LibriTTS-R English generator: [piper-sample-generator v2.0.0](https://github.com/rhasspy/piper-sample-generator/releases/tag/v2.0.0),
  trained from LibriTTS-R; verify checkpoint and underlying LibriTTS-R terms before use.
* Spanish Piper voice dataset licenses from the local model cards: `daniela` CC BY-SA 4.0;
  `carlfm` public domain; `davefx` CC0; `sharvard` CC BY 3.0; `ald-medium` Unlicense;
  `claude` Apache-2.0. `ald-x_low` is trained on synthetic `ald-medium` speech and Tatoeba
  sentences; its card states no license, so sentence and model terms need separate review.
  These are dataset-card statements, not necessarily licenses for each model or base model.
