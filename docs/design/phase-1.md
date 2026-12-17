# nova-server — Phase 1 Design: Foundation

> Status: **draft for review, user decisions applied** · Language: English · Scope: phase 1 only (phases 2-5 are a roadmap in §10).

## 1. Summary, goals, non-goals

**Summary**

- `nova-server` is a Rust control plane: one **core** plus one **client** (`nova-client`) per user/machine, all on the LAN.
- Clients dial out to core and are paired by hand: core configures an announced client once, and the client then binds to that core only.
- Phase 1 delivers: discovery, manual pairing with mTLS, inventory, remote exec, remote filesystem ops, audit log.
- Control is deliberately unlimited; security rests on mTLS, a LAN-only listener, key pinning, and an append-only audit log (§5).
- Stack: Rust, `#![forbid(unsafe_code)]` in all nova crates (dependencies may use `unsafe`).

### Goals

| # | Goal |
|---|------|
| G1 | Core runs as user `nova` on the homelab and persists state in SQLite. |
| G2 | Clients on 4 other users/environments announce themselves and wait for approval; no self-registration. |
| G3 | Operator pairs, lists, revokes and removes nodes from the `nova` CLI on the server. |
| G4 | Operator can run commands and list/read/write/mkdir on any online node. |
| G5 | Every action is recorded in an append-only audit log. |
| G6 | WSL is reachable as a child node of the Windows client, with no network-facing client in WSL. |

### Non-goals (phase 1)

| Not in phase 1 | Lands in |
|----------------|----------|
| MCP server / tools for AI agents | Phase 2 |
| Launching or supervising AI agents (Gentle Shell / Pi) | Phase 3 |
| AI model gateway | Phase 4 |
| Screenshots, mouse, keyboard (computer use) | Phase 5 |
| NAT traversal, internet exposure (Tailscale already covers remote access) | Never (by design) |
| Capability allowlists / per-node permission policies | Not planned (see §5) |
| Remote operator CLI / operator mTLS credentials | Possible later (D12). Remote operation through authorized `nova-control` surfaces (role `control`) is planned, see [nova-control.md](nova-control.md) |
| Web UI | Not planned for now |

## 2. Topology

Core = Linux user `nova` on the homelab Ubuntu server (`server.example.com`, LAN).

| Node | User | Host | OS | How it connects to core | Role |
|------|------|------|----|-------------------------|------|
| `core` | `nova` | homelab (`server.example.com`) | Ubuntu | n/a (listens) | Core: registry, CA, audit, API. Also runs a local client for itself. |
| `linux-2` | `linux-2` | homelab (same host) | Ubuntu | Local Unix socket | Slave node |
| `linux-1` | `linux-1` | homelab (same host) | Ubuntu | Local Unix socket | Slave node |
| `win-desktop` | `win-desktop` | Windows PC | Windows | mTLS over LAN, client dials out | Slave node; also parent of `win-desktop/wsl` |
| `win-desktop/wsl` | `wsl` | same Windows PC, WSL2 | Debian 13 (systemd on, NAT) | Persistent `wsl.exe` stdio pipe from `win-desktop`; core sees it as a child node | Slave node (child of `win-desktop`) |

```mermaid
flowchart LR
    subgraph Homelab["Homelab - Ubuntu (server.example.com)"]
        CORE["nova-core<br/>user nova"]
        A1["nova-client<br/>linux-2"]
        A2["nova-client<br/>linux-1"]
    end
    subgraph PC["Windows PC"]
        WB["nova-client (background)<br/>user win-desktop"]
        WI["nova-client (interactive)<br/>user win-desktop"]
        subgraph WSL["WSL2 Debian 13"]
            WS["nova-client --stdio<br/>user wsl"]
        end
    end
    A1 -- "Unix socket" --> CORE
    A2 -- "Unix socket" --> CORE
    WB -- "mTLS, dials out" --> CORE
    WI -. "local IPC (phase 5)" .- WB
    WB -- "JSON-RPC over wsl.exe stdio" --> WS
```

Remote access from outside the LAN is provided by the user's existing Tailscale (subnet routing + local name resolution). nova sees only LAN addresses.

## 3. Components

