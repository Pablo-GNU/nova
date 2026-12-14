# nova-core (storage)

SQLite storage for nova-core, per `docs/design/phase-1.md` §7 and §5. Library only.

## Schema

Versioned with `PRAGMA user_version` (`SCHEMA_VERSION = 1`). `Store::open` applies pending
migrations in one transaction, so re-opening is idempotent; a database newer than the code is
refused (`Error::UnsupportedSchema`). Foreign keys are on.

Tables: `nodes`, `pending_nodes`, `certificates`, `audit_log`, `tasks`, `settings` (columns as in §7).
Timestamps are UTC Unix seconds (INTEGER) supplied by the caller. `tasks.ttl` is in seconds.
Deleting a node cascades to its `certificates` and `tasks`; `audit_log` has no FK and is untouched.

## Audit chain

`audit_log` is append-only: the only write API is `Store::append_audit`, and SQL triggers
(`audit_log_no_update`, `audit_log_no_delete`) abort UPDATE/DELETE.

- `seq` starts at 1 and increases by 1 with no gaps.
- The first entry's `prev_hash` is `GENESIS_PREV_HASH` (64 `0` characters).
- `hash` = lowercase hex SHA-256 of: `"nova-audit-v1\0"`, `seq` and `ts` as big-endian i64, then
  `actor`, `action`, `target_node` (byte 0 = none, byte 1 + string = some), `params_json`,
  `outcome`, `prev_hash`; each string is a big-endian u64 byte length followed by UTF-8 bytes.
- `verify_chain()` returns `Valid { entries }` or `Broken { seq, reason }` for the first bad seq
  (`MissingSeq`, `HashMismatch`, `PrevHashMismatch`). Dropping the tail is not detectable in-database
  (§5.3: ship the log off-host later).
