# nova-core (storage and runtime bookkeeping)

SQLite storage for nova-core, per `docs/design/phase-1.md` §7 and §5. Library only.

## Schema

Versioned with `PRAGMA user_version` (`SCHEMA_VERSION = 1`). `Store::open` applies pending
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
fingerprint. Invalid enum text stored in the database surfaces as `Error::Corrupt`.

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

## Runtime bookkeeping (`runtime`, design §6.3)

`runtime::Runtime::new(&Store)`: pure bookkeeping, no sockets or timers; every call takes `now`.
Depends on `nova-proto` only for `ErrorCode`.

- `node_online(id, now)`: after `hello`. Sets status `online`, `last_seen`, audits `node.online`
  (only on a real transition; a repeated hello just moves `last_seen`), sweeps expired tasks
  (audited `task.expired`), then starts the node's still-valid queued tasks (`start_task(now)`,
  audited `task.dequeued`) and returns them oldest first in `Reconnect.deliver`. Revoked or
  unknown nodes are an `Err` and nothing changes.
- `node_offline(id, reason, now)`: on the Offline event / EOF. Marks the node and its online
  descendants offline (audited `node.offline` with the reason); a revoked node stays revoked.
  `reset_all_offline(now)` does the same for every online node at core start.
- `dispatch(DispatchRequest, now)` returns `Dispatch::Deliver(task)` (online; a `running` task row
  is stored), `Queued(task)` (offline and `queue_ttl_secs = Some(ttl > 0)`), or
  `Rejected { code, message }`: `ErrorCode::Offline` (offline, not queued; nothing stored, audited
  `task.rejected`), `Invalid` (ttl <= 0), `NotFound` (unknown, revoked or control target, via
  `Store::exec_target`).
- `sweep(now)` expires every queued task with `created_at + ttl <= now` (all nodes) through
  `Store::take_expired` (an `expire_queued` that returns the rows), audits each, returns them.
- Child nodes (e.g. `win-desktop/wsl`) are ordinary rows with `parent_id`; a parent going offline takes
  its descendants offline, a parent coming online does not bring children online.
- Not here: deliver-now tasks are not audited (exec/fs auditing belongs to T6), and no link to
  `nova-link` yet; the caller maps session events to these calls.
