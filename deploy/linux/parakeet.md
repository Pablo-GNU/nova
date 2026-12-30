# Optional Parakeet Wyoming sidecar

This optional CPU service provides Spanish speech recognition on loopback `127.0.0.1:10310`. It does not replace the Whisper installation. It accepts mono 16 kHz PCM16LE, up to 30 seconds; language detection is automatic. No software amplification is applied.

The unit disables swap and prioritizes CPU for prompt speech responses; the swap setting requires the user manager's memory controller (enabled by default with systemd on cgroup v2) and is ignored without it.

## Provision

As the core user, from the checkout, provision a Python environment and the four model files. The pinned direct package versions below are not hashes of Python packages; their transitive dependencies are not locked. The model revision and each file are pinned and must be verified before use. This requires network access at provisioning time only. `numpy==2.6.0` and the other pins must be available for your Python and platform; if a pin cannot be installed, do not silently substitute a version.

```sh
BASE="$HOME/.local/share/nova-speech/parakeet"
mkdir -p "$BASE/model" "$HOME/.config/systemd/user"
python3 -m venv "$BASE/env"
"$BASE/env/bin/python" -m pip install 'onnx-asr[cpu,hub]==0.13.0' 'onnxruntime==1.32.0' 'numpy==2.6.0'
REV=14bad591109f9512ad41f964d38c55b3c5d4a67e
for file in config.json decoder_joint-model.int8.onnx encoder-model.int8.onnx vocab.txt; do
  curl -fL "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/$REV/$file" -o "$BASE/model/$file" || exit 1
done
(cd "$BASE/model" && sha256sum -c <<'HASHES'
eaab520009b972fb278a2ecdadb80661031aac7d14cda8b23b6a89eefe1ddd1c  config.json
4a4a463225c6fb65618ce2d26b4a38e825a372a170b7dcbc1cd23a3e6d6dc5b0  decoder_joint-model.int8.onnx
9aae7296cc0207f48dab8f983a8a359ec21cf7bdc224d0e70af1a817681cc441  encoder-model.int8.onnx
d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d  vocab.txt
HASHES
) || exit 1
cp deploy/linux/nova-parakeet.py "$BASE/nova-parakeet.py"
cp deploy/linux/nova-parakeet.service "$HOME/.config/systemd/user/"
systemctl --user daemon-reload
systemctl --user enable --now nova-parakeet.service
```

The onnx-asr 0.13.0 loader accepts the local directory as its second `path` argument; its resolver uses offline mode when that directory exists. The adapter additionally forces `HF_HUB_OFFLINE=1` before importing onnx-asr and requires all four files before loading. It warms with one second of silence before listening. The adapter checks file presence at runtime, not hashes; verify hashes during provisioning and after any file change.

Add or merge this entry into core's `speech.json`, preserving other entries:

```json
{"stt":{"endpoint":"tcp://127.0.0.1:10310"}}
```

Restart core to apply it. For rollback, remove only the `stt` entry and restart core; the existing Whisper installation remains in place. Stop and disable the optional unit with `systemctl --user disable --now nova-parakeet.service` if no longer needed.

Four connections are allowed, with one inference at a time. Requests have a 60-second absolute receive deadline from acceptance through `audio-stop` and a separate socket inactivity timeout; empty audio chunks are rejected. The request deadline excludes time in the inference queue and inference itself. The queue also has a timeout; an inference watchdog exits the process for systemd to restart. `NOVA_PARAKEET_REQUEST_TIMEOUT` can override the receive deadline in seconds. Errors use static messages without audio, transcript or exception contents. Inspect `journalctl --user -u nova-parakeet.service -b` for diagnostics.

## Evidence and licence

On the deployment i5-8500, 100 synthetic Spanish clips averaging about 3.2 seconds across quiet, noisy and reverberant conditions: Whisper small int8 beam 1 had 1.41 s median latency and 15.0% word errors; Parakeet TDT 0.6b v3 int8 had 0.30 s median, 12.3% word errors and about 1.5 GB RSS. These are synthetic voices, not evidence of performance for real speakers or all acoustic conditions. Validate on the deployment host with real voices.

NVIDIA's [Parakeet TDT 0.6B v3 model](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) and [istupakov's ONNX conversion](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx) are CC BY 4.0; retain attribution and follow the [licence](https://creativecommons.org/licenses/by/4.0/legalcode.en). The conversion is a modification of NVIDIA's model. [onnx-asr](https://github.com/istupakov/onnx-asr) is MIT licensed. See [third-party notices](../../THIRD_PARTY.md).
