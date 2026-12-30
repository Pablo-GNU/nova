# nova-core

`nova-core brain setup [--node <path>]` uses Node.js 22 or newer to bootstrap the
private brain. By default it finds `node` on the invoking PATH; pass `--node` to
select a specific executable. The installer runs with an isolated environment.
`nova-core brain configure` refreshes the managed MCP configuration and
`<state>/brain/system.md`; setup also refreshes both on every run. The system
guidance is nova-managed and overwritten, not a place for personal edits.
(storage and runtime bookkeeping)

SQLite storage and bootstrap for nova-core, per `docs/design/phase-1.md` §7 and §5.

## Daemon: init

`nova-core init --state-dir <dir> --name <dns-or-ip> [--name ...]` creates a private
state directory, ML-DSA-87 CA (`ca/`), server identity (`server/`), and SQLite
`core.db`. It prints the CA certificate SHA-384 fingerprint and server names. A second
init refuses existing state without overwriting it. If omitted, the state directory is
`$XDG_STATE_HOME/nova-core` (when absolute), otherwise `~/.local/state/nova-core`;
§9 does not specify a default. After interrupted initialization, inspect and back up any
existing state before manually recovering it.

### Reissue the server leaf

Core automatically renews the server leaf 30 days before expiry without interrupting existing
connections. The previous leaf is kept in `server/server.crt.auto.bak`, rotating the prior
automatic backup; `server/server.crt.bak` is reserved for manual reissue. The manual command
remains useful for adding names or recovery. The CA rotation is described in the
[CA rotation design](../../docs/design/ca-rotation.md).

To add a DNS name or IP without changing the CA, first stop the daemon and ensure no other
reissue command is running. For the Linux user service, for example:

```sh
systemctl --user stop nova-core.service
~/.local/bin/nova-core cert reissue --state-dir "$HOME/.local/state/nova-core" --name 100.64.0.1
systemctl --user start nova-core.service
```

The command retains all existing DNS and IP SANs and adds each repeatable `--name`. It verifies
the existing leaf against the current CA and server key, requires it to be currently valid,
and refuses unknown SAN types rather than discarding them. It writes the previous leaf to
`server/server.crt.bak` without overwriting an existing backup, then atomically replaces
`server/server.crt`; the CA certificate, CA key and server key are unchanged. Archive the backup
safely before a later reissue; do not overwrite it. If reissue fails, inspect the error and the
leaf and backup before restarting. Configure additional listeners only after the leaf covers
their addresses.

## Brain

Core treats the brain directory as untrusted: on Unix, configuration and persona file access does not follow links within it. A broken `mcp.json` is regenerated during reconciliation.

The brain runs inside bubblewrap, which must be installed on the core host. It has network access and its own writable directory, but cannot access Docker or host files outside that directory. Setup and `nova-core brain ...` launcher commands also run inside it: they see the brain directory, not the directory from which they were started. If bubblewrap is missing or fails, the brain does not start; check the nova-core journal. The startup probe checks the daemon's mounts, and reconciliation failures log a safe stage and cause. Replacing `/etc/resolv.conf` with a readable non-empty file requests a brain restart when idle.

The managed nova MCP connection uses `<state>/brain/ipc/operator.sock` (private
0700 directory and 0600 socket). Core restricts it to the enabled brain tools;
email and file operations also require the per-start brain token. The full
operator socket remains available for administration. This socket restriction
alone is not a sandbox: the brain still runs as the same operating-system user.

The brain's `weather` tool reports current conditions and up to seven days of forecast, using the owner's default location when no place is supplied. The place is sent to Open-Meteo to retrieve the forecast.

Enabled local MCP servers use `nova --state-dir <state>/brain/ipc mcp-relay <id>`.
Core starts `nova-core mcp-run` and its bubblewrap sandbox, relaying binary stdio
through the restricted socket. Server stderr is discarded; at most 32 relays run
at once. Bubblewrap is required and there is no unsandboxed fallback. Core logs a value-free server ID and failure category for launcher failures or stalled input; `mcp-run` exits 125 when bubblewrap is missing.

Direct Control sessions at protocol minor 13 or later can list, create, update and
delete vault secrets and their approved destinations. Values are write-only; views
contain names, destinations, timestamps and MCP users, never values or internal IDs.
Deletion is refused while a server references the secret. Successful secret or MCP
changes push updated secret views to compatible controls; older controls receive no
secret messages. Both operator sockets expose `secret.list` (names, destinations,
server names and last use only) and `secret.propose`. A proposal cannot carry a
secret value or change an existing server: it requests either a new remote MCP
server with secret-reference headers or one destination for one secret. A direct
Control session on protocol minor 13 or later must approve it; voice, nodes and
the brain cannot approve. Proposals expire after 24 hours, survive restarts, and
are cancelled by dismissal or resolution. Expired proposals do not count toward
the three-open-proposal limit even if cleanup has failed. Control shows the full proposed URL,
headers (each labelled `Cabecera NAME: value`), newly approved destinations and purpose.
The brain's `secret_list` and `secret_propose` MCP tools require a non-empty `NOVA_BRAIN_TOKEN`;
proposals must only be made at the user's request. Secret values must be entered in Control under
Ajustes > Secretos, never in conversation, and a proposal remains pending until approved.

