# nova-link

Reusable connection layer for nova-core, nova-client and nova-control (design `docs/design/phase-1.md` §3, §6, §6.3;
`docs/design/nova-control.md` §5). `#![forbid(unsafe_code)]`. Depends on `nova-proto` and `nova-pki` only (no nova-core).
Out of scope here: offline bookkeeping and TTL queue (T4b), pairing (T5), exec/fs execution (T6).

## Transports (one `Session`, same envelope)

| Transport | Framing | Peer identity |
|-----------|---------|---------------|
| WebSocket over CNSA mTLS (`Acceptor::accept`, `Dialer::connect`) | text = JSON envelope (`decode_frame`), binary = `nova-proto` frame | `nova_pki::verify_client_chain` on the client certificate: id, role, serial |
| Unix socket (`accept_unix`, `cfg(unix)` only: absent on Windows) | one JSON object per LF line (`decode_line`) | kernel credentials (`SO_PEERCRED`) mapped by a **caller policy** to a `Peer`; `None` rejects before any message |
| stdio / any `Io` (`Session::stdio`, `Session::from_io`) | same lines | supplied by the caller (`Some(Peer)` on the accepting side) |

Binary frames exist only on WebSocket (`BinaryUnsupported` otherwise).

## Gate (every received message, in order)

1. size: a line is capped at `max_envelope_bytes` of **body** (only its real `\n`/`\r\n` terminator is not counted; no slack); a WebSocket message at `max(max_envelope_bytes, max_frame_bytes)` by the library. Over the cap = `error: invalid`, then the session ends (`LinkError::Oversize`). A text over `max_envelope_bytes`, JSON nesting over 64 (`MAX_JSON_DEPTH`) or a frame over `max_frame_bytes` = `error: invalid`, dropped, session continues. Defaults 1 MiB / 4096.
2. bounded header: only `v`, `id`, `node`, `type` are read (the payload is skipped, not typed); a repeated header key or a missing `type` = `invalid`. `v != 1` = `error: unsupported`, then `LinkError::Version`.
3. role ACL on the **wire `type` string** (nova-control §5.5), before the payload is decoded: so an unauthorized kind answers `unauthorized` even with a malformed payload, and a `Message::Unknown` named like a known kind is classified as that kind (never a bypass). Accepting side, by the certificate/policy role: node may send `hello`, `heartbeat`, `error`, `inventory.report`, `exec.stream|result`, `fs.result`; control may send `hello`, `heartbeat`, `error`, `control.*|notify.*|confirm.*|avatar.*` and binary frames; request kinds (`exec.request|stdin|cancel`, `fs.list|read|write|mkdir`) are accepted from nobody. **Dialing side**, by its own role (`hello.app`: `control`, else node): a node accepts requests and the common kinds only (no control kinds, no node reports, no binary frames); a control accepts control kinds, common kinds and frames only (no exec/fs). Violation = `error: unauthorized` (ref = offending id), not delivered. `Session::send` applies the mirror rule on the accepting side: requests/node kinds only to a node peer, control kinds and frames only to a control (`AclDenied`).
4. `cert.renew` is client→core and `cert.renew.result` is core→client for both node and control roles; the reverse direction is refused. A renewal request must originate at the authenticated peer itself, never a relayed child. Senders must require negotiated minor 12.
5. Secret control requests and results/pushes are restricted to their respective directions and direct control sessions negotiated at minor 13 or later. They are rejected for node sessions and for older controls on both send and receive.
6. origin (accepting side): the envelope `node` must be the authenticated id, or for a **node** a child path `<id>/<child>` (design phase-1 §2, e.g. `win-desktop/wsl`) whose segments are non-empty and not `.`/`..`; a control has no children. The hello envelope's origin must be the id exactly. Mismatch = `unauthorized`, dropped.
7. full typed decode, then `Envelope::refusal()` = `error: unsupported`, not delivered. An unknown kind that has a `ref` is dropped and counted (`Session::dropped`). `unsupported` replies are limited per session to a burst of 10 then 1 per second (nova-control §5.1); beyond that the message is dropped and counted.

Only then does `Session::next()` return an `Event`. `next()` fails with `NotReady` before the hello.

## Handshake

`Session::serve_hello(&HelloPolicy)` (accepting) / `client_hello(&Hello)` (dialing). `accepted_minor = min(hello.protocol_minor, PROTOCOL_MINOR)`; a different `protocol_version` is refused (`unsupported`, `LinkError::Version`). The role is never read from hello: `hello.node_id` must equal the peer id and `hello.app` must agree with the role (node: absent or `client`; control: `control`), else `unauthorized`. A control hello without `capabilities`, or whose capabilities have none of `audio_out`, `screen`, `leds`, is `invalid`. Capabilities never grant authority.

## Certificates and revocation

