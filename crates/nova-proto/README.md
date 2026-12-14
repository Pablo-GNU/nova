# nova-proto

Wire protocol for nova (design: `docs/design/phase-1.md` §6, §6.2.1 (D16); `docs/design/nova-control.md` §5).

Envelope, one JSON object per WebSocket text frame or per line (Unix socket, stdio):

```json
{"v":1,"id":"<ULID>","node":"win-desktop/wsl","type":"exec.request","ref":null,"payload":{}}
```

- `v`: protocol **major** (only `1`); other values decode to `ProtoError::UnsupportedVersion`. `PROTOCOL_MINOR` is `0` (wire 1.0); `hello.protocol_minor` is the sender's highest minor and `hello_ack.accepted_minor` is `min(both)`.
- `ref`: id of the request answered/streamed for, else `null`.
- `type`/`payload`: `Message` variants (`hello`, `hello_ack`, `heartbeat`, `inventory.report`, `exec.*`, `fs.*`, `error`). Any other `type` (including the `control.*` kinds, not defined in phase 1) decodes to `Message::Unknown` keeping the raw type string and payload.
- Optional envelope `crit`: payload fields the receiver must understand; `Envelope::unsupported_crit()` lists those it does not (non-empty = answer `error: unsupported`, do nothing).
- `encode_frame`/`decode_frame` (no newline), `encode_line`/`decode_line` (one trailing `\n`).
- Binary data is base64 text. Ids are opaque strings; this crate does not generate ULIDs.
- Tolerant parsing: unknown fields are ignored in the envelope and in every payload; unknown enum values map to an `Unknown` variant (`ErrorCode`, `StreamKind`, `WriteMode`, `FsEntryKind`, `ExecCommand`). `Role` (`node`, `control`) has no fallback: authority fails closed.
- `hello` adds optional `app` and `capabilities` (I/O only, never authority); `hello_ack` adds `features` and `limits`. All optional, so phase-1 peers stay valid.
- Error codes: `not_found`, `denied`, `timeout`, `offline`, `invalid`, `already_bound`, `internal`, plus `unsupported`, `busy`, `rate_limited`, `limit`, `unauthorized`.
- Safety limits are validated explicitly, not by field rejection: `ExecRequest::resolve_limits(&NodeLimits)` treats absent/`null` as the node default, `0` as `invalid` (`LimitError::Zero`), and clamps to the node ceiling; a misspelled key is ignored, so the default applies, never unlimited.
- Binary frames (WebSocket binary messages): `encode_binary_frame`/`decode_binary_frame`, header `kind u8, flags u8, stream_id u32, seq u32` big endian (10 bytes), whole frame `<= max_frame_bytes` (`DEFAULT_MAX_FRAME_BYTES` = 4096). Kinds `0x01` audio, `0x02` blob; other kinds decode as `FrameKind::Unknown` (drop them) and cannot be encoded; flag bit0 is `LAST`, other bits are ignored.
- `decode_line` accepts one optional trailing `\n` or `\r\n`; any other `\n`/`\r` is `ProtoError::Framing`.
- Permission bits are `unix_mode` (`FsWrite`, `FsMkdir`, `FsEntry`); `None` = platform default/umask, ignored on Windows.
- `OFFLINE_MISSED_HEARTBEATS` (3) next to `PROTOCOL_VERSION`; the interval comes from `hello_ack`.
- `error` payload `ref` mirrors the envelope `ref`, which is authoritative.
