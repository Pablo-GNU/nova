# nova-pair

Pairing protocol as a library (design `docs/design/phase-1.md` §4, §8.2; `nova-control.md` §4). `#![forbid(unsafe_code)]`.
No CLI (T7) and no mDNS implementation: announcing goes through the `Announcer` trait. Depends on `nova-pki` only
(no nova-core, no SQLite); the core side that issues, records and audits is `nova_core::pairing`.
Parametrized by `App` (`client` → role `node`, `control` → role `control`); each program uses its own state directory.

## Client side: `PairingClient`

`open(dir, app, info)` creates the directory (`0700`), takes the **directory lock**, creates the keypair
(`identity.pem`, `0600`) and loads `bound.json` (`0600`). Only an absent `bound.json` means Unpaired; a symlink
(even dangling), a directory, an unreadable file or one that fails verification (or belongs to the other app) makes
`open` fail. States: **Unpaired** → **Announcing** (`start(announcer, bind_addr)`: reloads the durable state, binds
the temporary listener, calls `Announcer::announce` with `Announcement` TXT records
`name, os, user, fingerprint, endpoint, app`; an announce failure is logged and the listener remains available for manual `nova node add`) → **Bound** (one bundle accepted: `bound.json` published, listener
closed for good, `withdraw` called). `stop()` returns Announcing → Unpaired. `status()` = `nova-client status`
(state, own fingerprint, node id, role, pinned core fingerprint = SHA-384 of the core CA cert, core addresses);
`fingerprint()` = `nova-client fingerprint`. CLI status and fingerprint should instead use `PairingClient::inspect(dir, app)`, a read-only durable snapshot that takes no lock and never creates files; a missing identity is an error. It reports durable Unpaired rather than the running process's transient Announcing state. Concurrent reset may make inspection fail.

`bound_credentials()` provides a verified snapshot for mTLS dialing: node id, role, core CA DER,
core addresses, client certificate chain DER and an `Arc<PkiKey>` accepted by `nova_pki::client_config`.
It holds the directory gate while reloading the identity and verifying the pin; unlike best-effort
`status()`, it returns errors for corrupt or unreadable state and `None` only for an absent pin.
Its `Debug` output redacts the private key; callers must protect the returned key and avoid logging it.
The snapshot can outlive a subsequent reset, so callers should discard it when resetting.

**One directory, one pin.** `state.lock` is an exclusive advisory lock (`std::fs::File::try_lock`: flock /
LockFileEx, no extra dependency) held until the last handle of the process is dropped; a second process gets
`state: state directory is in use by another process`. Handles of one process on the same directory share the lock
and a gate, and reload key and pin from disk before `start`, `bind` and `status`; `reset` also attempts a reload but can recover without it. Only one listener may be active per directory, even across handles; another `start` is refused. Reloads are load-only: a missing key is never recreated by read paths, and live `status`/`fingerprint` report the cached state if loading fails. `bound.json` is published
as a **new** file: unique temp name (`.bound.json.<random>.tmp`), `create_new`, mode `0600`, fsync, then a hard link
to `bound.json` (fails if anything exists there; filesystems without hard links fall back to check-then-rename under
the lock). A pre-existing temp or pin is never reused or overwritten; the loser gets `already_bound`.

`reset()` is local only: saves the **new keypair first**, then removes `bound.json`; if the removal fails the cached
keypair is restored. A live handle can reset even when the identity or pin is missing or corrupt. A crash between the
two steps leaves a pin for another key, so `open` fails closed. New fingerprint, back to Unpaired; a valid Unpaired
state is unchanged. `reset_dir(dir, app)` performs the same operation without opening a client, including recovery when the identity cannot be loaded; it returns the new fingerprint or `None` for valid Unpaired state. If removal fails and the old identity was unavailable, it cannot restore that identity.

A reached Bound client answers `already_bound` with SHA-384 fingerprints of the pinned CA and client certificate, never the certificate itself. `dial` returns `Dialed::Bound { core_fingerprint }`; `connect` returns `PairError::AlreadyBound`. The production listener is closed after binding, so a lost acknowledgement or failed core record requires local `nova-client reset`, not adoption. TCP failure or timeout returns `PairError::Unreachable { addr, cause }`; the caller selects wording for add versus approve.