MCP header and environment values may contain `${secret:NAME}` references, either
alone or embedded (for example `Bearer ${secret:HOME_ASSISTANT_TOKEN}`). Other
`${...}` expansions are refused, including in commands, arguments and URLs.
Remote servers require each referenced secret to approve their exact destination
(scheme, host and port); approval is checked when saving and again on use. Local
servers need no destination approval: configuring the local server is approval.

Remote MCP headers stay in core: servers with headers use a loopback proxy instead
of placing those values in the brain's configuration. The proxy masks literal
header values and referenced bare secret values in responses; values shorter than
four bytes and encoded forms (such as base64) are not masked. The proxy token in
`mcp.json` works only with that core instance and changes on restart. The proxy accepts at most 64 connections, closes incomplete request headers after 10 seconds, and permits 16 concurrent upstream-header waits per server. Upstream headers have a 120-second deadline; if it expires, the outcome may be unknown and should be checked before retrying. Response bodies and SSE streams have no such deadline; the proxy remains available while the brain drains during core shutdown.

Model and thinking settings apply live after the brain becomes idle; successful selections are persisted and reapplied before the brain is published ready on startup. A failed startup application is reported through the options fallback note with the actual current model. Clearing the selection is available offline; selecting a model requires the running brain.

`nova-core brain [--state-dir <dir>] setup` requires system Node.js 22 or newer,
`curl`, `tar`, and a `nova` executable next to `nova-core`. It downloads and
verifies the pinned gentle-pi 5.4.0 archive and pinned distribution manifest and
lockfile, runs the bundled installer and
unattended Gentle Shell setup, then configures the local nova and Engram MCP
servers. Deployments must run `nova-core brain [--state-dir <dir>] setup` after
installing the binary: startup does not upgrade the brain. Setup reinstalls when
the launcher or completion marker differs from the pinned version; repeating it
at the pinned version skips installation and preserves other MCP servers.
The RPC brain runs full Gentle Shell, including its persona, extensions, skills,
and tools; nova's managed guidance is appended to its system prompt. The managed
nova MCP server enables session operations with `--allow-sessions` (exec and
filesystem writes remain disabled). The guidance directs the brain to follow
sessions with `session_list` and paginated `session_read`. Use `max 1` to minimize
returned conversation records; `questions[]` carries all currently open questions
regardless of records pagination. An error must not be treated as an empty result,
and questions are never answered automatically. Delegate projects with
`session_open` using an absolute working directory and full initial context; it returns before agent startup and prompt delivery, so read for `nova_error` records and check `session_list` rather than retrying after errors or timeouts;
answer only when the user's intent is clear, and never close a session unless
asked. If no nova tool can create a project directory, the session starts in the
user's home dev folder and its agent is asked to create it.

Attention guidance keeps the conversation uninterrupted, allowing only a short final
pending count when attention is needed. When asked to attend pending items, the brain
notes the topic, lists items, reads each session in urgency order, obtains the user's
decision before answering and resolves acknowledged items, then returns to the topic.
It never answers questions or authorizations on its own and rereads replaced questions.

Brain processes use `<state-dir>/brain/root` as HOME, a minimal PATH, and
`ENGRAM_STARTUP_POLICY=disabled`; their own Engram MCP server uses
`<root>/.engram-brain` instead of the user's shared memory service.
`nova-core brain [--state-dir <dir>] shell` starts an interactive shell for
login and configuration. `brain status` reports the installed versions or
`not installed`. Other commands pass through, for example `brain update`,
`brain upgrade`, `brain update --extensions`, and `brain install npm:<extension>`.
These commands inherit stdio and return the launcher's exit code.
Old Engram runtimes are kept for rollback. Core uses the runtime pinned by the active
Gentle Shell version, or the highest valid runtime when that version is unavailable.

## Daemon: serve

The PWA is off by default. To enable it, set both `--pwa-listen <address:port>` and
`--pwa-name <name>`, or `NOVA_PWA_LISTEN` and `NOVA_PWA_NAME`. The address must be a
Tailscale IPv4 address and the name must be the machine's Tailscale DNS name. Empty settings
turn it off; incomplete or invalid settings disable only the PWA. Its certificate and private
issuer files live under `<state>/pwa`. Core uses Tailscale for certificate renewal if available.
Run `sudo tailscale set --operator=<user>` to permit that user to obtain certificates without
running core as root. The DNS name appears in public certificate-transparency logs.

