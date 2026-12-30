# Optional Kokoro Wyoming sidecar

This standalone user service listens only on `127.0.0.1:10210`. It synthesizes `em_alex` locally in Spanish at 24 kHz mono PCM16; `en_US-lessac-medium` and `es_ES-davefx-medium` are forwarded to the existing Piper service on `127.0.0.1:10200`. Other voice names are rejected and never forwarded for download. It does not replace or alter the Piper installer.

The unit disables swap and prioritizes CPU for prompt speech responses; the swap setting requires the user manager's memory controller (enabled by default with systemd on cgroup v2) and is ignored without it.

Provision `%h/.local/share/nova-speech/kokoro/` with `nova-kokoro.py`, an `env` virtual environment containing `kokoro-onnx==0.6.1`, and these exact model files from the `thewh1teagle/kokoro-onnx` GitHub release `model-files-v1.0`. Verify SHA-256 before use:

| File | SHA-256 |
| --- | --- |
| `kokoro-v1.0.int8.onnx` | `6e742170d309016e5891a994e1ce1559c702a2ccd0075e67ef7157974f6406cb` |
| `voices-v1.0.bin` | `bca610b8308e8d99f32e6fe4197e7ec01679264efed0cac9140fe9c29f1fbf7d` |

Install `nova-kokoro.service` into the user's systemd unit directory, reload systemd, and start or enable it explicitly. Configure core's Wyoming TTS endpoint as `tcp://127.0.0.1:10210` and map Spanish to `em_alex` in `speech.json`; retain the existing output rate. Replies use this single Spanish voice regardless of their text. Gentle Shell's `persona.json` only changes the wording, not the voice. Existing English voice entries remain compatible but are not selected for replies.

```json
{"tts":{"endpoint":"tcp://127.0.0.1:10210","voices":{"es":"em_alex"}}}
```

Restart core to apply its configuration. To roll back, restore the previous endpoint and voice mapping and stop the optional unit.

Each request is limited to 2,000 characters. The first piece is at most 45 characters, except that a request of at most 60 characters stays whole if splitting would leave a tail shorter than 12 characters. It prefers a clause mark after at least 12 characters, then whitespace, avoiding short function words at the end. Subsequent pieces are at most 90 characters until at least 60 characters have been emitted. Later pieces are at most 180 characters, grouped at sentence boundaries; a fragment under 24 characters is joined to the next sentence. Longer sentences split at a clause boundary, then whitespace, or finally within an unbroken token; pieces are concatenated without an additional pause and no text is discarded. At most four workers are connected and one model inference runs at a time. A queued inference waits at most 180 seconds; each actual inference has a separate 60-second watchdog. A watchdog expiry terminates the whole sidecar with failure so systemd can restart it; active requests fail and must be retried by their callers. Sending to a paced client has a separate 120-second socket timeout. Static error diagnostics never include text, audio, or exception contents. Actual first-audio latency, timeouts and model compatibility must be verified on the deployment host.
