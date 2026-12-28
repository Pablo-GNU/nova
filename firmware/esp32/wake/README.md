# Wake-word data preparation

## Single-phrase reuse run

Only **oye Nova** is positive. Run these commands from the repository root, in order,
when ready; none has been run as part of this change. They need the existing accepted
`target/wake/run/full/clips` and `target/wake/run/oye-extra/clips`, the prepared venv,
augmentation WAVs in
`target/wake/run/aug`, MLS parquet in `target/wake/data/mls`, and the microWakeWord
negative features described below. The destination must not already exist. Reuse requires
source and destination on the same filesystem. Wait for generation to finish before reuse;
otherwise only the clips present during scanning will be included. A reused run does not support
`generate.py --resume`; generate separately instead. Do not modify hard-linked WAVs in place.

```sh
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 target/wake/venv/bin/python firmware/esp32/wake/reuse.py --from target/wake/run/full target/wake/run/oye-extra --to target/wake/run/oye
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 target/wake/venv/bin/python firmware/esp32/wake/features.py clips --run target/wake/run/oye
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 target/wake/venv/bin/python firmware/esp32/wake/features.py speech --run target/wake/run/oye
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 target/wake/venv/bin/python firmware/esp32/wake/features.py verify --run target/wake/run/oye
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 target/wake/venv/bin/python firmware/esp32/wake/train.py --run target/wake/run/oye --steps 10000,5000 --learning-rates 0.001,0.0003 --batch-size 64 --seed 42 --ambient-seconds 1800 --experiment wake
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 target/wake/venv/bin/python firmware/esp32/wake/evaluate.py --run target/wake/run/oye --model target/wake/run/oye/trained_models/wake/tflite_stream_state_internal_quant/stream_state_internal_quant.tflite --output target/wake/run/oye/evaluation.json
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 target/wake/venv/bin/python firmware/esp32/wake/evaluate.py --run target/wake/run/oye --compare target/wake/run/oye/trained_models/wake/tflite_stream_state_internal_quant/stream_state_internal_quant.tflite firmware/esp32/components/wake/model/wake.tflite --faph-limit 0.2 --output target/wake/run/oye/comparison.json
```

Optional real 16 kHz mono PCM16 recordings belong outside git in
`target/wake/recordings`: `<speaker>_oye-nova_<distance>_<n>.wav` is positive and
`<speaker>_other_<distance>_<n>.wav` negative. Add `--recordings target/wake/recordings`
to `features.py clips` before running it and to evaluation. Assignment is deterministic per
filename; only testing recordings are evaluated and they never enter training. Keep filenames
stable and don't duplicate audio under different names. Evaluation needs MLS testing parquet;
comparison uses the same held-out MLS input and selects each model at the same FAPH limit, not
necessarily identical achieved FAPH. Comparison checks fingerprints of the negative WAVs and
actual MLS PCM so a changed input cannot silently produce a comparison. Each report also gives
recall and near-miss rates at the
board's raw-byte cutoff 200 and five-output window, independent of `--window`; this uses the
model's raw output bytes, not its dequantized probability scale. The firmware additionally
requires its model tensor types and quantization to match `model.cc`. Short test durations cannot
establish a reliable rate.

The sections below describe the older multi-phrase experiments; their historical commands and
measurements are not the single-phrase workflow above.

The commands below generate synthetic audio, features and a wake-word model.
Run from the repository root with the prepared `target/wake/tts`, `src/psg`, `voices`,
and `models` inputs. The English checkpoint must match the pinned official release SHA-256;
loading uses PyTorch weights-only mode and a restricted explicit allowlist. Do not replace
this with unrestricted pickle loading. The Spanish ONNX voices and the checkpoint configuration
are read in place. No downloaded data is modified.

```sh
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 PYTHONPATH="$PWD/target/wake/src/psg" OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 MKL_NUM_THREADS=2 XDG_CACHE_HOME="$PWD/target/wake/run/example/cache" target/wake/tts/bin/python firmware/esp32/wake/generate.py --positive 360 --near-miss 150 --seed 42 --output target/wake/run/example --device cpu
```