`nova-core serve --state-dir <dir> --listen <addr>[,<addr>...] [--admin-listen <ip:port>] [--announcement-idle-secs <seconds>]` loads the initialized identity and
store, resets stale online presence, and accepts approved nodes over CNSA mTLS. `--listen` can also be repeated.

The separate administration HTTPS listener is off by default. `--admin-listen` (or
`NOVA_ADMIN_LISTEN` if the flag is absent) accepts a private IPv4 address, or loopback for tests.
It binds only after web credentials exist. By default peers must share its /24 network;
`NOVA_ADMIN_NET` selects an allowed peer IPv4 CIDR, which need not contain the listener.
Only private home peers are accepted, plus loopback peers for a loopback listener. A CIDR may
include other addresses, but it must overlap an accepted range. An empty `NOVA_ADMIN_LISTEN`
disables the web; an invalid address or network disables only the web and is reported in the log and
`nova web status`. The listener serves the administration pages and exposes login, session, and
logout API routes. Successful login and session responses include the process-local `instance` ID.
All listeners are bound before serving; failure to bind any address fails startup. Their actual addresses are
included in the signed pairing bundle in configuration order, so put the LAN address first. Use explicit,
reachable addresses rather than wildcard addresses for pairing. The Linux service passes `NOVA_LISTEN` to
`--listen`; a comma-separated value needs no service-file change. The server certificate must already contain
every dialed address as a SAN: this option does not change or reissue the certificate. Bind only
LAN/Tailscale addresses; the listener does not enforce a network range. Hello and disconnect
transitions are audited; SIGINT/SIGTERM stop the listener and active sessions. Queued work
is delivered on reconnect. Inventory reports update `nodes.inventory_json` and are audited;
final exec/fs results and correlated errors finish running tasks owned by the reporting node
and are audited. Exit codes are stored on tasks; result details and error codes are in the audit
because tasks have no result field. Stream output and non-final fs results are ignored for now.
Unknown certificates are rejected as not enrolled (the link dialer can retry); revoked
certificates are refused permanently. `daemon::serve::start` exposes an in-process handle.
Proactive attention announcements wait until the conversation is idle; `--announcement-idle-secs`
sets the idle interval (default 120 seconds).

## Control connections

Approved controls connect over mTLS and are tracked separately from node delivery sessions.
They retain heartbeats and can list, resolve, or dismiss attention items; requests are handled
independently and replies reference the request envelope. Text input streams tool and text
deltas followed by a final answer or service error. The link rejects oversized text with a
correlated `error: invalid` before dispatch. Attention updates and brain asks are audited as
`control:<id>`. Controls can list, open, send, read, answer, and close sessions on nodes.
Each connection permits four concurrent requests; additional requests receive `busy`.
Wire minor 6 `control.text.cancel` cancels a matching in-flight chat on that connection,
audits the ask as `cancelled`, and sends a terminal text error with code `cancelled` on
the original ref. Unknown refs are ignored.
Attention changes are broadcast to online controls with updated open-item counts. Pushes are
not replayed on connect; a lagging control skips missed changes and clients re-list on reconnect.

Persona changes are applied and reported as successful even if their audit append fails: the
setting is already persisted in separate files, so reporting the whole change as failed could
mislead callers into retrying an applied operation. Core logs `settings persona audit failed`
with the actor, persona and error for operator investigation; in this case the audit trail is
incomplete and the caller receives no audit warning. Restart and change notifications still occur.

## Administration web credentials

Use `nova web status` and `nova web password [--user NAME]` on the core host to inspect or
change the single web account. Passwords are read from the terminal without echo or from stdin,
not arguments. The core stores an Argon2id hash; changing credentials closes open sessions.
When enabled, the web shows home status, devices and paginated web activity after sign-in.
Activity omits message contents and credentials. Removing a device requires confirming its
current name and closes its active connection. Pairing is available through the web and requires
fingerprint confirmation. A device paired through the web is not made an approver.

## Operator socket

On Unix, `serve` listens at `<state-dir>/operator.sock` with mode `0600` for the core user. A stale socket is removed on startup only if connecting is refused; a live listener or non-socket path is never replaced. At shutdown core removes each operator socket only if its device and inode still match the one it bound. The socket may remain after shutdown and is recovered on the next start. Serve refuses a state directory with group or other permission bits; the private directory protects the bind-to-chmod interval. Each peer's UID must match the core's effective UID. Requests are limited to 64 KiB per line; oversized requests receive `invalid: request too large` and the connection closes.

An operator socket path exceeding the platform Unix socket limit is refused before bind with a path-and-limit diagnostic. Accept failures use capped exponential backoff; shutdown interrupts that wait and cancels in-flight operator requests, including pairing. Storage failures are logged with their operation and cause; only a poisoned store lock is reported as `store unavailable`.

