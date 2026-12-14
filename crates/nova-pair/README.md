# nova-pair

Pairing protocol as a library (design `docs/design/phase-1.md` §4, §8.2; `nova-control.md` §4). `#![forbid(unsafe_code)]`.
No CLI (T7) and no mDNS implementation: announcing goes through the `Announcer` trait. Depends on `nova-pki` only
(no nova-core, no SQLite); the core side that issues, records and audits is `nova_core::pairing`.
Parametrized by `App` (`client` → role `node`, `control` → role `control`); each program uses its own state directory.

## Client side: `PairingClient`

`open(dir, app, info)` creates the directory (`0700`), the keypair (`identity.pem`, `0600`) and loads `bound.json`
(`0600`, atomic write). States: **Unpaired** → **Announcing** (`start(announcer, bind_addr)`: binds the temporary
listener, calls `Announcer::announce` with `Announcement` TXT records `name, os, user, fingerprint, endpoint, app`)
→ **Bound** (one bundle accepted: `bound.json` written, listener closed for good, `withdraw` called).
`stop()` returns Announcing → Unpaired. `status()` = `nova-client status` (state, own fingerprint, node id, role, pinned
core fingerprint = SHA-384 of the core CA cert, core addresses); `fingerprint()` = `nova-client fingerprint`.
`reset()` is local only: deletes `bound.json`, **replaces the keypair** (new fingerprint), back to Unpaired. A
`bound.json` that fails verification (or belongs to the other app) makes `open` fail, never silently Unpaired.
A Bound client answers `already_bound` to any connection (`serve_connection`), core reports
"client already bound to another core" (§4.4). The listener serves one connection at a time and only LAN peers
(`is_lan`: loopback, RFC 1918, link-local, ULA, and Tailscale 100.64/10).

## Wire (only §4.2 says "TLS", the rest is ours)

Pairing TLS: TLS 1.3, CNSA 2.0 suite and `MLKEM1024` (as mTLS), the client serves a self-signed ML-DSA-87 certificate
of its own key, no client authentication. Core pins that key by SHA-384 fingerprint (`pairing_client_config`);
with `nova node add` it learns the key instead. Inside: one JSON line per message (cap 256 KiB, 10 s per step):
`hello{name,os,user,app,fingerprint,nonce}` (fresh nonce per connection) → `csr_request` → `csr` → `bundle{bundle,sig}`
→ `bound` | `rejected{reason}` | `already_bound`. Bytes are lowercase hex. The bundle (`Bundle`: node id, role, nonce,
core addresses, CA cert, issued client cert) is signed by the **CA key** (ML-DSA-87, domain `nova-pairing-bundle-v1\0`).
The client checks: signature against the CA key inside the bundle, nonce of this connection, client certificate chains
to that CA and carries the id, the role of this app and **its own key**. This is trust on first use (§4.4): nothing
proves who the core is.

## Core side: `connect(endpoint, expected_fp)` → `Contact`

`fetch_csr()` (checked against the TLS key) and `send_bundle(&SignedBundle)`. `Bundle::sign(&Ca)` signs.

## Tests

`cargo test -p nova-pair` (`tests/pair.rs`, real loopback sockets and TLS): bad signature, replayed nonce, wrong role,
certificate for another key; second bundle → `already_bound`; reset; `0600`/`0700` modes; restart keeps Bound;
tampered state fails closed; non-LAN refused; key pinning. End-to-end with core: `crates/nova-core/tests/pairing.rs`.

## Not done / design silent

Real mDNS, the same-host Unix-socket and stdio-relay announcements (only the `PendingSource::Local/Relayed` hooks
exist in nova-core), Windows ACLs for the state files and the firewall rule (§4.3), mTLS dial after Bound (nova-link).
