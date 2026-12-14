# nova-link

Reusable connection layer for nova-core, nova-client and nova-control (design `docs/design/phase-1.md` §3, §6, §6.3;
`docs/design/nova-control.md` §5). `#![forbid(unsafe_code)]`. Depends on `nova-proto` and `nova-pki` only (no nova-core).
Out of scope here: offline bookkeeping and TTL queue (T4b), pairing (T5), exec/fs execution (T6).

## Transports (one `Session`, same envelope)

| Transport | Framing | Peer identity |
|-----------|---------|---------------|
| WebSocket over CNSA mTLS (`Acceptor::accept`, `Dialer::connect`) | text = JSON envelope (`decode_frame`), binary = `nova-proto` frame | `nova_pki::verify_client_chain` on the client certificate: id, role, serial |
| Unix socket (`accept_unix`) | one JSON object per LF line (`decode_line`) | kernel credentials (`SO_PEERCRED`) mapped by a **caller policy** to a `Peer`; `None` rejects before any message |
| stdio / any `Io` (`Session::stdio`, `Session::from_io`) | same lines | supplied by the caller (`Some(Peer)` on the accepting side) |

Binary frames exist only on WebSocket (`BinaryUnsupported` otherwise).

## Gate (every received message, in order)

1. size: WebSocket/line read capped at `max(max_envelope_bytes, max_frame_bytes)`; over the cap = `error: invalid`, then the session ends (`LinkError::Oversize`). Text over `max_envelope_bytes`, JSON nesting over 64 (`MAX_JSON_DEPTH`), undecodable envelope or a frame over `max_frame_bytes` = `error: invalid`, dropped, session continues. Defaults 1 MiB / 4096.
2. major: `v != 1` = `error: unsupported`, then `LinkError::Version`.
3. role ACL (nova-control §5.5), role from the certificate/policy: node may send `hello`, `heartbeat`, `error`, `inventory.report`, `exec.stream|result`, `fs.result`; control may send `hello`, `heartbeat`, `error`, `control.*|notify.*|confirm.*|avatar.*` and binary frames; request kinds (`exec.request|stdin|cancel`, `fs.list|read|write|mkdir`) are accepted from nobody. Violation = `error: unauthorized` (ref = offending id), not delivered. `Session::send` applies the mirror rule: requests/node kinds only to a node peer, control kinds and frames only to a control (`AclDenied`).
4. `Envelope::refusal()` = `error: unsupported`, not delivered. An unknown kind that has a `ref` is dropped and counted (`Session::dropped`) instead of answered.

Only then does `Session::next()` return an `Event`. `next()` fails with `NotReady` before the hello.

## Handshake

`Session::serve_hello(&HelloPolicy)` (accepting) / `client_hello(&Hello)` (dialing). `accepted_minor = min(hello.protocol_minor, PROTOCOL_MINOR)`; a different `protocol_version` is refused (`unsupported`, `LinkError::Version`). The role is never read from hello: `hello.node_id` must equal the peer id and `hello.app` must agree with the role (node: absent or `client`; control: `control`), else `unauthorized`. A control hello whose capabilities have no `audio_out`, `screen` and `leds` is `invalid`. Capabilities never grant authority.

## Certificates and revocation

`Acceptor::accept` runs the TLS handshake, `verify_client_chain` (injectable clock), then the caller's `Revocation` closure (`CertStatus::Valid | Revoked | Unknown`, same semantics as nova-core; anything but `Valid` is `LinkError::Rejected`), all before the WebSocket upgrade, so a rejected peer gets no message processing at all. The closure receives the verified `ClientIdentity` so it can also compare the role with the stored one.

## Heartbeat

`HelloPolicy::heartbeat_interval_secs` (default 15) is sent in `hello_ack` and adopted by the dialer. While waiting, `next()` yields `Event::Missed(n)` per silent interval and `Event::Offline` from the 3rd (`OFFLINE_MISSED_HEARTBEATS`); any received message resets the count. `send_heartbeat(ts)` sends one. Marking the node offline is the caller's job.

## Dial / reconnect

`Dialer::connect(&hello, max_attempts)`: TCP + TLS + WebSocket + hello; I/O failures retry with `Backoff` (default 1 s doubling to 60 s, jitter in `[d/2, d]`); a peer refusal (version, identity, remote `error`) is final. After a drop the caller calls `connect` again.

## Dependencies

`tokio 1`, `tokio-rustls 0.26` (no default features), `tokio-tungstenite 0.30` (`handshake` only; TLS is ours), `rustls =0.23.49` (same pin as nova-pki), `aws-lc-rs =1.20.0` (ids, jitter), `futures-util 0.3`, `thiserror 2`.

## Tests

`cargo test -p nova-link` (`tests/link.rs`): mTLS WebSocket loopback, minor/major negotiation, revoked/unknown, role from certificate, ACL, refusal, limits, Unix + stdio, heartbeat (paused clock), reconnect, backoff.