The local protocol is newline-delimited JSON. Requests may include `actor`, either `operator` (the default) or `mcp`; other values are rejected. Dispatch audit entries use that actor, while core-initiated cleanup and delivery retain `core`. `node.list` accepts `pending`; `node.add` takes `address` and returns `pending_node`; `node.approve` takes `node_id`, `fingerprint` for ordinary nodes, and optional `role`, returning `node` with id and role; children instead require no fingerprint and an approved, non-revoked parent. Child approval atomically records the child and audit entry and consumes the pending row without issuing a certificate. An announcement from the current live parent session makes the child online immediately and triggers queued delivery; otherwise it stays offline until its next report. The latest pending inventory is retained on approval. Lists include `parent` (null for top-level nodes); `node.revoke` takes `node_id`, atomically revokes all its certificates, marks it revoked, audits the action, and closes its live session. Responses echo `id` and contain `ok` or an error code and message. Unknown operations return `unsupported`. Pairing uses a separate SQLite handle and the loaded CA. The bundle advertises the actual listen socket address; configure a reachable non-wildcard address for remote clients.

`attention` with `action: "list"` returns `items` and `counts`; optional `all: true` includes resolved items, while counts always use open items. `action: "resolve"` or `"dismiss"` requires the numeric `attention_id` of the item, and resolve accepts an optional `note`. The request `id` is a separate correlation value echoed in the response, as for `session` requests; it never identifies an attention item. Responses report `not_found` for unknown items and `invalid` for already resolved items. Detail and notes are stored or returned locally, never in audit entries: audit stores only SHA-256 prefixes and character counts.

`http.request` is available on both operator sockets. It accepts `method` (GET, HEAD, POST, PUT, PATCH or DELETE), `url`, `headers`, optional UTF-8 `body` (up to 32,768 bytes; not for GET or HEAD), and `timeout_secs` (1–120, default 30). At least one header must reference a vault secret as `${secret:NAME}`; every referenced secret must approve the exact origin and contain at least four bytes. Core supplies transport headers, verifies TLS, does not follow redirects or retry, and permits at most eight requests at once. Responses include status, selected headers, a UTF-8 or base64 body, and a truncation flag; response bodies are limited to 262,144 bytes. Disconnect or shutdown cancels the request. After sending starts, an error does not establish whether the destination completed it; check before retrying. Audit records only actor, secret names, method, origin and outcome.

If the store lock is unavailable, the request fails with `Almacenamiento no disponible` and logs `secret vault: http: store unavailable`. Before sending, connection failures distinguish DNS, inaccessible or refused connections, and invalid TLS; a deadline before sending has its own timeout message. Compressed responses are refused with the destination's status and a warning that the request was sent; the status is audited. Cancellation marks a secret used only if sending began. Reply writes have a 10-second deadline and stop at shutdown; a separate limit of 16 requests with pending replies bounds retained responses, returning busy when full. Abandoned replies log only the reason. Audit failures are logged and do not prevent delivery of the reply.

Masking covers literal secret values only, not encoded or transformed forms. Approving a destination allows use of everything the key permits at that destination; grant access accordingly.

`brain.ask` takes a non-empty `message` of at most 48 KiB and optional `timeout_secs` (1–1800, default 300), including time spent waiting for another ask. The encoded JSON request must also fit the 64 KiB line limit. It streams `tool` events with `name` and `text` events with `delta`, followed by an `answer` event with `text` and `aborted`, or an error. Each request is audited with the actor, outcome, the first 16 hex digits of the message SHA-256, and its character count; the message itself is not recorded.

`exec` takes `node`, a non-empty `argv` array, and optional `cwd`, `timeout_secs`, and `queue_ttl_secs`. It exclusively occupies the connection until completion. Responses echo the request `id`: `accepted` or `queued`, then `stdout`/`stderr` events with decoded lossy UTF-8 `data`, and one final `exit` event (`ok`, `code`, `timed_out`, `cancelled`) or `ok: false` error. A disconnected operator drops its subscription, not the task. Queued and running streams inherit the bounded subscriber semantics described below; output may be dropped under backpressure.

`inventory` takes `node` and returns `inventory` as stored JSON and `updated_at` as UTC Unix seconds (null if unknown), or `not_found` for an unknown node or one without inventory. With `refresh: true`, it dispatches an interactive inventory request and returns the correlated report; an offline node is rejected.

The operator socket accepts `{"id":1,"op":"fs","action":"list","node":"desk","path":"/tmp"}` for an interactive directory listing. The final response contains `entries` with `name`, `kind`, `size` and `mtime` (Unix milliseconds); unknown kinds are reported as `unknown`. For reading, `{"id":1,"op":"fs","action":"read","node":"desk","path":"/tmp/file","offset":0,"length":262144}` returns one final response with `data_base64`, or an error. A decoded chunk shorter than the requested length indicates EOF. For writing, `action: "write"` takes `node`, `path`, a random `transfer` id shared by all chunks, zero-based `seq`, `data_base64`, `last`, and `write_mode` (`create` or `overwrite`). Each chunk has its own interactive response; the first envelope uses the transfer id and subsequent envelopes reference it. Chunked writes require wire minor 1 and are never queued; abandoned staged transfers expire on the node. Requests remain subject to the 64 KiB line limit. Other filesystem operator actions are not implemented yet.