`Acceptor::accept` runs the TLS handshake, `verify_client_chain` (injectable clock), then the caller's `Revocation` closure (`CertStatus::Valid | Revoked | Unknown`, same semantics as nova-core; invoked **once** per connection), and only then lets the session read messages. A failed verification, expiry, `Revoked` or `Unknown` is `LinkError::Rejected` on the accepting side and is answered with **HTTP 403 on the WebSocket upgrade** (the only bytes read from that peer are the upgrade request). The dialer maps it as follows: failed verification, expiry, `Revoked` (and a TLS certificate alert) = `LinkError::Refused`, **final**, never retried, and it **needs operator action** (re-issue or re-pair the certificate, fix the revocation); `Unknown` = 403 with header `x-nova-reason: not-enrolled` = `LinkError::NotEnrolled`, **not final** (e.g. before pairing finished): retried with `Dialer::not_enrolled_backoff` (default 60 s doubling to 10 min, never shorter than its `initial`). A TLS certificate-class alert counts as `Refused` only when it arrives **after** the TLS handshake completed, i.e. after the dialer verified the server certificate (an authenticated core said it); an alert during the handshake (before that verification, forgeable by an on-path party) or a server certificate that does not verify is a transient `Io` error and is retried. The closure receives the verified `ClientIdentity` so it can also compare the role with the stored one.

## Heartbeat

`HelloPolicy::heartbeat_interval_secs: Option<u64>` (default `Some(15)`): `Some(n)` is clamped to `MIN_HEARTBEAT_SECS..=MAX_HEARTBEAT_SECS` (1..=3600; `Some(0)` is 1 s, not off) and sent in `hello_ack`; `None` **disables** monitoring on the accepting side (`next()` never yields `Missed`/`Offline`, `heartbeat_interval()` is `None`) and the ack carries `MAX_HEARTBEAT_SECS`, since the wire refuses 0. the dialer adopts it and refuses (`LinkError::Handshake`) a `hello_ack` outside that range (`0` included). While waiting, `next()` yields `Event::Missed(n)` per silent interval and `Event::Offline` from the 3rd (`OFFLINE_MISSED_HEARTBEATS`); any received message resets the count. `send_heartbeat(ts)` sends one. Marking the node offline is the caller's job.

## Deadlines (`Config::timeouts`, `Timeouts`)

| Field | Default | Bounds |
|-------|---------|--------|
| `handshake` | 10 s | `Acceptor::accept`: TLS handshake + certificate checks + WebSocket upgrade (`LinkError::Timeout("handshake")`) |
| `hello` | 10 s | waiting for the peer's hello (`serve_hello`) or hello_ack (`client_hello`), in total, junk the gate refuses included (`Timeout("hello")`) |
| `dial` | 30 s | one whole dial attempt: TCP, TLS, upgrade, hello (`Timeout("dial")`, retried like an I/O error) |
| `write` | 5 s | base of one write's deadline. A gate error reply and `send_heartbeat` get just the base; `send`/`send_frame` get `write + bytes / write_min_bandwidth` (`Timeouts::write_deadline`), so a 1 MiB envelope can cross a slow link. On expiry the session is finished: `next()`/`send()` return `Timeout("write")`, so a peer that never reads cannot hold heartbeat/offline detection |
| `write_min_bandwidth` | 64 KiB/s | slowest link the scaled write deadline tolerates, bytes per second (`0` counts as 1) |

Writes on line links are cancellation safe: bytes already accepted for a line stay queued and are written before anything else, so dropping a `next()` or `send()` future never leaves a torn line followed by another message (the cancelled message itself is still delivered later). `next()` reads are cancellation safe (partial lines are kept). WebSocket sends are queued by the library.

## Dial / reconnect

`Dialer::connect(&hello, max_attempts)`: TCP + TLS + WebSocket + hello; I/O failures and timeouts retry with `Backoff` (default 1 s doubling to 60 s, jitter in `[d/2, d]`); a refusal is final: the server refused our certificate (`LinkError::Refused`, needs operator action), or the peer refused the hello (version, identity, remote `error`). `NotEnrolled` is retried with the long `not_enrolled_backoff`. `max_attempts` counts both kinds. After a drop the caller calls `connect` again.

## Dependencies

`serde`/`serde_json` (bounded header only), `tokio 1`, `tokio-rustls 0.26` (no default features), `tokio-tungstenite 0.30` (`handshake` only; TLS is ours), `rustls =0.23.49` (same pin as nova-pki), `aws-lc-rs =1.20.0` (ids, jitter), `futures-util 0.3`, `thiserror 2`.

## Tests

`cargo test -p nova-link` (`tests/link.rs`, plus unit tests in `session.rs`): mTLS WebSocket loopback, minor/major negotiation, final certificate refusals (revoked/expired, one revocation call; foreign-CA client certificate final; alert before server verification and an unverifiable server certificate retried), `NotEnrolled` retried, size-scaled write deadline, heartbeat disabled, dial-timeout retry, role from certificate, ACL by wire type in both directions, ACL before decode, origin binding, exact caps, limits, Unix (unix only) + stdio, heartbeat (paused clock), deadlines against stalled peers, cancel safety, interval clamp, `unsupported` rate limit, reconnect, backoff.
The crate is meant to compile for Windows (Unix-socket code is `cfg(unix)`); `cargo check --target x86_64-pc-windows-msvc` needs a Windows-capable C toolchain for `aws-lc-sys` and was not run here.