Output must be inside `target/wake/run`. Use `--resume` with the same counts and seed to continue;
valid clips are kept, damaged clips are regenerated, and incomplete `.partial` files are ignored.
`--max-new 100` bounds each invocation and can be repeated with `--resume`. WAVs and progress
metadata are written atomically. Random choices and speaker assignment are derived from seed and
clip index, and each ONNX voice session is seeded per clip; exact output also depends on the
installed runtime. Existing `try2` clips predate this per-clip session change. CPU is the default;
do not use `--device cuda` while the host GPU issue is investigated.

Sources are Spanish Piper (35%), other-language Piper with Spanish-like phonemes (30%), and the
LibriTTS generator (35%). Clip names retain phrase, source and voice/speaker. Splits are by voice
or LibriTTS speaker; multiple qualities of one voice stay together. The generator uses a single
LibriTTS speaker per clip. Audio is 16 kHz mono PCM16 with randomized synthesis and speed/pitch;
rejections and CPU timing are reported. Counts are accepted clips.

The 27 checked listening examples are in `target/wake/run/try2/listen/`. Run the CPU-only checker
on a fresh report path, optionally selecting the listening examples:

```sh
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 HF_HOME="$PWD/target/wake/hf" HF_HUB_OFFLINE=1 XDG_CACHE_HOME="$PWD/target/wake/run/try2/cache" OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 MKL_NUM_THREADS=2 target/wake/stt/bin/python firmware/esp32/wake/check_clips.py --run target/wake/run/try2 --count 20 --select-listen --resume
```

The checker uses locally cached faster-whisper large-v3-turbo, Spanish, CPU int8 and two threads.
It saves results after each transcript; `--phrase`, `--source`, and `--report` permit bounded runs.
Its permissive edit-distance measure is a screening proxy, not evidence that a clip sounds right.
Listen manually before full generation.

For later real recordings, use `<speaker>_<phrase>_<distance>_<n>.wav` with phrase tokens
`hola-nova`, `hey-nova`, and `oye-nova`, for example `speaker1_oye-nova_2m_1.wav`. The generator's
clip names are a separate format. These recordings must be 16 kHz mono PCM16.

Full generation (45,000 clips; run later):

```sh
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 PYTHONPATH="$PWD/target/wake/src/psg" OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 MKL_NUM_THREADS=2 XDG_CACHE_HOME="$PWD/target/wake/run/full-pronunciation/cache" target/wake/tts/bin/python firmware/esp32/wake/generate.py --positive 30000 --near-miss 15000 --seed 42 --output target/wake/run/full-pronunciation --device cpu
```

The 510-clip CPU smoke measured about 49, 35 and 110 process CPU seconds per 1,000 Spanish,
romance and LibriTTS clips respectively, excluding startup and some retries from earlier resumed
chunks. A subsequent 20-clip benchmark using per-clip ONNX sessions measured approximately 302,
273 and 122 CPU seconds per 1,000 clips respectively; this small sample suggests roughly 2 hours
53 minutes of aggregate CPU for 45,000 clips, not a wall-clock estimate. `evaluate.py` accepts
`spanish`, `romance`, and `libritts` source labels.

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

## Training and evaluation

`train.py` uses the notebook's mixednet, stride 3, the duration from `clip_info.json`, and a higher
penalty for near misses. GPU memory growth is enabled. Every 1,000 steps it evaluates up to 1,800
seconds from each validation-ambient provider, selecting the lowest cutoff in 0.50–0.99 with at
most 0.5 false activations/hour and maximizing recall at that point. A five-score mean and 0.75 s
refractory period are used. If no cutoff meets the limit, 0.99 is used and `selection.json` marks
the model unqualified; conversion still runs. This nonstreaming validation is a selection proxy,
not proof of streaming quality. Short samples cannot establish a reliable false-activation rate.
Conversion aligns calibration frames to complete strides; without TensorBoard, scalar summaries
are disabled. Use `--resume` to restore a checkpoint, noting that phase lengths start again.

Smoke commands (choose a fresh experiment and output name before repeating):

