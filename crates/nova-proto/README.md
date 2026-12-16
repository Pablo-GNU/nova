# nova-proto

Wire protocol for nova (design: `docs/design/phase-1.md` §6, §6.2.1 (D16); `docs/design/nova-control.md` §5).

Envelope, one JSON object per WebSocket text frame or per line (Unix socket, stdio):

```json
{"v":1,"id":"<ULID>","node":"win-desktop/wsl","type":"exec.request","ref":null,"payload":{}}
```

- `v`: protocol **major** (only `1`); other values decode to `ProtoError::UnsupportedVersion`. `PROTOCOL_MINOR` is `6` (wire 1.6); `hello.protocol_minor` is the sender's highest minor and `hello_ack.accepted_minor` is `min(both)`. Both fields are omitted from the wire when `0` and default to `0` when absent (phase-1 peers).
- `ref`: id of the request answered/streamed for, else `null`.
- `type`/`payload`: `Message` variants (`hello`, `hello_ack`, `heartbeat`, `inventory.report`, `exec.*`, `fs.*`, `error`). Any other `type` decodes to `Message::Unknown` keeping the raw type string and payload.
- Optional envelope `crit`: payload fields the receiver must understand; `Envelope::unsupported_crit()` lists those it does not (non-empty = answer `error: unsupported`, do nothing). Prefer the single gate below.
- `encode_frame`/`decode_frame` (no newline), `encode_line`/`decode_line` (one trailing `\n`). **These two decoders are the only way to decode**: `Envelope` and `Message` do not implement `Deserialize` (a private type does the work), so serde cannot bypass the checks. Any key repeated at the envelope top level or the payload top level (any message kind, including unknown ones) is `ProtoError::Malformed` instead of silently taking the last value; nested objects are not checked.
- Binary data is base64 text. Ids are opaque strings; this crate does not generate ULIDs.
- `FsEntryKind`: `file`, `dir`, `symlink`, `other`, plus the special types `socket`, `fifo`, `block_device`, `char_device`. `nova-client` fills them from file metadata (e.g. `std::os::unix::fs::FileTypeExt` on Unix); on Windows they are not produced. The protocol never guesses from names or extensions. Anything else decodes to `Unknown`.
- Tolerant parsing: unknown fields are ignored in the envelope and in every payload; unknown enum values map to an `Unknown` variant (`ErrorCode`, `StreamKind`, `WriteMode`, `FsEntryKind`, `ExecCommand`). `Role` (`node`, `control`) has no fallback: authority fails closed.
- `hello` adds optional `app` and `capabilities` (I/O only, never authority); `hello_ack` adds `features` and `limits`. All optional, so phase-1 peers stay valid.
- **Fail-closed gate:** `Envelope::refusal() -> Option<ErrorCode>` returns `Some(ErrorCode::Unsupported)` when `unsupported_crit()` is non-empty, the message is `Message::Unknown`, or a behavior-changing nested value is unknown: `ExecCommand::Unknown` (in `exec.request`) or `WriteMode::Unknown` (`fs.write`). Unknowns that only describe output to display are **not** refused: `StreamKind::Unknown` (`exec.stream`) and `FsEntryKind::Unknown` entries in an `fs.result` listing (shown as unknown, the other entries intact). An `error` message is **never** refused (not for unknown `crit`, not for `ErrorCode::Unknown`): it only reports a failure and dropping it would hide it. Tolerant decoding never makes a message safe to act on: core dispatch (T4) and client dispatch (T6) **must call `refusal()` on every received envelope before acting, and before `ExecRequest::resolve_limits`**, and answer `error: unsupported` when it returns `Some`.
- Error codes: `not_found`, `denied`, `timeout`, `offline`, `invalid`, `already_bound`, `internal`, plus `unsupported`, `busy`, `rate_limited`, `limit`, `unauthorized`.
- Safety limits are validated explicitly, not by field rejection: `ExecRequest::resolve_limits(&NodeLimits)` treats absent/`null` as the node default, `0` as `invalid` (`LimitError::Zero`), and clamps to the node ceiling; a misspelled key is ignored, so the default applies, never unlimited.  `LimitError::Zero` is an invalid request (`invalid`); `LimitError::ZeroPolicy` is invalid local policy (`internal`).
- Binary frames (WebSocket binary messages): `encode_binary_frame`/`decode_binary_frame`, header `kind u8, flags u8, stream_id u32, seq u32` big endian (10 bytes), whole frame `<= max_frame_bytes` (`DEFAULT_MAX_FRAME_BYTES` = 4096). Kinds `0x01` audio, `0x02` blob; other kinds decode as `FrameKind::Unknown` (drop them) and cannot be encoded; flag bit0 is `LAST`, other bits are ignored.
- `decode_line` accepts one optional trailing `\n` or `\r\n`; any other `\n`/`\r` is `ProtoError::Framing`.
- `FsWrite.last` defaults to true when absent; `transfer` identifies the first envelope on subsequent chunks. Chunked writes require negotiated minor 1 or higher; peers with accepted minor 0 must only receive single-envelope writes. The node stages chunks and publishes only the last, as described in design §6.2.
- `exec.stdin.eof` defaults to false and closes stdin after its chunk when true. `exec.result.timed_out` and `cancelled` default to false; `signal` retains the actual termination signal. False values are omitted; these fields are wire minor 1.
- Wire minor 2 adds node requests `fs.stat` (`{ "path": "/a" }`) and `inventory.request` (`{}`). A stat reply is `fs.stat.result` (`{ "kind": "file", "size": 3, "mtime_ms": 42, "unix_mode": 420, "readonly": false }`); inventory replies use the existing `inventory.report`. Both replies set the envelope `ref` to the request id. Stat kinds and metadata follow `FsEntry`; unknown kinds are display-only. Older peers answer unknown requests with `unsupported`.
- Wire minor 3 adds core→node session requests and node→core results (result envelope `ref` names the request):
  - `session.list` `{}` → `session.list.result` `{"sessions":[{"id":"s","title":"t","cwd":"/tmp","state":"idle","since":42}]}`.
  - `session.open` `{"cwd":"/tmp","title":"t","prompt":"hello"}` → `session.open.result` `{"session":"s"}`; title and prompt are optional.
  - `session.send` `{"session":"s","message":"hello"}` → `session.send.result` `{"accepted":true}`.
  - `session.read` `{"session":"s","since_seq":1,"max":5}` → `session.read.result` `{"state":"waiting","seq":2,"records":[{"seq":2,"record":{"type":"event"}}],"questions":[{"id":"q"}]}`; since_seq and max are optional. Records and questions are arbitrary JSON objects, subject to envelope limits.
  - `session.answer` `{"session":"s","question":"q","confirmed":false}` → `session.answer.result` `{"ok":true}`; exactly one of confirmed, value or cancelled is required.
  - `session.close` `{"session":"s"}` → `session.close.result` `{"ok":true}`. Empty cwd or session identifiers are invalid. Older peers answer unknown requests with `unsupported`.
