CREATE TABLE nodes (
    id TEXT NOT NULL PRIMARY KEY,
    display_name TEXT NOT NULL,
    parent_id TEXT REFERENCES nodes(id),
    os TEXT NOT NULL,
    user TEXT NOT NULL,
    host TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'node' CHECK (role IN ('node','control')),
    status TEXT NOT NULL CHECK (status IN ('online','offline','revoked')),
    bound_at INTEGER NOT NULL,
    last_seen INTEGER,
    client_version TEXT,
    inventory_json TEXT
);
CREATE TABLE pending_nodes (
    id TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL,
    address TEXT NOT NULL,
    pairing_endpoint TEXT NOT NULL,
    os TEXT NOT NULL,
    user TEXT NOT NULL,
    fingerprint TEXT NOT NULL UNIQUE,
    app TEXT NOT NULL DEFAULT 'client' CHECK (app IN ('client','control')),
    role TEXT CHECK (role IS NULL OR role IN ('node','control')),
    source TEXT NOT NULL CHECK (source IN ('mdns','manual','local','relayed')),
    first_seen INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE TABLE certificates (
    serial TEXT NOT NULL PRIMARY KEY,
    node_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'node' CHECK (role IN ('node','control')),
    fingerprint TEXT NOT NULL,
    bundle_sent_at INTEGER,
    not_before INTEGER NOT NULL,
    not_after INTEGER NOT NULL,
    revoked_at INTEGER,
    revoke_reason TEXT
);
CREATE TRIGGER certificates_role_matches_node_ins BEFORE INSERT ON certificates
WHEN EXISTS (SELECT 1 FROM nodes WHERE id = NEW.node_id AND role <> NEW.role)
BEGIN SELECT RAISE(ABORT, 'certificate role must match node role'); END;
CREATE TRIGGER certificates_role_matches_node_upd BEFORE UPDATE OF role, node_id ON certificates
WHEN EXISTS (SELECT 1 FROM nodes WHERE id = NEW.node_id AND role <> NEW.role)
BEGIN SELECT RAISE(ABORT, 'certificate role must match node role'); END;
CREATE TABLE revoked_serials (
    serial TEXT NOT NULL PRIMARY KEY,
    revoked_at INTEGER NOT NULL,
    reason TEXT
);
CREATE TRIGGER revoked_serials_no_update BEFORE UPDATE ON revoked_serials
BEGIN SELECT RAISE(ABORT, 'revoked_serials is append-only'); END;
CREATE TRIGGER revoked_serials_no_delete BEFORE DELETE ON revoked_serials
BEGIN SELECT RAISE(ABORT, 'revoked_serials is append-only'); END;
CREATE TRIGGER certificates_record_revocation_ins AFTER INSERT ON certificates
WHEN NEW.revoked_at IS NOT NULL
BEGIN
    INSERT OR IGNORE INTO revoked_serials (serial, revoked_at, reason)
    VALUES (NEW.serial, NEW.revoked_at, NEW.revoke_reason);
END;
CREATE TRIGGER certificates_record_revocation_upd AFTER UPDATE OF revoked_at ON certificates
WHEN NEW.revoked_at IS NOT NULL
BEGIN
    INSERT OR IGNORE INTO revoked_serials (serial, revoked_at, reason)
    VALUES (NEW.serial, NEW.revoked_at, NEW.revoke_reason);
END;
CREATE TABLE audit_log (
    seq INTEGER PRIMARY KEY,
    ts INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    target_node TEXT,
    params_json TEXT NOT NULL,
    outcome TEXT NOT NULL,
    prev_hash TEXT NOT NULL,
    hash TEXT NOT NULL
);
CREATE TRIGGER audit_log_no_update BEFORE UPDATE ON audit_log
BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;
CREATE TRIGGER audit_log_next_seq_only BEFORE INSERT ON audit_log
WHEN NEW.seq IS NOT COALESCE((SELECT MAX(seq) FROM audit_log), 0) + 1
BEGIN SELECT RAISE(ABORT, 'audit_log seq must be max(seq)+1'); END;
CREATE TRIGGER audit_log_no_delete BEFORE DELETE ON audit_log
BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;
CREATE TABLE tasks (
    id TEXT NOT NULL PRIMARY KEY,
    node_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    request_json TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued','running','done','failed','expired','cancelled')),
    created_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    exit_code INTEGER,
    ttl INTEGER
);
CREATE INDEX tasks_node_state ON tasks(node_id, state);
CREATE TABLE settings (
    key TEXT NOT NULL PRIMARY KEY,
    value TEXT NOT NULL
);


ALTER TABLE pending_nodes ADD COLUMN parent_id TEXT NULL;
