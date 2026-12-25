# Wake-word generation

This continuation generates synthetic training audio only; it does not train a model.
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
a model-quality measurement. Source-voice and dataset licenses still require review before using
any resulting model, including non-commercial restrictions where applicable.
