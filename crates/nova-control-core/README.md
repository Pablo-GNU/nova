# nova-control-core

## Certificate renewal

Paired controls automatically request renewal on connection and periodically while
connected. A renewed certificate is staged without interrupting the session and is
promoted only after a later connection accepts it. A refused pending certificate is kept and set aside in memory while the previous certificate remains valid, and a replacement is requested after the retry delay. If the old certificate expires first, the kept certificate is tried again; network failures retain it.
Deploy core support for renewal first. Equipment offline until its certificate
expires must be paired again.

## Secrets API

`secret_list`, `secret_upsert` and `secret_delete` manage write-only secrets on cores negotiating minor 13 or later; `subscribe_secrets` observes capability and snapshot changes. Upserts are never replayed after reconnect.

## Voice API

Voice requires negotiated protocol minor 9 or later. `listen_start` requests a
PCM16, 16 kHz mono stream; `send_audio` sends 20 ms frames and returns the next
sequence number. Each call accepts at most one second (16,000 samples); larger calls return
`ClientError::InvalidInput` locally. Callers should send 20 ms chunks. `listen_cancel`, `speak_cancel`, and `speak_done` control
streams. These three commands and `set_voice` are fire-and-forget: they succeed once
written, and a correlated core error arrives as `VoiceEvent::VoiceRejected`, carrying
`command` (`VoiceCommandKind`) and `stream_id` (`None` for `SetVoice`). Only the
16 most recent outstanding command references are tracked; unmatched core errors are logged
with a rate limit and are not delivered to voice subscribers. Enqueue and write-ack waits
end on disconnect, but remain open for a healthy slow writer; a write already in progress
may still complete after disconnect. `subscribe_voice` receives `VoiceEvent::ListenEnded` with the
stream ID and wire reason (`limit`, `cancelled`, `error`, or `unknown`), final
transcripts, and speech start, audio, and end events; lagging subscribers can miss events. The ESP client can mirror
the same protocol without additional codecs.

Rust backend for nova-control without a Tauri dependency. `state_path` resolves a
platform-specific state path. `fingerprint` creates or loads the control identity;
`status` reads its durable state. `pair` announces a control identity through a
callback containing its fingerprint and listener endpoint, then waits for a verified
binding. `pair_with_timeout` optionally limits the overall wait; listener termination
before approval and deadline expiry return errors. The callback provides the endpoint for `nova node add`; approve the control
with `nova node approve <id> --role control`. Pairing uses nova-pair's directory lock,
identity and bound-state storage.

`reset` matches nova-client: an unbound identity is retained unchanged, while a bound
identity is rotated and its binding removed. In either case status is `Pending`.
`ControlClient::connect` starts a reconnecting control link. `connect_with_alternative` accepts an optional validated `host:port` appended after the signed bundle's ordered addresses; it uses the same pinned CA and normal TLS host-name verification. Its attention API lists
and resolves items and broadcasts push notifications; each connection also emits a
synthetic change with fresh counts. `connection_state` watches link status and
requests return typed offline, timeout, invalid-input, core, or protocol errors. Core error codes are
wire strings, including the client-side `refused` fallback. `ask` returns a
stream of tool, text, final, and error events. Dropping an unfinished stream attempts a
non-blocking cancellation; with pre-minor-6 cores the client disconnects instead. A full
cancellation queue can prevent the best-effort cancellation. `ask_with_turns` retains the
optional turn ID on each reply; an accepted turn first produces an empty `Delta` with its ID (a no-op). The client deadline covers submission and acceptance, but not the accepted turn's queue wait. Once execution emits a delta or tool event, each subsequent receive has the requested timeout plus 15 seconds; a client timeout includes the known turn ID. `subscribe_turns` receives the shared minor-8 turn
stream (lagging subscribers can miss events). `cancel_turn` queues a best-effort
cancellation by turn ID for minor-8 cores; older cores ignore it. The `session_*` methods expose typed
session operations and `Answer` represents question responses. `conversation_history()` explicitly fetches the active history and turn watermark; `subscribe_conversation()` receives validated conversation-change pushes (lagging receivers may miss events). Neither is invoked automatically on reconnect. `brain_options_get()` returns live model options, including an optional `fallback` note; `brain_model_set(provider, model, level)` applies a model after the current reply and returns the actual applied selection; `subscribe_brain_model()` receives minor-11 model-change pushes. Call `brain_model_set("", "", "off")` to clear the persisted choice, even when the brain is unavailable. `settings_get()` reads the core-wide persona; `settings_set(persona)` sets `gentleman` or `neutral`; `subscribe_settings()` receives validated minor-8 change pushes. Lagging receivers may miss changes.