**Listener.** Up to 4 connections are served concurrently and at most one per remote IP, each under a 30 s deadline (plus 10 s per step). Multiple stalled connections from one IP cannot occupy all slots; four distinct IPs still can. `accept()` errors back off 100 ms doubling to 5 s and are returned by
`Listening::accept_errors()` (last 32), as are duplicate-IP connection rejections. Peers must be LAN (`is_lan_via(remote, local)`: loopback, RFC 1918,
link-local, ULA); a 100.64.0.0/10 peer (CGNAT, Tailscale) is accepted only when the connection's **local** address is
in that range too (`serve_connection_from` with `Peer`; `serve_connection` without a local address refuses it).
`is_lan(ip)` alone is the address class and still includes 100.64/10.

## Automatic renewal decisions

`renewal::Renewer` shares a `PairingClient` handle and performs no networking. On connection and at least hourly,
call `poll` with the accepted protocol minor and current Unix time; send its CSR and nonce, then call `sent` with
the envelope ID. Pass matching replies to `reply`, and call `disconnected` when a session ends. Log errors from
`poll` and `RenewalOutcome::InvalidBundle`, but never log request or bundle contents. Minor versions below 12
never generate requests. Renewal starts at 20 days remaining or up to 12 hours earlier; timeout and transient
failures retry after an hour plus up to ten minutes, while policy refusals retry after 24 hours.

Use `dial()` for every connection attempt. A verified renewal stays in `renewal.json` and is preferred for the next
dial, without changing `bound.json`. After the core accepts that session, call `accepted` with the dial's pending
token; only then is the new certificate promoted. Call `refused` only for a definitive certificate refusal, not a
network failure: it keeps the pending file, sets it aside in memory, falls back to the old certificate if still valid,
and schedules a replacement request. If the old certificate expires first, the kept pending certificate is tried again.
A restart clears the in-memory decision and tries the pending credentials again. Devices offline beyond certificate expiry must be paired again. Core support for protocol minor 12
must be deployed before enabling renewal in clients.

## Wire (only §4.2 says "TLS", the rest is ours)

Pairing TLS: TLS 1.3, CNSA 2.0 suite and `MLKEM1024` (as mTLS), the client serves a self-signed ML-DSA-87 certificate
of its own key, no client authentication. Core pins that key by SHA-384 fingerprint (`pairing_client_config`);
with `nova node add` it learns the key instead. Inside: one JSON line per message (cap 256 KiB, 10 s per step):
`hello{name,os,user,app,fingerprint,nonce}` (fresh nonce per connection) → `csr_request` → `csr` → `bundle{bundle,sig}`
→ `bound` | `rejected{reason}` | `already_bound{core,cert_fingerprint}`. Bytes are lowercase hex. The bundle (`Bundle`: node id, role, nonce,
core addresses, CA cert, issued client cert) is signed by the **CA key** (ML-DSA-87, domain `nova-pairing-bundle-v1\0`).
The client checks: signature against the CA key inside the bundle, nonce of this connection, client certificate chains
to that CA and carries the id, the role of this app and **its own key**. This is trust on first use (§4.4): nothing
proves who the core is.

## Core side: `connect(endpoint, expected_fp)` → `Contact`

`fetch_csr()` (checked against the TLS key) and `send_bundle(&SignedBundle)`. `Bundle::sign(&Ca)` signs.

## Tests

`cargo test -p nova-pair` (`tests/pair.rs`, real loopback sockets and TLS): bad signature, replayed nonce, wrong role,
certificate for another key; second bundle → `already_bound` (with pinned fingerprints); reset (and failed
reset); `0600`/`0700` modes; restart keeps Bound; tampered, dangling-symlink, directory state fails closed; one
directory one pin (two handles, lock held by another process, stale temp); non-LAN and CGNAT-on-LAN refused; stalled
peers; key pinning. Unit tests in `client.rs`: accept backoff. End-to-end with core: `crates/nova-core/tests/pairing.rs`.

## Not done / design silent

Real mDNS, the same-host Unix-socket and stdio-relay announcements (only the `PendingSource::Local/Relayed` hooks
exist in nova-core), Windows ACLs for the state files and the firewall rule (§4.3), mTLS dial after Bound (nova-link).