```sh
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 XDG_CACHE_HOME="$PWD/target/wake/run/finished/cache" CUDA_CACHE_PATH="$PWD/target/wake/run/finished/cache/cuda" OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/train.py --run target/wake/run/finished --experiment smoke3 --steps 1000 --batch-size 64 --seed 42
PYTHONDONTWRITEBYTECODE=1 XDG_CACHE_HOME="$PWD/target/wake/run/finished/cache" TF_FORCE_GPU_ALLOW_GROWTH=true CUDA_VISIBLE_DEVICES=-1 OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/evaluate.py --model target/wake/run/finished/trained_models/smoke3/tflite_stream_state_internal_quant/stream_state_internal_quant.tflite --run target/wake/run/finished --ambient-hours 0.2 --output target/wake/run/finished/evaluation_smoke3.json
```

The evaluator resets model state between clips, warms with one second of silence, and retains
state while concatenating MLS test utterances. It streams 500 ms after each clip or recording to
capture delayed detections as the always-listening board would; this tail is silent unless SNR
noise is mixed in. Ambient audio and long WAVs have no added tail. It excludes transcripts
containing a wake phrase.
It reports a cutoff table and JSON, including recall per phrase/source and near-miss triggers.
`--ambient-wavs DIR` adds long WAVs; `--recordings DIR` reports by speaker, phrase and distance;
`--snr 10,5,0` mixes positives with prepared AudioSet/FMA noise using `--seed`. The recommended
point uses MLS FAPH; optional long-WAV FAPH is reported separately. Do not request noise mixing
while the augmentation directory is being written. The output must be a new file
inside the run. The agreement check compares 20 clips against microWakeWord's streaming inference;
the upstream helper divides output by 255 whereas this evaluator uses the model's output scale.

The smoke model was marked unqualified and the held-out 0.2-hour evaluation did not meet the
0.5/hour limit. **Smoke figures only prove plumbing, not quality or deployment readiness.**

After background preparation finishes and the samples are approved, the proposed full schedule is:

```sh
CUDA_VISIBLE_DEVICES=-1 PYTHONDONTWRITEBYTECODE=1 XDG_CACHE_HOME="$PWD/target/wake/run/full/cache" CUDA_CACHE_PATH="$PWD/target/wake/run/full/cache/cuda" OMP_NUM_THREADS=2 OPENBLAS_NUM_THREADS=2 target/wake/venv/bin/python firmware/esp32/wake/train.py --run target/wake/run/full --steps 10000,5000 --learning-rates 0.001,0.0003 --batch-size 64 --seed 42 --ambient-seconds 1800
```

The earlier GPU smoke is not a valid CPU timing estimate. The long run has not been launched;
measure a CPU-only training run before estimating its duration.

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
  source is checked. These files are not produced by the commands above; the saved `wake_v1`
  training configuration used them as negative features.
* LibriTTS-R English generator: [piper-sample-generator v2.0.0](https://github.com/rhasspy/piper-sample-generator/releases/tag/v2.0.0),
  trained from LibriTTS-R; verify checkpoint and underlying LibriTTS-R terms before use.
* Spanish Piper voice dataset licenses from the local model cards: `daniela` CC BY-SA 4.0;
  `carlfm` public domain; `davefx` CC0; `sharvard` CC BY 3.0; `ald-medium` Unlicense;
  `claude` Apache-2.0. `ald-x_low` is trained on synthetic `ald-medium` speech and Tatoeba
  sentences; its card states no license, so sentence and model terms need separate review.
  These are dataset-card statements, not necessarily licenses for each model or base model.
* Added Piper voice datasets, according to their model cards: Catalan `upc_ona` (both qualities)
  and `upc_pau`: CC BY-SA 3.0 ES; Greek `joy`: CC BY-NC 4.0 (non-commercial), and both
  `rapunzelina` qualities: CC0; Italian `paola`: CC0, `serena`: CC BY 4.0, `riccardo`: card says
  to consult the M-AILABS source URL (terms unverified); Brazilian Portuguese `cadu`, `faber`,
  and `jeff`: CC0, `edresson`: CC BY 4.0; Portugal Portuguese `tugão`: CC0; Romanian `mihai`:
  CC0. Model/base-model rights may differ. None was excluded as forbidding personal use.