## Schema

Versioned with `PRAGMA user_version` (`SCHEMA_VERSION = 5`). Version 5 adds the attention queue with a partial unique index for open items. Version 4 adds nullable `nodes.inventory_updated_at`; existing inventory retains an unknown timestamp. Version 3 adds nullable `pending_nodes.inventory_json`, moving legacy child JSON out of `pairing_endpoint`. Version 2 adds nullable
`pending_nodes.parent_id` without rebuilding the table; existing rows retain NULL. `Store::open` applies pending
migrations in one transaction, so re-opening is idempotent; a database newer than the code is
refused (`Error::UnsupportedSchema`). Foreign keys are on.

Tables: `nodes`, `pending_nodes`, `certificates`, `audit_log`, `tasks`, `settings` (columns as in §7)
plus `revoked_serials` (implementation detail, not in §7). Every TEXT primary key is `NOT NULL`.
Timestamps are UTC Unix seconds (INTEGER) supplied by the caller. `tasks.ttl` is in seconds.
Deleting a node cascades to its `certificates` and `tasks`; `audit_log` has no FK and is untouched.

**Migration v1 was edited in place before release** (commit c933bab added the NOT NULL keys,
`revoked_serials` and the audit triggers to v1 without bumping `SCHEMA_VERSION`). Any development
database created before c933bab keeps the old schema and `Store::open` will not upgrade it:
delete and recreate it.
**Edited in place again** (commits after c933bab, up to the role commit on `feat/phase-1`; still no
deployed databases): v1 now also carries `nodes.role`, `certificates.role` (both `NOT NULL DEFAULT
'node'`, `CHECK IN ('node','control')`) and `pending_nodes.app` (`'client'|'control'`, default
`'client'`) / `pending_nodes.role` (nullable, set at approval). Any database created from
c933bab until then must be recreated.

## Roles (nova-control §4, §14)

`Role::{Node, Control}` and `App::{Client, Control}` are storage-local enums (no dependency on
`nova-proto`). `nodes.role` is authoritative; `certificates.role` is stored as given (no
cross-table check yet). `Store::list_nodes_by_role`, `Store::list_pending_by_app` filter lists;
`Store::exec_target(id)` returns only role `node` (a control gives `NotFound`, same as an unknown
id) and must be used for exec/fs targeting, while `get_node` is unrestricted. Not yet added
(later phases): `nodes.capabilities_json`, `nodes.user_id`, and the `focus`, `presence`,
`tracked_sessions`, `notifications`, `confirmations`, `utterances`, `avatar_*` tables.

## File mode

On Unix, `Store::open(path)` works through a single opened file handle (no path-based check
afterwards, so no TOCTOU window and no chmod of a swapped-in symlink):

- a missing file is created with mode `0600`;
- an existing file is opened read-only (never `write(true)`), so a read-only archive (e.g. `0444`)
  opens and `verify_chain` works; it needs no write transaction when the schema is current;
- group/other bits of an existing file are cleared (`0644` becomes `0600`; `0444` becomes `0400`,
  it is not made writable);
- if the bits cannot be cleared (e.g. the file belongs to another user) `open` still succeeds and
  the reason is returned by `Store::warnings()`; callers should log it;
- `:memory:`, the empty path and `file:` URIs skip all of this and create no file.

## Certificate renewal

Authenticated node and control sessions using protocol minor 12 can renew their own certificate
with their enrolled key. Renewal leaves the previous certificate valid until expiry, so a lost
reply can be recovered by requesting another certificate. Issuance is limited to five per node
per 24 hours; revocation invalidates the node's certificates. Core checks certificate expiry at startup and hourly, raising a Spanish attention warning when the newest certificate has seven days or less remaining. Successful renewal or revocation promptly clears the warning; equipment that remains offline until its certificate expires must be paired again.

Restoring a `core.db` backup taken before a renewal makes the renewed certificate unknown to core; the affected equipment must be paired again.

## Certificate revocation

Triggers copy every revocation (on insert or update of `certificates.revoked_at`) into the
append-only `revoked_serials` table, which has no FK to `nodes`, so a revoked serial stays revoked
after `delete_node` (§4.2 step 10). `Store::cert_status(serial)` returns `CertStatus::{Valid,
Revoked, Unknown}`. **Authentication code must fail closed**: accept only `Valid`; reject `Revoked`
and `Unknown` (never issued, or removed while not revoked). `revoke_certificate` is one atomic
`UPDATE ... AND revoked_at IS NULL`; the first revocation is kept.

## Tasks and pending nodes