- Wire minor 4 adds unsolicited node→core `attention.event` `{"session":"s","kind":"needs_you","title":"t","cwd":"/tmp","since":42,"detail":"question","question_id":"q"}`. Kinds are `needs_you`, `failed`, `finished`, `notice`, `cleared`; unknown kinds are malformed. Detail and question_id are optional; detail is limited to 16,384 UTF-8 bytes and session must not be empty.
- Wire minor 5 adds control→core `control.text.input` (`text`, optional `timeout_secs` 1–1800); text is nonempty and at most 48 KiB. Core→control `control.text.reply` streams `ref` (input envelope id), `kind` (`delta`, `tool`, `final`, `error`), and optional `text`, `tool`, `aborted`, `code`, `message`.
- Wire minor 6 adds control→core `control.text.cancel` (`ref`: nonempty input envelope id); unknown refs are ignored. It produces no separate reply.
- Control attention: `control.attention.list` (optional `all`) → `control.attention.list.result` (`items`, `counts`); `control.attention.resolve` (`attention_id`, optional `note`, `dismiss`) → `control.attention.resolve.result` (`ok`); `control.attention.changed` pushes `counts` and optional `item`. Counts describe open items. Items mirror the operator attention list.
- Control sessions: `control.session.list`, `open`, `send`, `read`, `answer`, `close` add `node` to the corresponding node request; each matching `.result` uses the existing node result shape. Result envelope `ref` identifies the request.
- Permission bits are `unix_mode` (`FsWrite`, `FsMkdir`, `FsEntry`); `None` = platform default/umask, ignored on Windows.
- `OFFLINE_MISSED_HEARTBEATS` (3) next to `PROTOCOL_VERSION`; the interval comes from `hello_ack`.
- `error` payload `ref` mirrors the envelope `ref`, which is authoritative.