**Naming.** The satellite program is `nova-client` (user's choice). The name fits the rule that a client always dials out to core for its working connection.

### 3.1 `nova-core`

| Responsibility | Detail |
|----------------|--------|
| Registry | Tracks approved nodes, their status (online/offline), last seen, inventory. |
| Pairing authority | Detects announced clients, lets the operator approve, then configures the client once (§4). Acts as private CA and holds the core signing key. |
| Connection endpoint | Unix socket (same-host clients and the local CLI) and TLS listener bound only to LAN/Tailscale interface addresses. |
| Command router | Forwards exec/fs requests from the operator to the target node, streams results back. |
| Audit | Writes every operator action and every node connection event to SQLite, append-only (§5, §7). |
| Discovery listener | Browses mDNS for client announcements and fills `pending_nodes`. |

### 3.2 `nova-client`

One binary, several run modes. All modes speak the same wire protocol (§6). A client is either **unpaired** (announces, runs a temporary pairing listener) or **bound** (dials out to one pinned core, accepts nothing else).

| Variant | Runs as | Transport to its peer | Responsibilities in phase 1 |
|---------|---------|-----------------------|-----------------------------|
| Linux client | `systemd --user` unit of the user | Unix socket (same host as core) or mTLS | Announce/pair, inventory, exec, fs ops |
| Windows background | Windows service or logon task, user `win-desktop` | mTLS to core | Same as Linux, plus owns the WSL sub-client process |
| Windows interactive | Logon task / tray, in the user's desktop session | Local IPC to the background part | Placeholder in phase 1; computer-use lives here in phase 5 |
| WSL sub-client | `nova-client run --stdio`, spawned by the Windows background client | JSON-RPC over stdin/stdout | Same operations, no network listener, no mDNS; pairs through `win-desktop` |

Why split Windows: services run in Session 0 and cannot see or drive the user's desktop. Anything that needs the desktop must live in a process inside the interactive session (D6).

Phase 3 will add a local integration: each client talks to the `gentle-shell-server` on its own machine (§10).

### 3.3 `nova` CLI

Thin client of core's local API. It runs **only on the homelab server**, as `nova`, over core's Unix socket. See §8.

## 4. Pairing protocol

The operator's decision, verbatim:

> "cuando client emite que esta en la red y core lo detecta, es core quien al configurarlo le envia una firma que solo core tiene, desde ahi en adelante client se comunicara con ese core solamente dejando de aceptar configuraciones. si quiero volver a configurar client usare cli en client para decirle que elimine al core que tiene registrado y acepte que vuelva a ser configurado."

In short: core configures the client once with something only core can produce; afterwards the client talks to that core only and refuses any further configuration, until the local operator resets it.

### 4.1 Client states

| State | Network behavior | Leaves the state by |
|-------|------------------|---------------------|
| **Unpaired** | mDNS announce (name, OS, user, key fingerprint, pairing endpoint) and a temporary, LAN-only TLS pairing listener. Same-host clients use core's Unix socket instead of a listener. | A valid pairing bundle from core |
| **Bound** | No listener, no mDNS. Dials out over mTLS to the pinned core only. Rejects any pairing or configuration attempt. | `nova-client reset` run locally |

### 4.2 Sequence

1. **Keys.** On first start the client creates a keypair (private key local, mode `0600`; Windows user-only ACL) and computes the SHA-256 **fingerprint** of its public key.
2. **Announce.** The unpaired client publishes mDNS (`_nova-client._tcp`) with TXT records: name, OS, user, fingerprint, pairing endpoint (`host:port`). It opens the pairing listener, serving a self-signed TLS cert made from its own key. Same-host clients write their announcement to core's Unix socket. The WSL sub-client announces through its parent: `win-desktop` relays it over stdio.
3. **Pending.** Core sees the announcement and inserts a `pending_nodes` row. Where mDNS is unavailable, the operator runs `nova node add <address>`: core contacts the pairing listener at that address and creates the same row (manual add folds into this flow).
4. **Review.** `nova node list --pending` shows name, address, OS, user, fingerprint. The operator compares it with `nova-client fingerprint` on the machine.
5. **Approve.** `nova node approve <id> --fingerprint <hex>` supplies the fingerprint the operator compared. Core refuses if the pending fingerprint has changed, then checks that the TLS key of the pairing listener matches that fingerprint before fetching a **CSR** made by the client key.
6. **Issue and send.** Core issues the node's client certificate and sends a **pairing bundle signed with core's private key**: core CA certificate and public signing key, core address(es), node id, the issued client certificate, and a nonce from the client's hello to prevent replay.
7. **Bind.** The client verifies the bundle signature against the public key inside it, stores the bundle, **pins core's key**, closes the pairing listener for good, stops mDNS, and enters **Bound**. If it is already bound, it answers `already_bound` and core reports "client already bound to another core".
8. **Connect.** The client dials out over mTLS and sends `hello`; core marks the node online.
9. **Reconnect.** After any drop the client redials with exponential backoff (1 s to 60 s, jitter). Certificates are renewed before expiry over the mTLS channel.
10. **Revoke/remove (core side).** `nova node revoke <id>` revokes the certificate, closes the live connection and rejects the serial. `nova node remove <id>` also deletes the node record (audit rows stay). The client remains Bound to a core that refuses it, until reset.
11. **Re-pair (client side).** The operator runs `nova-client reset` on that machine. The client deletes the pinned core key and its certificate, returns to Unpaired and announces again.

```mermaid
sequenceDiagram
    autonumber
    participant C as nova-client
    participant K as nova-core
    participant O as Operator (nova CLI)

    C->>C: generate keypair, fingerprint
    C-->>K: mDNS announce (name, OS, user, fingerprint, pairing endpoint)
    C->>C: open temporary pairing listener
    K->>K: insert pending_nodes row
    O->>K: nova node list --pending
    K-->>O: id, address, fingerprint
    O->>O: compare with nova-client fingerprint on the machine
    O->>K: nova node approve id --fingerprint hex
    K->>C: connect once to pairing endpoint
    C-->>K: TLS with own key, then CSR
    K->>K: check key matches approved fingerprint, issue cert
    K->>C: pairing bundle signed by core key (CA, addresses, client cert)
    C->>C: verify, pin core key, close listener, state Bound
    C->>K: dial out with mTLS, hello
    K-->>C: hello_ack, node online
    Note over C,K: Bound client rejects any other pairing or configuration
    O->>C: nova-client reset (local, on the machine)
    C->>C: forget core and certificate, state Unpaired
```

### 4.3 Rules

| Rule | Reason |
|------|--------|
| Approval is bound to a key fingerprint, not a name or address | A spoofed name cannot inherit approval. |
| The pairing listener is the only inbound connection a client ever accepts, and only while Unpaired | Replaces the old "core never connects to clients" rule with a narrow, time-limited exception. |
| A Bound client never reopens a listener | No remote path to reconfigure it. |
| Pending entries expire (default 24 h) | Avoids approving a stale list by habit. |
| Same-host clients still go through approval | A local Unix socket is not trusted just because it is local. |
| Approval assigns a role (`node` by default, or `control` for a `nova-control` surface) that is carried in the issued certificate and stored in core | One pairing flow for both programs; roles are disjoint (see [nova-control.md](nova-control.md) §4). |
| Windows needs an inbound firewall rule for the pairing port only while Unpaired | Installer adds it on first run and removes it on bind (OQ7). |

### 4.4 Pre-pairing window risk

Until a client is bound, anyone on the LAN who can reach its pairing listener could play "core" and bind it first. The client cannot yet authenticate core (trust on first use).

| Aspect | Handling |
|--------|----------|
| Detection | Once bound, the client closes its listener for good (§4.3), so the real core's approve normally fails with "node unreachable": the machine may be powered off **or** already bound to another core. The message tells the operator to run `nova-client status` on that machine and compare its pinned core fingerprint with `nova core status`. The unreachable failure is audited. "client already bound to another core" is reported only when a listener is actually reached (for example a same-host socket, or a bound client still answering) and the pinned core is not this one. |
| Recovery | Run `nova-client reset`, then re-announce and approve again. This also applies if core's record failed or the acknowledgement was lost after the client bound: the pairing listener is closed, so retrying approve cannot recover the certificate. |
| Reduction | Keep the unpaired window short: install and approve in one sitting; announcements are LAN-only (100.64.0.0/10 only through the Tailscale interface); the listener accepts only one successful bind. |

## 5. Identity and security model

### 5.1 Decision: unlimited control

The operator wants no limits: execute anything, read/write anywhere the node's user can, later drive the desktop. Therefore **there is no capability allowlist**. A node does what core tells it, within the OS permissions of its own user.

> **Explicit risk.** Compromising core, the CA/signing key, the operator's access to the server, or any valid node certificate gives an attacker remote code execution on every paired machine, with the privileges of each node's user. Core is the single most sensitive asset in the network.

### 5.2 What the model rests on, and the mitigations

| Layer | Control | Mitigates |
|-------|---------|-----------|
| Transport | mTLS on every non-local link; rustls; TLS 1.3 only, CNSA 2.0 profile (§5.4) | Eavesdropping, impersonation of core or node |
| Exposure | Core binds only to LAN/Tailscale interface IPs and a Unix socket; never `0.0.0.0` by default; no port forwarded to the internet | Internet-reachable attack surface |
| Enrollment | Manual approval bound to key fingerprint; core-signed bundle; client pins core and refuses reconfiguration (§4) | Rogue clients joining; a second core taking over |
| Operator auth | The `nova` CLI works only on the server over a Unix socket, mode `0600`, owned by `nova`; core checks peer credentials. Remote use is by SSH/Tailscale into the server. | Other local users driving core; a network-facing operator API |
| Audit | Append-only `audit_log` for every operator action and node event; hash chain over rows | Undetected tampering; forensics |
| Key lifecycle | Short-lived node certs (default 30 days) with auto-renew; `revoke` is immediate; `nova-client reset` on the client; CA key rotation procedure documented | Stolen certs, long-lived compromise |
| Process isolation | Core and clients run as unprivileged users, never root | Blast radius of a bug |
| Code safety | `#![forbid(unsafe_code)]` in nova crates | Memory-safety bugs in nova's own code |

### 5.3 Known gaps

| Gap | Note |
|-----|------|
| Pre-pairing window (§4.4) | Trust on first use; detected and recoverable, not prevented. |
| The audit log lives on the same host it protects | A core compromise can rewrite it. The hash chain detects partial edits only; shipping it off-host is a later hardening item. |
| CA and signing keys on disk | Protected by file mode only in phase 1. |
| Tailscale ACLs are outside nova's control | Whoever reaches the LAN through Tailscale can reach the listener; mTLS still gates them. |
| Same-host users are separate OS users on one machine | A local root user can read everything anyway; nova does not defend against root. |

### 5.4 Cryptographic profile: CNSA 2.0 (decision D17)

The operator asked for post-quantum certificates following the NSA recommendations. Profile, all in `crates/nova-pki`:

| Element | Choice |
|---------|--------|
| Certificate and CA signatures | ML-DSA-87 (FIPS 204), CA self-signed; client certs 30 days, CA 10 years, server cert 1 year |
| TLS | rustls 0.23.49 with the aws-lc-rs provider; TLS 1.3 only; cipher suite `TLS13_AES_256_GCM_SHA384`; key exchange group `MLKEM1024` only (pure, no hybrid, no classical share); signature verification restricted to ML-DSA-87 |
| Hashes | SHA-384 for certificate and key fingerprints (supersedes the SHA-256 fingerprint of §4.2) |
| Pairing | The client sends a PKCS#10 CSR (ML-DSA-87); core verifies it and takes only the public key |
| Pinned stack | rustls `=0.23.49`, rustls-webpki `=0.103.17`, rcgen `=0.14.12`, aws-lc-rs `=1.20.0`, resolved in `Cargo.lock` |

Caveats: the TLS codepoints for ML-KEM and ML-DSA are IETF drafts, so peers outside this stack may not interoperate and versions are pinned deliberately; the non-FIPS aws-lc-rs build is not a validated cryptographic module (CNSA 2.0 algorithms, not CMVP-validated code); revocation stays in core's database (`Store::cert_status`, fail closed). ESP32 cannot meet this profile today, so nova-control on ESP32 is deferred (nova-control OQC7).

## 6. Wire protocol

Transport: **WebSocket carrying JSON envelopes** (decision D10), over TLS for remote clients, a Unix socket for same-host clients, and newline-delimited JSON over stdio for the WSL sub-client. Same envelope everywhere.

### 6.1 Envelope

```json
{
  "v": 1,
  "id": "01J...",
  "node": "win-desktop/wsl",
  "type": "exec.request",
  "ref": null,
  "payload": { }
}
```

| Field | Meaning |
|-------|---------|
| `v` | Protocol version, integer |
| `id` | Unique message id (ULID); the sender generates it |
| `node` | Target node path for core-to-client traffic (`win-desktop/wsl` = child of `win-desktop`); origin node for client-to-core traffic |
| `type` | Message kind, see below |
| `ref` | `id` of the request this message answers or streams for; `null` otherwise |
| `payload` | Kind-specific object |

Child-node routing: core sends `node: "win-desktop/wsl"` to the `win-desktop` client, which strips the prefix and forwards over the stdio pipe. Responses travel back the same way.

### 6.2 Message kinds (phase 1)

| Type | Direction | Payload (key fields) |
|------|-----------|----------------------|
| `hello` | client → core | node id, client version, protocol version, **protocol minor**, OS, child nodes; optional `app` and `capabilities` (used by `nova-control`) |
| `hello_ack` | core → client | accepted version, **accepted minor**, heartbeat interval, server time, optional features/limits |
| `heartbeat` | both | timestamp; 3 missed in a row mark the node offline |
| `inventory.report` | client → core | hostname, OS/version, arch, user, CPU/RAM/disk, IPs, installed tools (git, gentle-shell, gentle-shell-server, pi, ...) with versions; sent on connect and on change |
| `exec.request` | core → client | command + args (or shell string), cwd, env, stdin flag, timeout, max output |
| `exec.stream` | client → core | stream (`stdout`/`stderr`), chunk (base64), sequence number |
| `exec.stdin` / `exec.cancel` | core → client | data chunk and optional `eof` / cancel the running command |
| `exec.result` | client → core | exit code or signal, duration, truncated flag, optional `timed_out` and `cancelled` flags |
| `fs.list` | core → client | path; reply lists name, type, size, mtime, mode |
| `fs.read` | core → client | path, offset, length (chunked reply, size cap) |
| `fs.write` | core → client | path, data chunk, mode, create/overwrite/append flag |
| `fs.mkdir` | core → client | path, parents flag, mode |
| `fs.result` | client → core | result of an fs op (or its chunks), plus metadata |
| `error` | both | code (`not_found`, `denied`, `timeout`, `offline`, `invalid`, `already_bound`, `internal`), message, `ref` |

For exec (wire minor 1), `eof` defaults to false; when true stdin closes after writing the accompanying chunk. `timed_out` and `cancelled` default to false; `signal` retains the actual termination signal.

Pairing messages (CSR request, pairing bundle) use the same envelope on the pairing listener or Unix socket; they are accepted only while Unpaired. Large file transfers are chunked (e.g. 256 KiB) with sequence numbers; above the cap the result is `invalid`.

For chunked `fs.write` (wire minor 1), `last` defaults to true when absent, preserving single-envelope writes. The first chunk has sequence 0; subsequent chunks carry `transfer`, the first envelope's id, and increasing sequence numbers. On Unix, the client stages chunks next to the target: new files without an explicit mode use 0666 masked by umask; an explicit `unix_mode` uses private 0600 staging and chmod at publication; overwrite without an explicit mode uses the existing file mode when present; append stages data privately before appending. Create never clobbers, overwrite uses atomic rename, and append appends at publish. For create/overwrite the staged file is synced before publication; parent-directory sync is best-effort, so a successful result does not guarantee directory-entry durability after a crash. Append syncs the destination but is not failure-atomic. Out-of-order sequence, unknown transfer, or a mid-transfer mode change returns `invalid` and discards the staging file. Idle transfers expire after 60 seconds by default. A peer with accepted minor 0 must not be sent chunked writes.

### 6.2.1 Wire compatibility (decision D16)

The user chose **"Tolerante + versión menor"**, which supersedes the strict unknown-field rejection first implemented in T1 (commit ff58dfa).

| Rule | Detail |
|------|--------|
| Major / minor | `v` is the major version; `hello` carries the sender's highest minor and `hello_ack` returns `accepted_minor = min(both)`. Phase 1 is wire 1.0. Within a major, changes are additive only. |
| Unknown fields, `type`s and enum values | Ignored or mapped to an `unknown` variant; an unknown request type is answered with `error: unsupported`. Never fatal. |
| `crit` | Optional envelope field listing payload fields the receiver must understand; otherwise `error: unsupported`. For restrictions added after minor 0. |
| Safety limits | Validated explicitly, not by unknown-field rejection: an absent `timeout_secs`/`max_output_bytes` means the node's default, never unlimited; `0` is `invalid`; every node enforces local ceilings. |
| Binary frames | WebSocket binary messages (stream id, sequence) are reserved for audio and blobs used by `nova-control`; `exec`/`fs` keep base64 JSON. |

Details: [nova-control.md](nova-control.md) §5.

### 6.3 Connection lifecycle and offline handling

| Situation | Behavior |
|-----------|----------|
| Client loses link | Redial with backoff. Running commands keep running locally; their output buffer is bounded and replayed after reconnect when possible. |
| Core restarts | Clients reconnect; core marks all nodes offline until `hello` arrives. |
| WSL stops (distro idle, `wsl --shutdown`) | The Windows client sees pipe EOF, marks `win-desktop/wsl` offline, and respawns lazily on the next request or on a retry timer. |
| PC sleeps or turns off | `win-desktop` goes offline after 3 missed heartbeats. |
| Windows client restarts | The WSL sub-client exits on stdin EOF; the new background client respawns it. |

**Offline policy (decision D11).**

| Command kind | Policy | Reason |
|--------------|--------|--------|
| Interactive `exec.*`, `fs.*` | **Rejected immediately** with `error: offline` | The operator is waiting; a surprise execution hours later is dangerous with unlimited control. |
| Explicit deferral (`nova exec --queue --ttl 10m`) | **Queued** in `tasks` with a TTL; dropped on expiry | Opt-in only; the operator knowingly accepts delayed execution. |

## 7. Core data model (SQLite)

One database file owned by the core user. Timestamps are UTC. Migrations are versioned.

| Table | Key columns | Notes |
|-------|-------------|-------|
| `nodes` | `id` (PK, e.g. `win-desktop/wsl`), `display_name`, `role` (`node`/`control`, default `node`), `parent_id` (nullable FK), `os`, `user`, `host`, `fingerprint`, `status` (`online`/`offline`/`revoked`), `bound_at`, `last_seen`, `client_version`, `inventory_json` | One row per approved and bound node |
| `pending_nodes` | `id` (PK), `name`, `app` (`client`/`control`), `address`, `pairing_endpoint`, `os`, `user`, `fingerprint` (unique), `source` (`mdns`/`manual`/`local`/`relayed`), `first_seen`, `expires_at` | Waiting for approval; deleted on approve or expiry |
| `certificates` | `serial` (PK), `node_id` (FK), `role`, `fingerprint`, `bundle_sent_at`, `not_before`, `not_after`, `revoked_at` (nullable), `revoke_reason` | Issued client certs. CA cert/key and core signing key live on disk, not here. |
| `audit_log` | `seq` (PK), `ts`, `actor` (`operator`/node id/`core`), `action`, `target_node`, `params_json`, `outcome`, `prev_hash`, `hash` | Append-only; SQLite triggers reject UPDATE/DELETE |
| `tasks` | `id` (PK, ULID), `node_id`, `kind`, `request_json`, `state` (`queued`/`running`/`done`/`failed`/`expired`/`cancelled`), `created_at`, `started_at`, `finished_at`, `exit_code`, `ttl` | Every command gets a row; queued commands wait here |
| `settings` | `key` (PK), `value` | Listener addresses, retention, cert lifetime |

Relationships: `nodes 1—N certificates`, `nodes 1—N tasks`, `nodes 1—N nodes` (parent/child). `audit_log` references nodes by id without FK (rows outlive nodes). The client side keeps its own small local store: keypair, pinned core key, bundle, state.

## 8. CLI surface (phase 1)

### 8.1 `nova` (core side, server only)

| Command | Purpose |
|---------|---------|
| `nova core init` | Create the CA, signing key, database, and listener settings |
| `nova core status` | Show core health, listeners, core fingerprint, node counts |
| `nova node list [--pending]` | List approved nodes, or announced ones awaiting approval |
| `nova node show <id>` | Show a node's details and latest inventory |
| `nova node add <address>` | Contact a pairing listener by address (no mDNS); creates a pending row |
| `nova node approve <id> --fingerprint <hex> [--role node\|control]` | Approve the reviewed fingerprint and configure the pending node once (§4.2 steps 5-7); the role defaults to the announced program and is carried in the certificate |
| `nova node revoke <id>` | Revoke the certificate and drop the connection |
| `nova node remove <id>` | Revoke and delete the node record |
| `nova inventory [<id>]` | Show inventory for one or all nodes |
| `nova exec <node> -- <cmd...>` | Run a command on a node and stream its output |
| `nova speech stt <file.wav> [--language es\|en]` | Transcribe a local PCM16 mono WAV (8–48 kHz, at most 30 seconds); core resamples to 16 kHz and rejects stereo |
| `nova speech tts <text> -o <out.wav> [--language es\|en] [--voice <name>]` | Synthesize speech via core and write a WAV file |
| `nova fs ls\|cat\|write\|mkdir <node>:<path>` | Filesystem operations on a node |
| `nova task list\|show\|cancel` | Inspect tasks, including queued ones |
| `nova audit [--node ...] [--since ...]` | Query the audit log |
| `nova audit verify` | Check the audit hash chain |

**Remote operation (planned).** The CLI stays server-only (D12). Remote operation by voice or text is planned through `nova-control` surfaces: separate apps paired like clients but approved with role `control`, which talk to a nova agent in core instead of exposing a remote CLI. A node cannot issue control commands and a control is never an exec target. Design: [nova-control.md](nova-control.md).

### 8.2 `nova-client` (on each machine)

| Command | Purpose |
|---------|---------|
| `nova-client run [--stdio]` | Run the client; `--stdio` is the WSL sub-client mode |
| `nova-client status` | Show state (Unpaired/Bound), pinned core fingerprint, connection |
| `nova-client fingerprint` | Print the local key fingerprint for pairing review |
| `nova-client reset` | Forget the pinned core and certificate; return to Unpaired and announce |

## 9. Deployment per node type

| Node type | Mechanism | Notes |
|-----------|-----------|-------|
| Core (`nova`) | `systemd --user` unit `nova-core.service` + `loginctl enable-linger nova` | Starts at boot without login; restarts on failure. |
| Linux clients (`linux-2`, `linux-1`) | `systemd --user` unit `nova-client.service` + `loginctl enable-linger <user>` | Linger needs a one-time `sudo`. Connect via the Unix socket; the path must be reachable by each user (OQ5). |
| Windows background (`win-desktop`) | Windows service (`windows-service` crate) as `win-desktop`, or a logon task | Owns the mTLS connection and the WSL sub-client. Choice is OQ6. Needs the pairing-port firewall rule while Unpaired (§4.3). |
| Windows interactive (`win-desktop`) | Logon-triggered scheduled task / tray process in the interactive session | Thin in phase 1; required from phase 5. Talks to the background part over a named pipe. |
| WSL sub-client (`wsl`) | Spawned on demand and kept alive by the Windows background client: `wsl.exe -d <distro> -u wsl -- nova-client run --stdio` | Persistent because each `wsl.exe` call costs about 0.1-0.25 s and WSL NAT blocks inbound traffic and mDNS. Binary installed inside the distro. |

**Bootstrap.** Installing clients is manual in phase 1 (copy the binary, install the unit, run). Gentle Shell Desktop already has SSH remotes for `nova`, `linux-2` and `linux-1` (`server.example.com`, port 34224), so SSH is a possible fallback/bootstrap transport and a recovery path (e.g. running `nova-client reset`). It is not a runtime dependency.

**Build/distribution.** One Cargo workspace (created in the implementation step): crates `nova-proto`, `nova-core`, `nova-client`, `nova-cli`. Targets: `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`. Candidate crates (to evaluate, not commitments): `tokio`, `axum` + `tokio-tungstenite`, `rustls` + `rcgen`, `mdns-sd`, `rusqlite` (or `sqlx`), `clap`, `serde`, `windows-service`. Later phases: `rmcp`, `enigo`, `xcap`.

## 10. Roadmap (phases 2-5)

| Phase | Theme | Outline |
|-------|-------|---------|
| 1 | Foundation | This document. |
| 2 | Core as MCP server | Core exposes MCP (candidate: `rmcp`) with per-node tools (`exec`, `fs_*`, `inventory`), so Claude or Pi/Gentle Shell controls all nodes; unifies "MCP hub" and node control. Can also proxy other MCP servers. |
| 3 | Launch and supervise AI agents | Via each machine's local `gentle-shell-server` (see below). |
| 4 | Model gateway | Evaluate placing LiteLLM or Ollama behind core rather than building a gateway. Criteria: auth integration, streaming, cost tracking, maintenance cost. |
| 5 | Windows desktop control | Computer use (screenshots, mouse, keyboard) in the Windows interactive process; candidates `xcap`, `enigo`. |

**nova-control** (voice/text control surfaces, PC then ESP32) is a parallel track that builds on phases 2-3: groundwork (roles, tolerant wire policy, binary frames, capabilities) lands in phase 1; the component itself comes after phases 2-3, text first, then voice, avatar customization and ESP32. See [nova-control.md](nova-control.md) §15.

### 10.1 Phase 3 integration with Gentle Shell (verified findings)

`gentle-shell-server` exists on Windows (v0.1.36, `C:\Users\win-desktop\AppData\Local\Programs\Gentle Shell\gentle-shell-server.exe`) and on WSL Linux (v0.1.33, `~/.local/bin/gentle-shell-server`). Its help describes it as "Gentle Shell's agent sessions on a machine without a desktop".

| Aspect | Finding |
|--------|---------|
| Listening | Local only. Linux: socket `~/.local/state/gentle-shell-server/server.sock`. Windows: loopback port with a private token. |
| Commands | `run`, `start`, `stop`, `status`, `list` (`--json`: id, state, title, folder), `rpc <id>`, `stdio`, `install`/`uninstall`, `--tailnet` options |
| `rpc <id>` | Speaks Pi's RPC protocol (JSONL) on stdin/stdout for session `<id>`, as one more client, starting the server if needed; end of input or Ctrl+C detaches and the agent keeps running. Documented remote use: `ssh HOST gentle-shell-server rpc <id>`. |
| `stdio` | Bridges stdin/stdout to the server, starting it if needed; Gentle Shell Desktop runs this over SSH. |

**Plan.** Each `nova-client` talks to its local `gentle-shell-server` (`list --json`, `rpc <id>`) and core relays the JSONL stream through the client's WebSocket/JSON connection; the JSON choice (D10) fits relaying Pi's JSONL. This replaces reading Tower session files (`~/.gentle-shell/tower/sessions/<id>.json`) as the primary path. Tower files become a read-only fallback and remain an internal, unpublished format (R2). `pi --mode rpc` stays the underlying protocol.

## 11. Decisions, risks, open questions

### 11.1 Decision log

| ID | Decision | Rationale |
|----|----------|-----------|
| D1 | Clients dial out for their working connection. The only inbound connection a client accepts is the temporary pairing listener while Unpaired (§4). | NAT/firewall-friendly; one inbound surface to defend on core. |
| D2 | LAN only; Tailscale provides remote access | Existing Tailscale subnet access with name resolution; no NAT traversal to build. |
| D3 | Discovery by mDNS plus manual approval; no self-registration | Operator controls which machines join. |
| D4 | WSL has no network client; the Windows client keeps one persistent stdio sub-client and exposes it as a child node | WSL2 NAT blocks inbound and mDNS; per-call `wsl.exe` costs 0.1-0.25 s. |
| D5 | Unlimited control, no capability allowlist | Explicit operator requirement; see §5. |
| D6 | Windows client split into background and interactive parts | Services run in Session 0 and cannot access the desktop. |
| D7 | Rust with `#![forbid(unsafe_code)]` in nova crates | Memory safety; dependencies may use `unsafe` internally. |
| D8 | SQLite for state and audit | Single host, single writer, no extra service. |
| D9 | Core becomes an MCP server (phase 2) | One interface for any AI agent to control all nodes. |
| D10 | **Transport: WebSocket + JSON** (user picked the recommended option over gRPC) | One envelope for WebSocket, Unix socket and stdio; readable; no codegen; fits relaying Pi JSONL. |
| D11 | **Offline commands rejected immediately by default; opt-in queue with TTL** (user picked the recommended option) | Avoids surprise delayed execution under unlimited control. |
| D12 | **Operator CLI only on the server** ("Solo en el server (socket Unix)"): `nova` runs as `nova` over core's Unix socket; remote use is SSH/Tailscale into the server. No remote operator credentials or operator mTLS in phase 1 (possible later). | Smallest attack surface; no network-facing operator API. |
| D13 | Satellite program is named `nova-client` | User's choice; it always dials out to core. |
| D14 | Core configures the client once with a core-signed bundle; the client binds to that core only and rejects reconfiguration until `nova-client reset` | User's pairing decision (quoted in §4). |
| D15 | **Roles.** Pairing approves a program with a role, `node` (nova-client) or `control` (nova-control), carried in the certificate and stored in core. Remote operation through authorized control surfaces is planned; the operator CLI stays server-only (D12). | User: "la misma logica, en nova-core puedo habilitar que nova-client quiero autorizar". See [nova-control.md](nova-control.md). |
| D16 | **Wire compatibility: tolerant + minor version** (user: "Tolerante + versión menor"). Unknown fields are ignored and `hello` negotiates a minor version; safety limits are validated explicitly. Supersedes strict unknown-field rejection (ff58dfa). | Wire changes without lockstep upgrades; see §6.2.1. |
| D17 | **Crypto: CNSA 2.0** (user: "Todo PQ desde el inicio"): ML-DSA-87 certificates, pure ML-KEM-1024 key exchange, SHA-384+, AES-256-GCM, via rustls + aws-lc-rs (non-FIPS build). ESP32 deferred (nova-control OQC7). Supersedes ECDSA P-256. | Quantum threat to ECDSA/RSA/ECDH; see §5.4 for the stack and caveats (draft TLS codepoints, pinned versions). |

### 11.2 Risks

| ID | Risk | Mitigation |
|----|------|------------|
| R1 | Unlimited control makes core a full-fleet RCE target (§5.1) | §5.2 mitigations; keep core minimal and patched. |
| R2 | Gentle Shell Tower files are an internal format, not a published contract | Read-only fallback only; isolate parsing in one module. |
| R3 | Windows interactive/service split and WSL lifecycle are the most fragile parts | Spike early (OQ6). |
| R4 | mDNS may be blocked or flaky on the LAN | `nova node add <address>` (§4.2 step 3). |
| R5 | Pre-pairing window: an impostor core could bind an unpaired client first (§4.4) | Detection via `already_bound` and `nova-client status`; recovery by `reset`. |
| R6 | `gentle-shell-server` versions differ between machines (0.1.36 vs 0.1.33) | Probe version in inventory; see OQ3. |

### 11.3 Open questions

| ID | Question | Current lean |
|----|----------|--------------|
| OQ1 | How do we **create** a new Gentle Shell session through `gentle-shell-server`? `list` and `rpc <id>` address only existing sessions; creation probably goes through the `stdio` protocol Desktop uses (or the phone HTTP API `api/open`). **Unverified.** Also needed by nova-control (OQC3). | Inspect the `stdio` protocol before phase 3 |
| OQ2 | Version skew between machines (Windows 0.1.36 vs WSL 0.1.33): is the RPC/`stdio` protocol compatible? | Report versions in inventory; test pairs |
| OQ3 | Is `gentle-shell-server` installed for the homelab users (`nova`, `linux-2`, `linux-1`)? **Unverified.** | Check; `gentle-shell-server install` if absent |
| OQ4 | How stable is the Tower file format across versions (only matters for the fallback)? | Treat as unstable (R2) |
| OQ5 | Unix-socket location shared by several Linux users on the same host | Shared dir with group ACL; decide at implementation |
| OQ6 | Windows service as `win-desktop` vs logon task for the background part | Prefer logon task if a user service needs a stored password |
| OQ7 | Who adds and removes the Windows inbound firewall rule for the pairing port (needs elevation)? | Installer adds it, client removes or closes it on bind; confirm |
| OQ8 | Exact WSL distro name for `wsl.exe -d <distro>` (likely `Debian`) | Make it a config value |
| OQ9 | Should core also run a local client for its own user? | Yes, uniform model |
| OQ10 | How does core learn that a client was reset locally? | It shows offline; operator runs `nova node remove`, then re-approves |

Resolved and moved to the decision log: gRPC vs WebSocket (D10), queued-command policy (D11), operator CLI authentication (D12). The old question about `gentle-shell -- --mode rpc` is replaced by OQ1-OQ3: the supported path is now `gentle-shell-server`.

### 11.4 Review checklist

- [ ] Goals/non-goals match what you want from phase 1 (§1)
- [ ] The five-node topology is correct (§2)
- [ ] The pairing flow implements your quoted decision, including the pre-pairing risk (§4)
- [ ] You accept the unlimited-control risk and its mitigations (§5)
- [ ] The Gentle Shell plan via `gentle-shell-server` is right (§10.1)
- [ ] Open questions in §11.3 have an owner
