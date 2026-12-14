# nova-proto

Wire protocol for nova (design: `docs/design/phase-1.md` §6).

Envelope, one JSON object per WebSocket text frame or per line (Unix socket, stdio):

```json
{"v":1,"id":"<ULID>","node":"win-desktop/wsl","type":"exec.request","ref":null,"payload":{}}
```

- `v`: protocol version (only `1`); other values decode to `ProtoError::UnsupportedVersion`.
- `ref`: id of the request answered/streamed for, else `null`.
- `type`/`payload`: `Message` variants (`hello`, `hello_ack`, `heartbeat`, `inventory.report`, `exec.*`, `fs.*`, `error`).
- `encode_frame`/`decode_frame` (no newline), `encode_line`/`decode_line` (one trailing `\n`).
- Binary data is base64 text. Ids are opaque strings; this crate does not generate ULIDs.
- Unknown fields are rejected (`ProtoError::Malformed`) in the envelope and in every payload.
- `decode_line` accepts one optional trailing `\n` or `\r\n`; any other `\n`/`\r` is `ProtoError::Framing`.
- Permission bits are `unix_mode` (`FsWrite`, `FsMkdir`, `FsEntry`); `None` = platform default/umask, ignored on Windows.
- `OFFLINE_MISSED_HEARTBEATS` (3) next to `PROTOCOL_VERSION`; the interval comes from `hello_ack`.
- `error` payload `ref` mirrors the envelope `ref`, which is authoritative.