Task transitions are single `UPDATE ... WHERE state IN (allowed sources)` statements, so concurrent
connections cannot both win. `start_task(id, now)` also refuses a queued task whose TTL elapsed at
`now`, with an `InvalidState` message saying "TTL elapsed" (a wrong-state refusal says
"<from> -> <to> not allowed"). `insert_pending(p, now)` atomically replaces an expired entry with the same id or
fingerprint. `upsert_pending_child` inserts or refreshes a relayed child of an approved,
non-revoked node. It uses address `via <parent>`, a separate inventory column for the latest relayed inventory JSON, and the synthetic
fingerprint `child:<parent>/<child>`; refresh preserves `first_seen`. This is storage support
and operator approval records the child; requests route through the parent session. Invalid enum text stored in the database surfaces as `Error::Corrupt`.

## Audit chain

`audit_log` is append-only: the only write API is `Store::append_audit`, and SQL triggers
(`audit_log_no_update`, `audit_log_no_delete`) abort UPDATE/DELETE.

- `seq` starts at 1 and increases by 1 with no gaps; a BEFORE INSERT trigger
  (`audit_log_next_seq_only`) rejects any `seq` other than `max(seq)+1` (genesis: 1), which also
  blocks `INSERT OR REPLACE` (REPLACE's implicit delete does not fire DELETE triggers).
- The first entry's `prev_hash` is `GENESIS_PREV_HASH` (64 `0` characters).
- `hash` = lowercase hex SHA-256 of: `"nova-audit-v1\0"`, `seq` and `ts` as big-endian i64, then
  `actor`, `action`, `target_node` (byte 0 = none, byte 1 + string = some), `params_json`,
  `outcome`, `prev_hash`; each string is a big-endian u64 byte length followed by UTF-8 bytes.
- `verify_chain()` streams the rows and returns `Valid { entries }` or `Broken { seq, reason }` for
  the first bad seq (`MissingSeq`, `HashMismatch`, `PrevHashMismatch`, `UndecodableRow`).

### What the chain does and does not detect

The chain detects edits, deletions, reordering and insertions in the middle of the log by someone
who does not recompute hashes. It does **not** detect, from inside the database:

- a **full-suffix rewrite**: an attacker with write access to the file who edits a row and
  recomputes every later `prev_hash`/`hash` produces a chain that verifies as `Valid`;
- **tail truncation**: removing the last N rows leaves a valid shorter chain.

Detecting these needs an external anchor, e.g. periodically exporting the head hash (`seq`, `hash`)
off-host or to write-once storage and comparing it with the database (§5.3: shipping the log
off-host is a later hardening item). Triggers can also be dropped by anyone with write access to
the file, so they only guard against accidental or API-level misuse.

## Transactions (`Store::transaction`)

`Store::transaction(|store| ...)` runs the closure in one SQLite `BEGIN IMMEDIATE` transaction:
`Ok` commits, `Err` or a panic rolls everything back. Nested calls are savepoints (an inner `Err`
undoes only the inner work). `append_audit` and `insert_pending` use it too, so they join an
enclosing transaction instead of opening their own. The audit triggers and the hash chain work
unchanged inside it. Because the write lock is taken up front, concurrent connections to the same
file serialize (up to the 5 s busy timeout) and every read inside sees state no one else can change
before the commit. A `Store` is `Send` but not `Sync`; use one handle per thread.
`Store::transition_node_status(id, from, to)` is the conditional status update (returns whether this
call changed it); `Store::requeue_task(id, now)` is `running -> queued` for an opted-in, unexpired task.

## Runtime bookkeeping (`runtime`, design §6.3)

`runtime::Runtime::new(&Store)`: pure bookkeeping, no sockets or timers; every call takes `now`.
Depends on `nova-proto` only for `ErrorCode`. **`node_online`, `node_offline`, `dispatch` (every
branch), `sweep`, `reset_all_offline` and `requeue_undelivered` are each one `Store::transaction`**:
a state change and its audit entries commit or roll back together (a failing audit append leaves no
changed node or task). Storage errors are returned as `Err`; they never silently skip delivery.

- `node_online(id, now)`: after `hello`. The offline -> online change is a conditional update, so of
  several concurrent hellos exactly one gets `Reconnect.transitioned == true` and audits
  `node.online`; a repeated hello just moves `last_seen`. It then sweeps expired tasks (audited
  `task.expired`) and, in the same transaction, starts the node's still-valid queued tasks
  (audited `task.dequeued`), returning them oldest first in `Reconnect.deliver`. A concurrent
  `dispatch` therefore either queued before the drain (and is drained) or sees the node online (and
  is delivered): a task is never stranded `queued` on an online node and never delivered twice.
  Revoked or unknown nodes, and a child with an ancestor that is not online, are an `Err` and
  nothing changes.
- `node_offline(id, reason, now)`: on the Offline event / EOF. Marks the node and its online
  descendants offline (audited `node.offline` with the reason); a revoked node stays revoked.
  `reset_all_offline(now)` does the same for every online node at core start.
- `dispatch(DispatchRequest, now)` returns `Dispatch::Deliver(task)` (online; a `running` task row
  is stored), `Queued(task)` (offline and `queue_ttl_secs = Some(ttl > 0)`), or
  `Rejected { code, message }`: `ErrorCode::Offline` (offline, not queued; nothing stored, audited
  `task.rejected`), `Invalid` (a supplied ttl <= 0, checked before the online/offline branch, so
  also for an online node; nothing stored), `NotFound` (unknown, revoked or control target, via
  `Store::exec_target`; any other storage error is `Err`).
- `sweep(now)` expires every queued task with `created_at + ttl <= now` (all nodes) through
  `Store::take_expired` (an `expire_queued` that returns the rows), audits each, returns them.

### Live dispatch and subscriptions

`daemon::serve::ServeHandle::dispatch(request, envelope).await` combines the runtime decision
with delivery to the live session. The request id, node, kind and serialized envelope must agree;
otherwise it returns an error without dispatching. `Dispatched.outcome` is `Deliver`, `Queued`,
or `Rejected`; accepted tasks also have a bounded `subscriber` receiving matching inbound
envelopes in arrival order. The sender closes after `exec.result`, final `fs.result`, or `error`.
Terminal results are forwarded only after their task and audit transaction commits. If persistence
fails, core logs the failure, sends an `internal` error referring to the task (best effort), and
closes the subscriber; the task remains `running` for later recovery. Queued tasks retain their
subscriber across reconnect. Live delivery waits up to 10 seconds for session capacity, without
holding the store lock. A timeout on a reachable node fails the task and returns `busy`, even for
queue-opted-in tasks; a missing or closed session uses the runtime's offline requeue/fail rules.
If a session is replaced during that wait, dispatch retries the current sender within the original
deadline; a disconnect does not close the subscriber while that dispatch remains in flight. Once a
session write starts, it completes or reaches nova-link's size-scaled write deadline before shutdown,
revocation or replacement is handled, avoiding cancellation of a possibly delivered frame. Thus a
session already mid-write can take up to that write deadline to observe revoke or shutdown. Cancelling dispatch before hand-off removes its subscriber and applies the runtime's
undelivered requeue/fail rules; after hand-off the session owns delivery. Recovery on cancellation
is best effort if storage or the shared lock fails, and such failures are logged.
Subscriber sends never block: stream messages may be dropped under backpressure (the first drop and final per-task count are logged),
while one channel slot is reserved for the terminal envelope. A closed receiver cannot receive it.
Terminals for tasks that were not running are ignored rather than closing their subscriber.
Every 30 seconds the daemon sweeps expired queued tasks, skipping ticks while a previous sweep is still running, and closes subscribers of terminal tasks
with an `offline` error (`task expired` or `task <state>`). A node disconnect closes subscribers
of its non-queued running tasks with `offline: node went offline`; queue-opted-in subscribers remain.
Undeliverable queued requests can close without a terminal envelope. The stream is in-memory and
does not survive core restart.

### Child nodes

Revoking a parent through the operator socket revokes its direct children in the same transaction,
with a `node.revoke` audit entry for each. Revoking a child does not revoke its parent or siblings.
An inventory report from a valid, unapproved child over its authenticated parent session creates
or refreshes a pending child, expiring 24 hours after the latest report. Creation is audited as
`child.announce`; refreshes (including changed fields) are not audited. Operator approval is supported. An approved, non-revoked direct child's inventory report updates its
inventory and presence; its streams and results are accepted only for its own tasks, with the same
persistence and subscriber rules as direct nodes. Other child envelopes are dropped and audited as
`child.refused`, including attempts to address a parent's or another node's task. On parent disconnect,
online descendants go offline and their interactive subscribers receive the same offline handling.
Child-targeted requests retain the full child path and are sent through the parent's session. A child inventory report brings it online and drains its queued requests.

A child (e.g. `win-desktop/wsl`) is an ordinary row with `parent_id`; it is reachable only through its
ancestors. Rule: a child can be `online`, and can be a dispatch target, **only while all its
ancestors are online**. A parent going offline takes its descendants offline; a parent coming online
does not bring children online; a child `hello` while an ancestor is offline is refused with an
error and changes nothing (no status, `last_seen` or audit). `dispatch` also treats a child whose
ancestor is not online as offline (reject, or queue if opted in).

### Recovery of undelivered tasks

`dispatch`/`node_online` mark a task `running` before the caller sends it. If the send fails the
caller calls `requeue_undelivered(node, task_ids, now)` (after `node_offline` if the link is gone).
Per task, following §6.3/D11: an opted-in task (`ttl` set) whose TTL has not elapsed and whose node
is not online goes back to `queued` (audited `task.requeued`, delivered on the next hello);
anything else, including an undelivered task for a revoked node, is marked `failed` (audited `task.undelivered`), because an interactive command must
never run hours later and requeueing on an online node would strand it. Tasks no longer `running`
are skipped; an unknown task or one of another node is an `Err` and nothing changes.

**At-least-once:** a failed send may still have reached the node (the error can be a lost ack, a
half-written frame, or a link that died after the client read it), so an opted-in task that is
requeued can run twice. Opting in to a queue (`--queue --ttl`) therefore means accepting possible
duplicate execution; interactive tasks (no TTL) are failed, never rerun. `dispatch` stores the
validated TTL on a delivered task too, and a requeue keeps the original `created_at` (the TTL clock
does not restart). "Online" here is the dispatch rule: the node and all its ancestors are online.

**Transaction ended by SQLite:** if SQLite itself ends the transaction (e.g. a trigger's
`RAISE(ROLLBACK)`), `Store::transaction` returns `Error::InvalidState` from the inner level and
refuses further nested work instead of continuing outside a transaction; rollback failures are
reported, never swallowed.

**Limitation:** the protocol (§6.2) has no delivery acknowledgement, so core cannot tell a task that
was sent but never read from one the client is already executing. `node_offline` therefore does
**not** requeue running tasks (the client keeps running them and replays output after reconnect,
§6.3); only the caller, which knows a send failed, can recover them. Tasks `running` for a client that
never answers stay `running` until a result arrives.
- Deliver-now tasks are not audited here; the daemon audits received results.

## Pairing (`pairing`, design §4.2-§4.3, nova-control §4.1)

`pairing::Pairing::new(&Mutex<Store>, &Ca, PairingConfig)` (the mutex is never held across a network wait).
`register(&Announcement, source, now)` (mDNS/relay) and `async add(address, now)` (`nova node add`, source `manual`)
create a `pending_nodes` row (audited `pairing.pending`; expiry 24 h). A live entry with the same fingerprint is
returned as is, with a different endpoint saved as a fallback (audited `updated: fallback`); the original address and endpoint remain primary. The fallback is tried only if the primary is unreachable, and both are pinned to the reviewed TLS key. Fallbacks use namespaced `pairing.fallback.<id>` settings rather than a schema migration: they are optional discovery hints, not authority, and each carries the fingerprint, primary endpoint and expiry of the pending row. A hint is ignored unless all three still match. Only one hint per id is retained; stale settings may remain after expiry or approval but cannot authorize a different key, and a later re-announcement overwrites the hint.
Repeated identical fallback hints do not cause another write or audit. Failed manual adds are best-effort audited as `node.add`; an unreachable address has its own `AddUnreachable` error.
A live entry with the same id but **another fingerprint** (the client was reset) is replaced (audited
`replaced: fingerprint <old> -> <new>`): it was never approved, and approval always pins the fingerprint shown at
in `--fingerprint`, nothing transfers. A node already recorded with that id stays a `Conflict`. The id is derived from the
name (lowercase, other characters `-`; controls only `[a-z0-9-]`).
`async approve(id, expected_fingerprint, role, now)`: accepts case-insensitive hexadecimal fingerprints with colons and whitespace ignored, requiring exactly 96 hex digits. Refusals (including malformed input, missing or expired entries and changed fingerprints) are best-effort audited. It refuses an expired entry (`Expired`) and a role that differs from the announced app
(`RoleMismatch`, nothing is sent), connects once pinned to the approved fingerprint, issues the certificate from the
client's CSR, sends the signed bundle, and **after the client reports Bound** records pending removal, node,
certificate and the `node.approve` audit in one transaction. That transaction verifies the issued certificate's key fingerprint and deletes the pending row only if both id and fingerprint still match; a replacement during the exchange is retained, no node or certificate is recorded, and the refusal audit includes the issued serial. If that transaction fails the issued certificate is
unknown to the store (`cert_status` = `Unknown`, rejected), a best-effort `node.approve` audit row
`failed: record: ...` keeps the issued serial and fingerprint. Recovery from a lost acknowledgement or record failure is `nova-client reset` followed by re-approval.
- **Reached Bound client.** A matching pinned CA fingerprint reports that the node is bound to this core but unrecorded, with reset and re-approval as recovery. A different core is "client already bound to another core" (`refused: already_bound`, audited).
- **Unreachable.** A Bound client closes its listener for good (§4.3), so a second core's approve normally gets a
  refused/timed-out TCP connect: `PairingError::Unreachable` ("node <id> is unreachable ...: it may be powered off or
  already bound to another core; run `nova-client status` ..."), audited `failed: unreachable`. The explicit
  `already_bound` answers only occur when a listener is actually reached. Manual `add(address)` instead reports the unreachable address without suggesting it is bound.

Direct mutating `Store` methods now also refuse (`InvalidState`) when called inside `transaction` after SQLite
ended it (`RAISE(ROLLBACK)`), instead of autocommitting.
