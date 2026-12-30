//! SQLite storage for nova-core (design §7) and the hash-chained audit log (§5).
//!
//! All timestamps are UTC Unix seconds (`i64`) supplied by the caller, which keeps
//! this module deterministic and free of clock access.

use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::Path;

/// Schema version produced by the last migration in [`MIGRATIONS`].
pub const SCHEMA_VERSION: u32 = 25;

/// `prev_hash` of the first audit entry: 64 ASCII `0` characters.
pub const GENESIS_PREV_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// Ordered migrations; index `i` upgrades `user_version` `i` to `i + 1`.
const MIGRATIONS: &[&str] = &[
    MIGRATION_1,
    "ALTER TABLE pending_nodes ADD COLUMN parent_id TEXT NULL;",
    "ALTER TABLE pending_nodes ADD COLUMN inventory_json TEXT NULL;
     UPDATE pending_nodes SET inventory_json = pairing_endpoint, pairing_endpoint = ''
     WHERE parent_id IS NOT NULL AND pairing_endpoint LIKE '{%';",
    "ALTER TABLE nodes ADD COLUMN inventory_updated_at INTEGER NULL;",
    "CREATE TABLE attention (id INTEGER PRIMARY KEY, node TEXT NOT NULL, session TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, cwd TEXT NOT NULL, detail TEXT, question_id TEXT, since INTEGER NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, resolved_at INTEGER, resolution TEXT);
     CREATE UNIQUE INDEX attention_open ON attention(node, session, kind) WHERE resolved_at IS NULL;",
    "ALTER TABLE attention ADD COLUMN options_json TEXT NULL;",
    "CREATE TABLE scheduled_tasks (
        id TEXT NOT NULL PRIMARY KEY, name TEXT NOT NULL, instruction TEXT NOT NULL,
        cron TEXT NOT NULL, enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
        deliver_ntfy INTEGER NOT NULL CHECK(deliver_ntfy IN (0,1)),
        deliver_voice_device TEXT NULL, deliver_conversation INTEGER NOT NULL CHECK(deliver_conversation IN (0,1)),
        created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, last_run_at INTEGER NULL, next_run_at INTEGER NULL
     );
     CREATE TABLE scheduled_runs (
        id TEXT NOT NULL PRIMARY KEY, task_id TEXT NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
        due_at INTEGER NOT NULL, started_at INTEGER NOT NULL, finished_at INTEGER NULL,
        status TEXT NOT NULL CHECK(status IN ('running','ok','failed','skipped')),
        delayed INTEGER NOT NULL CHECK(delayed IN (0,1)), output TEXT NULL, error TEXT NULL
     );
     CREATE INDEX scheduled_runs_task_started ON scheduled_runs(task_id, started_at DESC);",
    "CREATE TABLE pending_schedule_changes (
        attention_id INTEGER PRIMARY KEY REFERENCES attention(id),
        request_json TEXT NOT NULL, expires_at INTEGER NOT NULL
     );",
    "CREATE TABLE email_accounts (
        id TEXT NOT NULL PRIMARY KEY, name TEXT NOT NULL, address TEXT NOT NULL,
        imap_host TEXT NOT NULL, imap_port INTEGER NOT NULL CHECK(imap_port BETWEEN 1 AND 65535),
        imap_tls TEXT NOT NULL CHECK(imap_tls IN ('tls','starttls')),
        smtp_host TEXT NOT NULL, smtp_port INTEGER NOT NULL CHECK(smtp_port BETWEEN 1 AND 65535),
        smtp_tls TEXT NOT NULL CHECK(smtp_tls IN ('tls','starttls')),
        username TEXT NOT NULL, password_sealed TEXT NOT NULL,
        can_read INTEGER NOT NULL CHECK(can_read IN (0,1)),
        can_send INTEGER NOT NULL CHECK(can_send IN (0,1)),
        can_reply INTEGER NOT NULL CHECK(can_reply IN (0,1)),
        created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
     );",
    "CREATE TABLE email_outbox (
        id TEXT NOT NULL PRIMARY KEY, account_id TEXT NOT NULL,
        kind TEXT NOT NULL CHECK(kind IN ('send','reply')),
        to_json TEXT NOT NULL, cc_json TEXT NOT NULL, subject TEXT NOT NULL,
        body TEXT NOT NULL, in_reply_to TEXT NULL, references_json TEXT NULL,
        requested_by TEXT NOT NULL, created_at INTEGER NOT NULL,
        status TEXT NOT NULL CHECK(status IN ('pending','sent','rejected','expired','failed','unknown')),
        result TEXT NULL, decided_at INTEGER NULL
     );",
    "ALTER TABLE email_accounts ADD COLUMN can_delete INTEGER NOT NULL DEFAULT 0;",
    "CREATE TABLE mcp_servers (
        id TEXT NOT NULL PRIMARY KEY, name TEXT UNIQUE NOT NULL,
        kind TEXT NOT NULL CHECK(kind IN ('local','remote')), description TEXT NOT NULL DEFAULT '',
        enabled INTEGER NOT NULL DEFAULT 1, command TEXT, args_json TEXT NOT NULL DEFAULT '[]',
        url TEXT, env_json TEXT NOT NULL DEFAULT '{}', headers_json TEXT NOT NULL DEFAULT '{}',
        network INTEGER NOT NULL DEFAULT 1, binds_json TEXT NOT NULL DEFAULT '[]',
        created_at INTEGER, updated_at INTEGER
    );
    CREATE UNIQUE INDEX mcp_servers_normalized_name ON mcp_servers(lower(replace(name,'_','-')));",
    "CREATE TABLE file_transfers (
        id TEXT NOT NULL PRIMARY KEY, from_kind TEXT NOT NULL, from_id TEXT,
        to_kind TEXT NOT NULL, to_id TEXT, name TEXT NOT NULL, size INTEGER NOT NULL,
        sha256 TEXT NOT NULL, mime TEXT NOT NULL, path TEXT, conversation TEXT,
        received INTEGER NOT NULL DEFAULT 0,
        state TEXT NOT NULL CHECK(state IN ('receiving','received','delivering','delivered','failed','expired','cancelled')),
        error TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
    );",
    "CREATE TABLE IF NOT EXISTS file_fetches (id TEXT PRIMARY KEY, node_id TEXT NOT NULL, to_kind TEXT NOT NULL, to_id TEXT, dest_path TEXT);",
    "ALTER TABLE file_fetches ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0;",
    "ALTER TABLE file_transfers ADD COLUMN session TEXT NULL;
     ALTER TABLE file_transfers ADD COLUMN note TEXT NULL;",
    "CREATE TABLE secrets (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, sealed TEXT NOT NULL, destinations_json TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, last_used_at INTEGER);",
    "CREATE TABLE pending_secret_proposals (attention_id INTEGER PRIMARY KEY REFERENCES attention(id), payload_json TEXT NOT NULL, expires_at INTEGER NOT NULL);",
    "CREATE TABLE pending_actions (
        attention_id INTEGER PRIMARY KEY REFERENCES attention(id),
        request TEXT NOT NULL, summary TEXT NOT NULL,
        created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('pending','executing'))
    );",
    "CREATE TABLE trust_confirmations (
        node_id TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
        fingerprint TEXT NOT NULL, confirmed_at INTEGER NOT NULL
    );
    CREATE TRIGGER trust_confirmation_revoke AFTER UPDATE OF status ON nodes
    WHEN NEW.status = 'revoked'
    BEGIN DELETE FROM trust_confirmations WHERE node_id = NEW.id; END;",
    "CREATE TABLE push_subscriptions (
        node_id TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
        sealed BLOB NOT NULL, created_at INTEGER NOT NULL
    );
    CREATE TRIGGER push_subscription_revoke AFTER UPDATE OF status ON nodes
    WHEN NEW.status = 'revoked'
    BEGIN DELETE FROM push_subscriptions WHERE node_id = NEW.id; END;",
    "CREATE TABLE pwa_sessions (
        node_id TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
        token_hash BLOB NOT NULL UNIQUE CHECK(length(token_hash)=32),
        created_at INTEGER NOT NULL, last_used INTEGER NOT NULL
    );
    CREATE TRIGGER pwa_session_revoke AFTER UPDATE OF status ON nodes
    WHEN NEW.status = 'revoked'
    BEGIN DELETE FROM pwa_sessions WHERE node_id = NEW.id; END;",
    "ALTER TABLE attention ADD COLUMN question_json TEXT NULL;",
    "ALTER TABLE scheduled_tasks ADD COLUMN voice_targets_json TEXT NULL;
     CREATE TABLE voice_groups (id TEXT PRIMARY KEY, name TEXT NOT NULL, devices_json TEXT NOT NULL, updated_at INTEGER NOT NULL);",
    "CREATE TABLE pending_skill_proposals (attention_id INTEGER PRIMARY KEY REFERENCES attention(id), payload_json TEXT NOT NULL, expires_at INTEGER NOT NULL);
     CREATE TABLE repeated_requests (id INTEGER PRIMARY KEY, actor TEXT NOT NULL, words_json TEXT NOT NULL, created_at INTEGER NOT NULL, offered_at INTEGER NULL);
     CREATE INDEX repeated_requests_actor ON repeated_requests(actor, created_at);",
];

const MIGRATION_1: &str = "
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
";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{entity} not found: {key}")]
    NotFound { entity: &'static str, key: String },
    /// Unique, primary-key, foreign-key or CHECK violation.
    #[error("constraint violated: {0}")]
    Constraint(String),
    #[error("invalid state: {0}")]
    InvalidState(String),
    #[error("database schema version {found} is newer than supported {supported}")]
    UnsupportedSchema { found: u32, supported: u32 },
    /// The database claims the current `user_version` but its tables, columns or
    /// triggers differ from this build's schema (e.g. made by an earlier in-place
    /// edit of migration 1). Detected at open time.
    #[error("database schema drift: {0}")]
    SchemaDrift(String),
    #[error("corrupt stored value: {0}")]
    Corrupt(String),
    #[error("io: {0}")]
    Io(std::io::Error),
    #[error("sqlite: {0}")]
    Sqlite(rusqlite::Error),
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        match &e {
            rusqlite::Error::SqliteFailure(f, msg)
                if f.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                Error::Constraint(msg.clone().unwrap_or_else(|| f.to_string()))
            }
            rusqlite::Error::FromSqlConversionFailure(_, _, inner) => {
                match inner.downcast_ref::<Error>() {
                    Some(Error::Corrupt(m)) => Error::Corrupt(m.clone()),
                    _ => Error::Sqlite(e),
                }
            }
            _ => Error::Sqlite(e),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub use crate::services::schedule_store::{ScheduledRun, ScheduledTask};
pub use crate::services::email_store::{EmailAccount, EmailInput, EmailStore};
pub use crate::services::mcp_store::{Bind, McpInput, McpServer, McpStore, ResolvedMcp, SecretView};
pub use crate::services::mcp_sandbox::bwrap_args;

macro_rules! text_enum {
    ($(#[$m:meta])* $name:ident { $($var:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($var),+ }
        impl $name {
            pub fn as_str(self) -> &'static str { match self { $(Self::$var => $s),+ } }
            fn parse(s: &str) -> Result<Self> {
                match s { $($s => Ok(Self::$var),)+ _ => Err(Error::Corrupt(format!(concat!(stringify!($name), ": {}"), s))) }
            }
        }
    };
}

text_enum!(
    /// Identity role (nova-control §4.2). Stored in `nodes.role` / `certificates.role`;
    /// an absent role means `Node`. Never taken from peer messages.
    Role { Node => "node", Control => "control" }
);
text_enum!(
    /// Program that announced itself for pairing (`pending_nodes.app`).
    App { Client => "client", Control => "control" }
);
text_enum!(NodeStatus { Online => "online", Offline => "offline", Revoked => "revoked" });
text_enum!(PendingSource { Mdns => "mdns", Manual => "manual", Local => "local", Relayed => "relayed" });
text_enum!(TaskState {
    Queued => "queued", Running => "running", Done => "done",
    Failed => "failed", Expired => "expired", Cancelled => "cancelled",
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub id: String,
    pub display_name: String,
    pub parent_id: Option<String>,
    pub os: String,
    pub user: String,
    pub host: String,
    pub fingerprint: String,
    pub role: Role,
    pub status: NodeStatus,
    pub bound_at: i64,
    pub last_seen: Option<i64>,
    pub client_version: Option<String>,
    pub inventory_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingNode {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub address: String,
    pub pairing_endpoint: String,
    pub inventory_json: Option<String>,
    pub os: String,
    pub user: String,
    pub fingerprint: String,
    /// Announced program; the default role at approval.
    pub app: App,
    /// Role chosen at approval; `None` while undecided.
    pub role: Option<Role>,
    pub source: PendingSource,
    pub first_seen: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Certificate {
    pub serial: String,
    pub node_id: String,
    /// Must match the node's role (the database row is authoritative).
    pub role: Role,
    pub fingerprint: String,
    pub bundle_sent_at: Option<i64>,
    pub not_before: i64,
    pub not_after: i64,
    pub revoked_at: Option<i64>,
    pub revoke_reason: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Attention {
    pub id: i64,
    pub node: String,
    pub session: String,
    pub kind: String,
    pub title: String,
    pub cwd: String,
    pub detail: Option<String>,
    pub question_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<nova_proto::QuestionInfo>,
    pub since: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub resolved_at: Option<i64>,
    pub resolution: Option<String>,
}

/// Result of [`Store::cert_status`].
///
/// **Authentication callers must fail closed:** accept a certificate only on
/// [`CertStatus::Valid`]; treat [`CertStatus::Unknown`] exactly like
/// [`CertStatus::Revoked`] (reject).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertStatus {
    /// Issued by this core, not revoked. Says nothing about expiry or node status.
    Valid,
    /// Revoked. Stays revoked after the node record is removed.
    Revoked,
    /// Never issued by this core, or its record was removed while not revoked.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// ULID string chosen by the caller.
    pub id: String,
    pub node_id: String,
    pub kind: String,
    pub request_json: String,
    pub state: TaskState,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub exit_code: Option<i32>,
    /// Queue time-to-live in seconds (column `ttl`); `None` = never expires.
    pub ttl_secs: Option<i64>,
}

/// Audit entry as supplied by the caller; `seq`, `prev_hash` and `hash` are assigned on append.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAuditEntry {
    pub ts: i64,
    pub actor: String,
    pub action: String,
    pub target_node: Option<String>,
    pub params_json: String,
    pub outcome: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    pub seq: i64,
    pub ts: i64,
    pub actor: String,
    pub action: String,
    pub target_node: Option<String>,
    pub params_json: String,
    pub outcome: String,
    pub prev_hash: String,
    pub hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokenReason {
    /// The row expected at this seq is absent (deleted, or seq rewritten).
    MissingSeq,
    /// The stored hash differs from the recomputed one (row modified or moved).
    HashMismatch,
    /// The row's `prev_hash` is not the previous row's hash.
    PrevHashMismatch,
    /// The row could not be decoded (a column holds a value of the wrong storage type).
    UndecodableRow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainStatus {
    Valid {
        entries: u64,
    },
    /// `seq` is the first sequence number where the chain is broken.
    Broken {
        seq: i64,
        reason: BrokenReason,
    },
}

/// SHA-256 (lowercase hex) over the canonical encoding of an audit entry:
/// `"nova-audit-v1\0"`, then `seq` and `ts` as big-endian `i64`, then `actor`,
/// `action`, `target_node` (tag byte 0 = none, 1 = some followed by the string),
/// `params_json`, `outcome` and `prev_hash`, each string as a big-endian `u64`
/// byte length followed by its UTF-8 bytes.
pub fn audit_hash(seq: i64, e: &NewAuditEntry, prev_hash: &str) -> String {
    fn put(h: &mut Sha256, s: &str) {
        h.update((s.len() as u64).to_be_bytes());
        h.update(s.as_bytes());
    }
    let mut h = Sha256::new();
    h.update(b"nova-audit-v1\0");
    h.update(seq.to_be_bytes());
    h.update(e.ts.to_be_bytes());
    put(&mut h, &e.actor);
    put(&mut h, &e.action);
    match &e.target_node {
        None => h.update([0u8]),
        Some(t) => {
            h.update([1u8]);
            put(&mut h, t);
        }
    }
    put(&mut h, &e.params_json);
    put(&mut h, &e.outcome);
    put(&mut h, prev_hash);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn not_found(entity: &'static str, key: &str) -> Error {
    Error::NotFound {
        entity,
        key: key.to_string(),
    }
}

fn expect_one(changed: usize, entity: &'static str, key: &str) -> Result<()> {
    if changed == 0 {
        Err(not_found(entity, key))
    } else {
        Ok(())
    }
}

/// SQLite names that are not plain filesystem paths: nothing to create or chmod.
fn is_special_db_name(path: &Path) -> bool {
    match path.to_str() {
        Some(s) => s.is_empty() || s == ":memory:" || s.starts_with("file:"),
        None => false,
    }
}

/// Makes sure the database file exists and has no group/other permission bits.
///
/// Everything goes through one opened handle (no path-based follow-up, so no
/// TOCTOU window and no chmod of a swapped-in symlink). An existing file is opened
/// read-only, so read-only archives work. Failing to tighten is not an error: it is
/// returned as a warning.
#[cfg(unix)]
fn restrict_file_mode(path: &Path) -> Result<Option<String>> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if is_special_db_name(path) {
        return Ok(None);
    }
    let file = match std::fs::OpenOptions::new().read(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // `mode` applies only when the file is created; `create_new` never
            // touches a file that appeared in the meantime.
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
            {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    std::fs::File::open(path).map_err(Error::Io)?
                }
                Err(e) => return Err(Error::Io(e)),
            }
        }
        Err(e) => return Err(Error::Io(e)),
    };
    let mode = file.metadata().map_err(Error::Io)?.permissions().mode() & 0o7777;
    if mode & 0o077 == 0 {
        return Ok(None);
    }
    // Only clear group/other bits: a read-only archive stays read-only.
    let tightened = mode & !0o077;
    Ok(file
        .set_permissions(std::fs::Permissions::from_mode(tightened))
        .err()
        .map(|e| {
            format!(
                "{}: mode {:04o} has group/other access and could not be tightened to {:04o}: {e}",
                path.display(),
                mode & 0o777,
                tightened & 0o777
            )
        }))
}

#[cfg(not(unix))]
fn restrict_file_mode(_path: &Path) -> Result<Option<String>> {
    Ok(None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAction {
    pub attention_id: i64,
    pub request: String,
    pub summary: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub state: String,
}

/// Handle to the core database.
pub struct Store {
    pub(crate) conn: Connection,
    warnings: Vec<String>,
    /// Nesting depth of [`Store::transaction`] on this handle (0 = none open).
    depth: Cell<u32>,
    unknown_protocol: RefCell<HashSet<String>>,
}

impl Store {
    pub fn insert_pending_action(&self, attention_id: i64, request: &str, summary: &str, created_at: i64, expires_at: i64) -> Result<()> {
        self.guard_write()?;
        self.conn.execute("INSERT INTO pending_actions(attention_id,request,summary,created_at,expires_at,state) VALUES (?1,?2,?3,?4,?5,'pending')", params![attention_id, request, summary, created_at, expires_at])?;
        Ok(())
    }

    pub fn pending_action(&self, attention_id: i64) -> Result<Option<PendingAction>> {
        Ok(self.conn.query_row("SELECT attention_id,request,summary,created_at,expires_at,state FROM pending_actions WHERE attention_id=?1", [attention_id], |row| Ok(PendingAction { attention_id: row.get(0)?, request: row.get(1)?, summary: row.get(2)?, created_at: row.get(3)?, expires_at: row.get(4)?, state: row.get(5)? })).optional()?)
    }

    pub fn list_pending_actions(&self) -> Result<Vec<PendingAction>> {
        Ok(self.conn.prepare("SELECT attention_id,request,summary,created_at,expires_at,state FROM pending_actions ORDER BY created_at,attention_id")?.query_map([], |row| Ok(PendingAction { attention_id: row.get(0)?, request: row.get(1)?, summary: row.get(2)?, created_at: row.get(3)?, expires_at: row.get(4)?, state: row.get(5)? }))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn claim_pending_action(&self, attention_id: i64) -> Result<bool> {
        self.guard_write()?;
        Ok(self.conn.execute("UPDATE pending_actions SET state='executing' WHERE attention_id=?1 AND state='pending'", [attention_id])? == 1)
    }

    pub fn delete_pending_action(&self, attention_id: i64) -> Result<()> {
        self.guard_write()?;
        self.conn.execute("DELETE FROM pending_actions WHERE attention_id=?1", [attention_id])?;
        Ok(())
    }

    /// Opens (creating if needed) the database file and applies pending migrations.
    ///
    /// On Unix a new file is created with mode `0600`, and group/other bits of an
    /// existing file are cleared through the opened handle (a read-only archive stays
    /// read-only). If that fails the store still opens and the reason is available
    /// from [`Store::warnings`]. `:memory:`, the empty path and `file:` URIs skip
    /// this step.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let warning = restrict_file_mode(path)?;
        let mut store = Self::init(Connection::open(path)?)?;
        store.warnings.extend(warning);
        Ok(store)
    }

    /// Open an existing, current-schema database without creating or migrating it.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let store = Store {
            conn, warnings: Vec::new(), depth: Cell::new(0),
            unknown_protocol: RefCell::new(HashSet::new()),
        };
        let version = store.schema_version()?;
        if version != SCHEMA_VERSION {
            return Err(Error::InvalidState(format!("database schema version {version} does not match {SCHEMA_VERSION}")));
        }
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let s = Store {
            conn,
            warnings: Vec::new(),
            depth: Cell::new(0),
            unknown_protocol: RefCell::new(HashSet::new()),
        };
        s.migrate()?;
        Ok(s)
    }

    /// Runs `f` atomically: everything it writes through this store (including audit
    /// entries; the append-only triggers keep working) commits together when `f`
    /// returns `Ok`, and is rolled back when it returns `Err` or panics.
    ///
    /// The outermost call is one `BEGIN IMMEDIATE` transaction, so it takes the write
    /// lock up front and concurrent connections serialize (waiting up to the busy
    /// timeout); every read inside sees state no other writer can change before the
    /// commit. Nested calls become savepoints: an inner `Err` undoes only the inner
    /// work, and the caller decides whether to propagate it. Not for use across threads
    /// (a `Store` is `Send` but not `Sync`).
    pub fn transaction<T>(&self, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        let depth = self.depth.get();
        let sp = format!("nova_sp{depth}");
        if depth == 0 {
            self.conn.execute_batch("BEGIN IMMEDIATE")?;
        } else {
            // SQLite may have ended the outer transaction (RAISE(ROLLBACK), a fatal
            // error); a savepoint here would silently start a new one.
            self.ensure_open()?;
            self.conn.execute_batch(&format!("SAVEPOINT {sp}"))?;
        }
        self.depth.set(depth + 1);
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.depth.set(depth);
        let result = match out {
            Ok(r) => r,
            Err(panic) => {
                let _ = self.rollback(depth, &sp);
                std::panic::resume_unwind(panic)
            }
        };
        match result {
            Ok(v) => {
                let sql = if depth == 0 {
                    "COMMIT".to_string()
                } else {
                    // Inside a transaction SQLite ended on its own, RELEASE would fail
                    // or start over; report it first.
                    self.ensure_open()?;
                    format!("RELEASE {sp}")
                };
                match self.conn.execute_batch(&sql) {
                    Ok(()) => Ok(v),
                    Err(e) => {
                        let e = Error::from(e);
                        match self.rollback(depth, &sp) {
                            Ok(()) => Err(e),
                            Err(r) => Err(Error::InvalidState(format!(
                                "{sql} failed ({e}) and rollback failed ({r})"
                            ))),
                        }
                    }
                }
            }
            Err(e) => match self.rollback(depth, &sp) {
                Ok(()) => Err(e),
                Err(r) => Err(Error::InvalidState(format!(
                    "{e}; and rollback failed: {r}"
                ))),
            },
        }
    }

    /// Direct mutators must not autocommit after SQLite ended an enclosing transaction
    /// (`RAISE(ROLLBACK)`) that a caller swallowed: inside [`Store::transaction`] the
    /// connection has to still be in a transaction.
    pub(crate) fn guard_write(&self) -> Result<()> {
        if self.depth.get() > 0 {
            self.ensure_open()?;
        }
        Ok(())
    }

    /// Nested work needs the outer transaction still open on this connection.
    fn ensure_open(&self) -> Result<()> {
        if self.conn.is_autocommit() {
            return Err(Error::InvalidState(
                "transaction was ended by SQLite (rolled back); nothing was committed".into(),
            ));
        }
        Ok(())
    }

    /// Undoes the work of the level that failed. If SQLite already ended the
    /// transaction there is nothing left to undo at depth 0; for a savepoint that is a
    /// hard error because the outer work is gone too. Other failures are returned.
    fn rollback(&self, depth: u32, sp: &str) -> std::result::Result<(), Error> {
        if depth == 0 {
            if self.conn.is_autocommit() {
                return Ok(());
            }
            return Ok(self.conn.execute_batch("ROLLBACK")?);
        }
        self.ensure_open()?;
        Ok(self
            .conn
            .execute_batch(&format!("ROLLBACK TO {sp}; RELEASE {sp}"))?)
    }

    fn migrate(&self) -> Result<()> {
        // Up to date: no write transaction, so read-only archives open.
        if self.schema_version()? == SCHEMA_VERSION {
            return self.check_schema();
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let found = self.schema_version()?;
        if found > SCHEMA_VERSION {
            return Err(Error::UnsupportedSchema {
                found,
                supported: SCHEMA_VERSION,
            });
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(found as usize) {
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (i + 1) as u32)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Compares the tables (column name, type, NOT NULL, default, primary key) and
    /// triggers of an already-current database against a reference built in memory
    /// from [`MIGRATIONS`]. Catches a database made by an earlier in-place edit of
    /// migration 1 at open time instead of at the first failing query.
    fn check_schema(&self) -> Result<()> {
        let reference = Connection::open_in_memory()?;
        for sql in MIGRATIONS {
            reference.execute_batch(sql)?;
        }
        let drift = |what: String| {
            Error::SchemaDrift(format!(
                "{what}; this database was created by an older development build, \
                 recreate the dev database"
            ))
        };
        let tables = |c: &Connection, kind: &str| -> Result<Vec<String>> {
            Ok(c.prepare(
                "SELECT name FROM sqlite_master WHERE type = ?1 AND name NOT LIKE 'sqlite_%'
                 ORDER BY name",
            )?
            .query_map([kind], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
        };
        type Col = (String, String, bool, Option<String>, i64);
        let columns = |c: &Connection, t: &str| -> Result<Vec<Col>> {
            Ok(c.prepare(&format!("PRAGMA table_info(\"{t}\")"))?
                .query_map([], |r| {
                    Ok((r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                })?
                .collect::<rusqlite::Result<_>>()?)
        };
        for t in tables(&reference, "table")? {
            let have = columns(&self.conn, &t)?;
            if have.is_empty() {
                return Err(drift(format!("table {t} is missing")));
            }
            for want in columns(&reference, &t)? {
                match have.iter().find(|h| h.0 == want.0) {
                    None => return Err(drift(format!("column {t}.{} is missing", want.0))),
                    Some(h) if *h != want => {
                        return Err(drift(format!("column {t}.{} differs", want.0)))
                    }
                    Some(_) => {}
                }
            }
        }
        let index_sql = |c: &Connection, name: &str| -> Result<Option<String>> {
            Ok(c.query_row(
                "SELECT sql FROM sqlite_master WHERE type='index' AND name=?1",
                [name],
                |r| r.get(0),
            )
            .optional()?)
        };
        for name in ["attention_open", "repeated_requests_actor"] {
            if index_sql(&self.conn, name)? != index_sql(&reference, name)? {
                return Err(drift(format!("index {name} is missing or differs")));
            }
        }
        let have = tables(&self.conn, "trigger")?;
        for want in tables(&reference, "trigger")? {
            if !have.contains(&want) {
                return Err(drift(format!("trigger {want} is missing")));
            }
        }
        Ok(())
    }

    /// Non-fatal problems met while opening, e.g. a database file whose group/other
    /// access could not be removed. Empty in the normal case.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Current `PRAGMA user_version`.
    pub fn schema_version(&self) -> Result<u32> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    pub fn upsert_attention(&self, item: &Attention) -> Result<(Attention, bool)> {
        self.transaction(|s| {
            let options = item.options.as_ref().map(serde_json::to_string).transpose().map_err(|e| Error::Corrupt(e.to_string()))?;
            let question = item.question.as_ref().map(serde_json::to_string).transpose().map_err(|e| Error::Corrupt(e.to_string()))?;
            let existing = s.conn.query_row("SELECT * FROM attention WHERE node=?1 AND session=?2 AND kind=?3 AND resolved_at IS NULL", params![item.node, item.session, item.kind], attention_row).optional()?;
            if let Some(old) = existing {
                s.conn.execute("UPDATE attention SET title=?2, cwd=?3, detail=?4, question_id=?5, since=?6, updated_at=?7, options_json=?8, question_json=?9 WHERE id=?1", params![old.id,item.title,item.cwd,item.detail,item.question_id,item.since,item.updated_at,options,question])?;
                Ok((s.get_attention(old.id)?, false))
            } else {
                if item.kind == "needs_you" {
                    let recent = s.conn.query_row(
                        "SELECT * FROM attention WHERE node=?1 AND session=?2 AND kind='needs_you' AND resolved_at IS NOT NULL ORDER BY resolved_at DESC, id DESC LIMIT 1",
                        params![item.node, item.session], attention_row).optional()?;
                    if let Some(old) = recent.filter(|old| {
                        (item.question_id.is_some() && old.question_id == item.question_id)
                            || (item.question_id.is_none() && old.question_id.is_some() && old.resolution.as_deref() == Some("cleared")
                                && item.created_at.saturating_sub(old.resolved_at.unwrap()) < 600)
                    }) {
                        let age = item.created_at.saturating_sub(old.resolved_at.unwrap());
                        if old.resolution.as_deref() != Some("cleared") && age < 60 {
                            return Ok((old, false));
                        }
                        if old.resolution.as_deref() == Some("cleared") && age < 600 {
                            let question_id = item.question_id.as_ref().or(old.question_id.as_ref());
                            let options = if item.question_id.is_none() { old.options.as_ref().map(serde_json::to_string).transpose().map_err(|e| Error::Corrupt(e.to_string()))? } else { options.clone() };
                            let question = if item.question_id.is_none() { old.question.as_ref().map(serde_json::to_string).transpose().map_err(|e| Error::Corrupt(e.to_string()))? } else { question.clone() };
                            s.conn.execute("UPDATE attention SET title=?2, cwd=?3, detail=?4, question_id=?5, since=?6, updated_at=?7, options_json=?8, question_json=?9, resolved_at=NULL, resolution=NULL WHERE id=?1", params![old.id,item.title,item.cwd,item.detail,question_id,item.since,item.updated_at,options,question])?;
                            return Ok((s.get_attention(old.id)?, false));
                        }
                    }
                }
                s.conn.execute("INSERT INTO attention(node,session,kind,title,cwd,detail,question_id,since,created_at,updated_at,options_json,question_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)", params![item.node,item.session,item.kind,item.title,item.cwd,item.detail,item.question_id,item.since,item.created_at,item.updated_at,options,question])?;
                Ok((s.get_attention(s.conn.last_insert_rowid())?, true))
            }
        })
    }

    pub fn open_attention(
        &self,
        node: &str,
        session: &str,
        kind: &str,
    ) -> Result<Option<Attention>> {
        Ok(self.conn.query_row("SELECT * FROM attention WHERE node=?1 AND session=?2 AND kind=?3 AND resolved_at IS NULL", params![node, session, kind], attention_row).optional()?)
    }

    pub fn resolved_attention_since(&self, node: &str, session: &str, kind: &str, since: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM attention WHERE node=?1 AND session=?2 AND kind=?3 AND since=?4 AND resolved_at IS NOT NULL)",
            params![node, session, kind, since], |row| row.get(0),
        )?)
    }

    pub fn get_attention(&self, id: i64) -> Result<Attention> {
        self.conn
            .query_row("SELECT * FROM attention WHERE id=?1", [id], attention_row)
            .optional()?
            .ok_or_else(|| not_found("attention", &id.to_string()))
    }

    pub fn list_attention(&self, open_only: bool) -> Result<Vec<Attention>> {
        let sql = if open_only {
            "SELECT * FROM attention WHERE resolved_at IS NULL ORDER BY created_at DESC, id DESC"
        } else {
            "SELECT * FROM attention ORDER BY created_at DESC, id DESC"
        };
        collect(&self.conn, sql, [], attention_row)
    }

    /// List open attention and rows resolved strictly after the cutoff, newest first.
    pub fn list_attention_since(&self, resolved_after: i64) -> Result<Vec<Attention>> {
        collect(&self.conn, "SELECT * FROM attention WHERE resolved_at IS NULL OR resolved_at > ?1 ORDER BY created_at DESC, id DESC", [resolved_after], attention_row)
    }

    pub fn resolve_attention(&self, id: i64, resolution: &str, at: i64) -> Result<Attention> {
        self.guard_write()?;
        let n = self.conn.execute("UPDATE attention SET resolved_at=?2, updated_at=?2, resolution=?3 WHERE id=?1 AND resolved_at IS NULL", params![id,at,resolution])?;
        if n == 0 {
            self.get_attention(id)?;
            return Err(Error::InvalidState(format!(
                "attention {id} already resolved"
            )));
        }
        self.get_attention(id)
    }

    pub fn auto_clear(&self, node: &str, session: &str, at: i64) -> Result<Vec<Attention>> {
        self.guard_write()?;
        collect(&self.conn, "UPDATE attention SET resolved_at=?3, updated_at=?3, resolution='cleared' WHERE node=?1 AND session=?2 AND kind='needs_you' AND resolved_at IS NULL RETURNING *", params![node,session,at], attention_row)
    }

    // ---------- nodes ----------

    pub fn insert_node(&self, n: &Node) -> Result<()> {
        self.guard_write()?;
        self.conn.execute(
            "INSERT INTO nodes (id, display_name, parent_id, os, user, host, fingerprint, role, status,
                bound_at, last_seen, client_version, inventory_json, inventory_updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![
                n.id,
                n.display_name,
                n.parent_id,
                n.os,
                n.user,
                n.host,
                n.fingerprint,
                n.role.as_str(),
                n.status.as_str(),
                n.bound_at,
                n.last_seen,
                n.client_version,
                n.inventory_json,
                n.inventory_json.as_ref().map(|_| n.bound_at)
            ],
        )?;
        Ok(())
    }

    pub fn get_node(&self, id: &str) -> Result<Node> {
        self.conn
            .query_row("SELECT * FROM nodes WHERE id = ?1", [id], node_row)
            .optional()?
            .ok_or_else(|| not_found("node", id))
    }

    /// Record the successor CA confirmed by a directly connected node.
    pub fn confirm_trust(&self, node_id: &str, fingerprint: &str, now: i64) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute(
            "INSERT INTO trust_confirmations (node_id, fingerprint, confirmed_at)
             SELECT id, ?2, ?3 FROM nodes
             WHERE id = ?1 AND parent_id IS NULL AND status <> 'revoked'
             ON CONFLICT(node_id) DO UPDATE SET
                fingerprint = excluded.fingerprint, confirmed_at = excluded.confirmed_at",
            params![node_id, fingerprint, now],
        )?;
        expect_one(n, "node", node_id)
    }

    pub fn trust_confirmed(&self, node_id: &str, fingerprint: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM trust_confirmations
             WHERE node_id = ?1 AND fingerprint = ?2)",
            params![node_id, fingerprint],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn record_peer_minor(&self, node_id: &str, minor: u64) -> Result<()> {
        let key = format!("ca.rotation.protocol.{node_id}");
        let failed_key = format!("ca.rotation.protocol_failed.{node_id}");
        let value = minor.to_string();
        let result = self.transaction(|store| {
            if store.get_setting(&key)?.as_deref() != Some(value.as_str()) {
                store.set_setting(&key, &value)?;
            }
            if store.get_setting(&failed_key)?.is_some_and(|value| value != "0") {
                store.set_setting(&failed_key, "0")?;
            }
            Ok(())
        });
        if result.is_err() {
            self.unknown_protocol.borrow_mut().insert(node_id.to_owned());
            let _ = self.set_setting(&failed_key, "1");
        } else {
            self.unknown_protocol.borrow_mut().remove(node_id);
        }
        result
    }

    pub(crate) fn peer_protocol_unknown(&self, node_id: &str) -> Result<bool> {
        Ok(self.unknown_protocol.borrow().contains(node_id)
            || self.get_setting(&format!("ca.rotation.protocol_failed.{node_id}"))?
                .is_some_and(|value| value != "0"))
    }

    pub(crate) fn peer_minor(&self, node_id: &str) -> Result<Option<u64>> {
        if self.peer_protocol_unknown(node_id)? { return Ok(Some(0)); }
        Ok(self.get_setting(&format!("ca.rotation.protocol.{node_id}"))?
            .map(|value| value.parse().unwrap_or(0)))
    }

    pub(crate) fn trust_confirmed_at(&self, node_id: &str, fingerprint: &str) -> Result<Option<i64>> {
        Ok(self.conn.query_row(
            "SELECT MAX(confirmed_at) FROM trust_confirmations
             WHERE node_id = ?1 AND fingerprint = ?2",
            params![node_id, fingerprint],
            |row| row.get(0),
        )?)
    }

    pub fn trust_missing(&self, fingerprint: &str) -> Result<Vec<Node>> {
        collect(
            &self.conn,
            "SELECT * FROM nodes WHERE parent_id IS NULL AND status <> 'revoked'
             AND NOT EXISTS (SELECT 1 FROM trust_confirmations
                 WHERE node_id = nodes.id AND fingerprint = ?1) ORDER BY id",
            [fingerprint],
            node_row,
        )
    }

    /// All nodes ordered by id.
    pub fn list_nodes(&self) -> Result<Vec<Node>> {
        collect(&self.conn, "SELECT * FROM nodes ORDER BY id", [], node_row)
    }

    /// Nodes with the given role, ordered by id.
    pub fn list_nodes_by_role(&self, role: Role) -> Result<Vec<Node>> {
        collect(
            &self.conn,
            "SELECT * FROM nodes WHERE role = ?1 ORDER BY id",
            [role.as_str()],
            node_row,
        )
    }

    /// Resolves an exec/fs target: only a node with role `node` whose status is
    /// `online` or `offline` (design §7; an offline node still accepts queued tasks,
    /// §4.2). A control, a `revoked` node or an unknown id yields [`Error::NotFound`],
    /// indistinguishable from each other, so neither a control nor a revoked node is
    /// ever a target (nova-control §4.2). [`Store::get_node`] stays unrestricted.
    pub fn exec_target(&self, id: &str) -> Result<Node> {
        self.conn
            .query_row(
                "SELECT * FROM nodes WHERE id = ?1 AND role = 'node' AND status <> 'revoked'",
                [id],
                node_row,
            )
            .optional()?
            .ok_or_else(|| not_found("node", id))
    }

    pub fn set_node_status(&self, id: &str, status: NodeStatus) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute(
            "UPDATE nodes SET status = ?2 WHERE id = ?1",
            params![id, status.as_str()],
        )?;
        expect_one(n, "node", id)
    }

    /// Sets `to` only if the node is currently `from` (one atomic `UPDATE`); returns
    /// whether this call made the change. Unknown node is [`Error::NotFound`].
    pub fn transition_node_status(
        &self,
        id: &str,
        from: NodeStatus,
        to: NodeStatus,
    ) -> Result<bool> {
        self.guard_write()?;
        let n = self.conn.execute(
            "UPDATE nodes SET status = ?3 WHERE id = ?1 AND status = ?2",
            params![id, from.as_str(), to.as_str()],
        )?;
        if n == 0 {
            self.get_node(id)?;
        }
        Ok(n == 1)
    }

    /// Records `last_seen`.
    pub fn touch_node(&self, id: &str, ts: i64) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute(
            "UPDATE nodes SET last_seen = ?2 WHERE id = ?1",
            params![id, ts],
        )?;
        expect_one(n, "node", id)
    }

    pub fn set_node_inventory(&self, id: &str, inventory_json: &str, ts: i64) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute(
            "UPDATE nodes SET inventory_json = ?2, inventory_updated_at = ?3 WHERE id = ?1",
            params![id, inventory_json, ts],
        )?;
        expect_one(n, "node", id)
    }

    pub fn inventory_updated_at(&self, id: &str) -> Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT inventory_updated_at FROM nodes WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| not_found("node", id))
    }

    /// Deletes the node with its certificates and tasks. Fails with
    /// [`Error::Constraint`] while child nodes reference it. Audit rows and the
    /// `revoked_serials` ledger are untouched.
    pub fn delete_node(&self, id: &str) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute("DELETE FROM nodes WHERE id = ?1", [id])?;
        expect_one(n, "node", id)
    }

    /// Replaces the session of an active control node.
    pub fn put_pwa_session(&self, node_id: &str, hash: &[u8; 32], at: i64) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute(
            "INSERT INTO pwa_sessions(node_id,token_hash,created_at,last_used)
             SELECT id,?2,?3,?3 FROM nodes
             WHERE id=?1 AND role='control' AND status <> 'revoked'
             ON CONFLICT(node_id) DO UPDATE SET token_hash=excluded.token_hash,
                 created_at=excluded.created_at,last_used=excluded.last_used",
            params![node_id, hash.as_slice(), at],
        )?;
        expect_one(n, "node", node_id)
    }

    pub fn find_pwa_session(&self, hash: &[u8; 32]) -> Result<Option<(String, i64)>> {
        Ok(self.conn.query_row(
            "SELECT p.node_id,p.last_used FROM pwa_sessions p JOIN nodes n ON n.id=p.node_id
             WHERE p.token_hash=?1 AND n.role='control' AND n.status <> 'revoked'",
            [hash.as_slice()], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?)
    }

    pub fn touch_pwa_session(&self, hash: &[u8; 32], at: i64) -> Result<bool> {
        self.guard_write()?;
        Ok(self.conn.execute("UPDATE pwa_sessions SET last_used=?2 WHERE token_hash=?1",
            params![hash.as_slice(), at])? == 1)
    }

    pub fn delete_pwa_session_hash(&self, hash: &[u8; 32]) -> Result<bool> {
        self.guard_write()?;
        Ok(self.conn.execute("DELETE FROM pwa_sessions WHERE token_hash=?1",
            [hash.as_slice()])? == 1)
    }

    pub fn delete_pwa_session(&self, node_id: &str) -> Result<bool> {
        self.guard_write()?;
        Ok(self.conn.execute("DELETE FROM pwa_sessions WHERE node_id=?1", [node_id])? == 1)
    }

    /// Replaces the subscription of a non-revoked node.
    pub fn set_push_subscription(&self, node_id: &str, sealed: &[u8], at: i64) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute(
            "INSERT INTO push_subscriptions(node_id,sealed,created_at)
             SELECT id,?2,?3 FROM nodes WHERE id=?1 AND status <> 'revoked'
             ON CONFLICT(node_id) DO UPDATE SET sealed=excluded.sealed, created_at=excluded.created_at",
            params![node_id, sealed, at],
        )?;
        expect_one(n, "node", node_id)
    }

    pub fn push_subscriptions(&self) -> Result<Vec<(String, Vec<u8>, i64)>> {
        collect(&self.conn,
            "SELECT p.node_id,p.sealed,p.created_at FROM push_subscriptions p
             JOIN nodes n ON n.id=p.node_id WHERE n.status <> 'revoked' ORDER BY p.node_id",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    }

    /// Removes only the version that was sent; a replacement is preserved.
    pub fn delete_push_subscription(&self, node_id: &str, sealed: &[u8]) -> Result<bool> {
        self.guard_write()?;
        Ok(self.conn.execute("DELETE FROM push_subscriptions WHERE node_id=?1 AND sealed=?2",
            params![node_id, sealed])? == 1)
    }

    // ---------- pending nodes ----------

    /// Inserts a pending entry. Entries with the same `id` or `fingerprint` that already
    /// expired at `now` (`expires_at <= now`) and were not purged yet are replaced
    /// atomically; a live conflicting entry yields [`Error::Constraint`] and is untouched.
    pub fn insert_pending(&self, p: &PendingNode, now: i64) -> Result<()> {
        self.transaction(|s| {
            let tx = &s.conn;
            tx.execute(
            "DELETE FROM pending_nodes WHERE expires_at <= ?3 AND (id = ?1 OR fingerprint = ?2)",
            params![p.id, p.fingerprint, now],
        )?;
            tx.execute(
            "INSERT INTO pending_nodes (id, name, address, pairing_endpoint, os, user, fingerprint,
                app, role, source, first_seen, expires_at, parent_id, inventory_json)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![
                p.id,
                p.name,
                p.address,
                p.pairing_endpoint,
                p.os,
                p.user,
                p.fingerprint,
                p.app.as_str(),
                p.role.map(Role::as_str),
                p.source.as_str(),
                p.first_seen,
                p.expires_at,
                p.parent_id,
                p.inventory_json
            ],
        )?;
            Ok(())
        })
    }

    /// Insert or refresh a relayed child. The address is `via <parent>`; no pairing
    /// endpoint or certificate is associated with this pending record.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_pending_child(
        &self,
        id: &str,
        parent_id: &str,
        name: &str,
        os: &str,
        user: &str,
        now: i64,
        expires_at: i64,
    ) -> Result<()> {
        let Some((parent, child)) = id.split_once('/') else {
            return Err(Error::InvalidState("invalid child id".into()));
        };
        if parent != parent_id
            || parent.is_empty()
            || child.is_empty()
            || id.len() > 128
            || !id
                .chars()
                .all(|c| matches!(c, 'a'..='z' | '0'..='9' | '.' | '_' | '-' | '/'))
            || child.contains('/')
        {
            return Err(Error::InvalidState("invalid child id".into()));
        }
        self.transaction(|s| {
            s.exec_target(parent_id)?;
            let fingerprint = format!("child:{id}");
            let first_seen = match s.get_pending(id) {
                Ok(old)
                    if old.parent_id.as_deref() == Some(parent_id)
                        && old.fingerprint == fingerprint =>
                {
                    s.delete_pending(id)?;
                    old.first_seen
                }
                Ok(_) => return Err(Error::Constraint("pending id already in use".into())),
                Err(Error::NotFound { .. }) => now,
                Err(e) => return Err(e),
            };
            s.insert_pending(
                &PendingNode {
                    id: id.into(),
                    parent_id: Some(parent_id.into()),
                    name: name.into(),
                    address: format!("via {parent_id}"),
                    pairing_endpoint: String::new(),
                    inventory_json: None,
                    os: os.into(),
                    user: user.into(),
                    fingerprint,
                    app: App::Client,
                    role: None,
                    source: PendingSource::Relayed,
                    first_seen,
                    expires_at,
                },
                now,
            )
        })
    }

    /// Save the latest relayed child's inventory separately from pairing endpoints.
    pub fn set_pending_child_inventory(&self, id: &str, inventory: &str) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute(
            "UPDATE pending_nodes SET inventory_json = ?2 WHERE id = ?1 AND parent_id IS NOT NULL",
            params![id, inventory],
        )?;
        expect_one(n, "pending child", id)
    }

    pub fn get_pending(&self, id: &str) -> Result<PendingNode> {
        self.conn
            .query_row(
                "SELECT * FROM pending_nodes WHERE id = ?1",
                [id],
                pending_row,
            )
            .optional()?
            .ok_or_else(|| not_found("pending node", id))
    }

    /// Pending entries not yet expired at `now` (`expires_at > now`), oldest first.
    pub fn list_pending(&self, now: i64) -> Result<Vec<PendingNode>> {
        collect(
            &self.conn,
            "SELECT * FROM pending_nodes WHERE expires_at > ?1 ORDER BY first_seen, id",
            [now],
            pending_row,
        )
    }

    /// Like [`Store::list_pending`], restricted to one announced `app`.
    pub fn list_pending_by_app(&self, app: App, now: i64) -> Result<Vec<PendingNode>> {
        collect(
            &self.conn,
            "SELECT * FROM pending_nodes WHERE expires_at > ?1 AND app = ?2
             ORDER BY first_seen, id",
            params![now, app.as_str()],
            pending_row,
        )
    }

    pub fn delete_pending(&self, id: &str) -> Result<()> {
        self.guard_write()?;
        let n = self
            .conn
            .execute("DELETE FROM pending_nodes WHERE id = ?1", [id])?;
        expect_one(n, "pending node", id)
    }

    /// Deletes a pending row only when both its id and reviewed fingerprint still match.
    pub fn delete_pending_if_fingerprint(&self, id: &str, fingerprint: &str) -> Result<bool> {
        self.guard_write()?;
        Ok(self.conn.execute(
            "DELETE FROM pending_nodes WHERE id = ?1 AND fingerprint = ?2",
            params![id, fingerprint],
        )? == 1)
    }

    /// Deletes entries with `expires_at <= now`; returns how many.
    pub fn purge_expired_pending(&self, now: i64) -> Result<usize> {
        self.guard_write()?;
        Ok(self
            .conn
            .execute("DELETE FROM pending_nodes WHERE expires_at <= ?1", [now])?)
    }

    /// Successful renewal audit entries strictly after `since`. Audit rows are append-only:
    /// the schema's audit_log_no_delete trigger prevents pruning the limit window.
    pub fn count_renewals_since(&self, node: &str, since: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM audit_log WHERE action='cert.renew' AND outcome='ok' AND target_node=?1 AND ts>?2",
            params![node, since], |row| row.get(0),
        )?)
    }

    // ---------- certificates ----------

    /// Errors: [`Error::Constraint`] for a duplicate serial, an unknown node, or a
    /// certificate whose role differs from its node's role (enforced by SQL triggers,
    /// so raw inserts are blocked too).
    pub fn insert_certificate(&self, c: &Certificate) -> Result<()> {
        self.guard_write()?;
        self.conn.execute(
            "INSERT INTO certificates (serial, node_id, role, fingerprint, bundle_sent_at,
                not_before, not_after, revoked_at, revoke_reason)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                c.serial,
                c.node_id,
                c.role.as_str(),
                c.fingerprint,
                c.bundle_sent_at,
                c.not_before,
                c.not_after,
                c.revoked_at,
                c.revoke_reason
            ],
        )?;
        Ok(())
    }

    pub fn get_certificate(&self, serial: &str) -> Result<Certificate> {
        self.conn
            .query_row(
                "SELECT * FROM certificates WHERE serial = ?1",
                [serial],
                cert_row,
            )
            .optional()?
            .ok_or_else(|| not_found("certificate", serial))
    }

    pub fn list_certificates(&self, node_id: &str) -> Result<Vec<Certificate>> {
        collect(
            &self.conn,
            "SELECT * FROM certificates WHERE node_id = ?1 ORDER BY not_before, serial",
            [node_id],
            cert_row,
        )
    }

    /// Marks a certificate revoked. Errors: [`Error::NotFound`] for an unknown serial,
    /// [`Error::InvalidState`] if it is already revoked (the first revocation is kept;
    /// the check and the write are one atomic statement). The serial is also recorded
    /// in the `revoked_serials` ledger (by trigger), which outlives the node.
    pub fn revoke_certificate(&self, serial: &str, at: i64, reason: &str) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute(
            "UPDATE certificates SET revoked_at = ?2, revoke_reason = ?3
             WHERE serial = ?1 AND revoked_at IS NULL",
            params![serial, at, reason],
        )?;
        if n == 0 {
            self.get_certificate(serial)?;
            return Err(Error::InvalidState(format!(
                "certificate {serial} already revoked"
            )));
        }
        Ok(())
    }

    /// Revocation status of a serial. Revocations are kept in a separate append-only
    /// `revoked_serials` table, so a revoked serial stays [`CertStatus::Revoked`] after
    /// its node (and certificate row) is deleted (design §4.2 step 10).
    ///
    /// Authentication callers must fail closed: accept only [`CertStatus::Valid`];
    /// reject [`CertStatus::Revoked`] and [`CertStatus::Unknown`].
    pub fn cert_status(&self, serial: &str) -> Result<CertStatus> {
        let revoked: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM revoked_serials WHERE serial = ?1)",
            [serial],
            |r| r.get(0),
        )?;
        if revoked {
            return Ok(CertStatus::Revoked);
        }
        let known: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM certificates WHERE serial = ?1)",
            [serial],
            |r| r.get(0),
        )?;
        Ok(if known {
            CertStatus::Valid
        } else {
            CertStatus::Unknown
        })
    }

    // ---------- tasks ----------

    pub fn insert_task(&self, t: &Task) -> Result<()> {
        self.guard_write()?;
        self.conn.execute(
            "INSERT INTO tasks (id, node_id, kind, request_json, state, created_at, started_at,
                finished_at, exit_code, ttl) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                t.id,
                t.node_id,
                t.kind,
                t.request_json,
                t.state.as_str(),
                t.created_at,
                t.started_at,
                t.finished_at,
                t.exit_code,
                t.ttl_secs
            ],
        )?;
        Ok(())
    }

    /// Running interactive tasks whose subscribers should close on node disconnect.
    pub(crate) fn running_interactive_task_ids(&self, node: &str) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare(
            "SELECT id FROM tasks WHERE node_id = ?1 AND state = 'running' AND ttl IS NULL",
        )?;
        let ids = statement.query_map([node], |row| row.get(0))?;
        Ok(ids.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get_task(&self, id: &str) -> Result<Task> {
        self.conn
            .query_row("SELECT * FROM tasks WHERE id = ?1", [id], task_row)
            .optional()?
            .ok_or_else(|| not_found("task", id))
    }

    /// `queued -> running`, started at `now`. A queued task whose TTL has elapsed
    /// (`created_at + ttl <= now`) is refused with [`Error::InvalidState`] even if the
    /// expiry sweep has not run yet.
    pub fn start_task(&self, id: &str, now: i64) -> Result<()> {
        self.transition(
            id,
            &[TaskState::Queued],
            TaskState::Running,
            "started_at",
            now,
            None,
            Some(now),
        )
    }

    /// `running -> queued` for a task that was started but never reached the node.
    /// Only a task the operator opted to queue (`ttl` set) whose TTL has not elapsed
    /// at `now` qualifies; `started_at` is cleared. Anything else is
    /// [`Error::InvalidState`] (an interactive task must never run later, §6.3 D11).
    pub fn requeue_task(&self, id: &str, now: i64) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute(
            "UPDATE tasks SET state = 'queued', started_at = NULL
             WHERE id = ?1 AND state = 'running' AND ttl IS NOT NULL AND created_at + ttl > ?2",
            params![id, now],
        )?;
        if n == 0 {
            let t = self.get_task(id)?;
            return Err(Error::InvalidState(format!(
                "task {id}: cannot requeue ({}, ttl {:?})",
                t.state.as_str(),
                t.ttl_secs
            )));
        }
        Ok(())
    }

    /// `running -> done | failed`, recording the exit code.
    pub fn finish_task(
        &self,
        id: &str,
        outcome: TaskState,
        at: i64,
        exit_code: Option<i32>,
    ) -> Result<()> {
        if !matches!(outcome, TaskState::Done | TaskState::Failed) {
            self.get_task(id)?;
            return Err(Error::InvalidState(format!(
                "cannot finish a task as {}",
                outcome.as_str()
            )));
        }
        self.transition(
            id,
            &[TaskState::Running],
            outcome,
            "finished_at",
            at,
            exit_code,
            None,
        )
    }

    /// `queued | running -> cancelled`.
    pub fn cancel_task(&self, id: &str, at: i64) -> Result<()> {
        self.transition(
            id,
            &[TaskState::Queued, TaskState::Running],
            TaskState::Cancelled,
            "finished_at",
            at,
            None,
            None,
        )
    }

    /// One atomic `UPDATE ... WHERE state IN (from)`; the follow-up read only
    /// classifies a miss as `NotFound` or `InvalidState`. `ttl_now`, when set, also
    /// requires the TTL not to have elapsed at that instant.
    #[allow(clippy::too_many_arguments)]
    fn transition(
        &self,
        id: &str,
        from: &[TaskState],
        to: TaskState,
        time_col: &str,
        at: i64,
        exit_code: Option<i32>,
        ttl_now: Option<i64>,
    ) -> Result<()> {
        self.guard_write()?;
        let states = from
            .iter()
            .map(|s| format!("'{}'", s.as_str()))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "UPDATE tasks SET state = ?2, {time_col} = ?3, exit_code = COALESCE(?4, exit_code)
             WHERE id = ?1 AND state IN ({states})
               AND (?5 IS NULL OR ttl IS NULL OR created_at + ttl > ?5)"
        );
        let n = self
            .conn
            .execute(&sql, params![id, to.as_str(), at, exit_code, ttl_now])?;
        if n == 0 {
            let task = self.get_task(id)?;
            let cur = task.state;
            if let (Some(now), Some(ttl)) = (ttl_now, task.ttl_secs) {
                if from.contains(&cur) && task.created_at + ttl <= now {
                    return Err(Error::InvalidState(format!(
                        "task {id}: TTL elapsed, cannot start (queued {}s ago, ttl {ttl}s)",
                        now - task.created_at
                    )));
                }
            }
            return Err(Error::InvalidState(format!(
                "task {id}: {} -> {} not allowed",
                cur.as_str(),
                to.as_str()
            )));
        }
        Ok(())
    }

    /// Queued tasks of a node that have not outlived their TTL at `now`
    /// (`created_at + ttl > now`), oldest first.
    pub fn list_queued(&self, node_id: &str, now: i64) -> Result<Vec<Task>> {
        collect(
            &self.conn,
            "SELECT * FROM tasks WHERE node_id = ?1 AND state = 'queued'
               AND (ttl IS NULL OR created_at + ttl > ?2) ORDER BY created_at, rowid",
            params![node_id, now],
            task_row,
        )
    }

    /// Marks queued tasks with `created_at + ttl <= now` as `expired`; returns how many.
    pub fn expire_queued(&self, now: i64) -> Result<usize> {
        self.guard_write()?;
        Ok(self.conn.execute(
            "UPDATE tasks SET state = 'expired', finished_at = ?1
             WHERE state = 'queued' AND ttl IS NOT NULL AND created_at + ttl <= ?1",
            [now],
        )?)
    }

    /// Like [`Store::expire_queued`] but returns the tasks it expired (state `expired`,
    /// `finished_at = now`), oldest first, in the same single statement.
    pub fn take_expired(&self, now: i64) -> Result<Vec<Task>> {
        let mut v = collect(
            &self.conn,
            "UPDATE tasks SET state = 'expired', finished_at = ?1
             WHERE state = 'queued' AND ttl IS NOT NULL AND created_at + ttl <= ?1
             RETURNING *",
            [now],
            task_row,
        )?;
        v.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(v)
    }

    // ---------- settings ----------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.guard_write()?;
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ---------- audit ----------

    /// Appends one entry, chaining it to the previous one. This is the only write
    /// path for `audit_log`; there is no update or delete function (and SQL
    /// triggers reject both).
    pub fn append_audit(&self, e: &NewAuditEntry) -> Result<AuditEntry> {
        self.transaction(|s| {
        let tx = &s.conn;
        let last: Option<(i64, String)> = tx
            .query_row(
                "SELECT seq, hash FROM audit_log ORDER BY seq DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (seq, prev_hash) = match last {
            Some((s, h)) => (s + 1, h),
            None => (1, GENESIS_PREV_HASH.to_string()),
        };
        let hash = audit_hash(seq, e, &prev_hash);
        tx.execute(
            "INSERT INTO audit_log (seq, ts, actor, action, target_node, params_json, outcome, prev_hash, hash)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![seq, e.ts, e.actor, e.action, e.target_node, e.params_json, e.outcome, prev_hash, hash],
        )?;
        Ok(AuditEntry {
            seq,
            ts: e.ts,
            actor: e.actor.clone(),
            action: e.action.clone(),
            target_node: e.target_node.clone(),
            params_json: e.params_json.clone(),
            outcome: e.outcome.clone(),
            prev_hash,
            hash,
        })
        })
    }

    /// Check for an audit action with exact parameters without loading the audit log.
    pub fn has_audit(&self, action: &str, params_json: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM audit_log WHERE action = ?1 AND params_json = ?2)",
            params![action, params_json],
            |row| row.get(0),
        )?)
    }

    /// Switch audit entries in seq order, without loading unrelated audit history.
    pub(crate) fn list_ca_switch_audit(&self) -> Result<Vec<AuditEntry>> {
        collect(
            &self.conn,
            "SELECT * FROM audit_log WHERE action IN \
             ('ca.server.switch.intent', 'ca.server.switch', 'ca.server.switch.cancelled') \
             ORDER BY seq",
            [],
            audit_row,
        )
    }

    /// Greatest recorded audit timestamp, independent of insertion order.
    pub(crate) fn latest_audit_time(&self) -> Result<Option<i64>> {
        Ok(self.conn.query_row("SELECT MAX(ts) FROM audit_log", [], |row| row.get(0))?)
    }

    /// All audit entries in seq order.
    pub fn list_audit(&self) -> Result<Vec<AuditEntry>> {
        collect(
            &self.conn,
            "SELECT * FROM audit_log ORDER BY seq",
            [],
            audit_row,
        )
    }

    /// Read a bounded page of web audit entries, newest first.
    pub(crate) fn web_activity(&self, before: Option<i64>, limit: i64)
        -> Result<Vec<AuditEntry>> {
        collect(
            &self.conn,
            "SELECT * FROM audit_log WHERE actor GLOB 'web:*' \
             AND action NOT IN ('node.revoke', 'node.approve', \
                 'web.provider.answer', 'web.provider.cancel') \
             AND seq <= ?1 ORDER BY seq DESC LIMIT ?2",
            params![before.map_or(i64::MAX, |seq| seq.saturating_sub(1)), limit],
            audit_row,
        )
    }

    /// Recomputes the whole chain, streaming one row at a time. Reports the first bad
    /// seq: a gap (reported at the missing seq), a row that cannot be decoded
    /// ([`BrokenReason::UndecodableRow`]), a hash that does not match the row content
    /// (modified or moved row), or a `prev_hash` that does not match the preceding row.
    ///
    /// Not detectable from inside the database: truncating the tail, or rewriting a
    /// whole suffix with recomputed hashes. Both need an external anchor (see README).
    pub fn verify_chain(&self) -> Result<ChainStatus> {
        let mut expected_seq = 1i64;
        let mut prev = GENESIS_PREV_HASH.to_string();
        let mut stmt = self.conn.prepare("SELECT * FROM audit_log ORDER BY seq")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let broken = |reason| {
                Ok(ChainStatus::Broken {
                    seq: expected_seq,
                    reason,
                })
            };
            let Ok(e) = audit_row(row) else {
                return broken(BrokenReason::UndecodableRow);
            };
            if e.seq != expected_seq {
                return broken(BrokenReason::MissingSeq);
            }
            let new = NewAuditEntry {
                ts: e.ts,
                actor: e.actor,
                action: e.action,
                target_node: e.target_node,
                params_json: e.params_json,
                outcome: e.outcome,
            };
            if audit_hash(e.seq, &new, &e.prev_hash) != e.hash {
                return broken(BrokenReason::HashMismatch);
            }
            if e.prev_hash != prev {
                return broken(BrokenReason::PrevHashMismatch);
            }
            prev = e.hash;
            expected_seq += 1;
        }
        Ok(ChainStatus::Valid {
            entries: (expected_seq - 1) as u64,
        })
    }
}

fn attention_row(r: &Row) -> rusqlite::Result<Attention> {
    Ok(Attention {
        id: r.get("id")?,
        node: r.get("node")?,
        session: r.get("session")?,
        kind: r.get("kind")?,
        title: r.get("title")?,
        cwd: r.get("cwd")?,
        detail: r.get("detail")?,
        question_id: r.get("question_id")?,
        options: r.get::<_, Option<String>>("options_json")?.map(|json| serde_json::from_str(&json).map_err(|e| rusqlite::Error::FromSqlConversionFailure(r.as_ref().column_index("options_json").unwrap(), rusqlite::types::Type::Text, Box::new(e)))).transpose()?,
        question: r.get::<_, Option<String>>("question_json")?.map(|json| serde_json::from_str(&json).map_err(|e| rusqlite::Error::FromSqlConversionFailure(r.as_ref().column_index("question_json").unwrap(), rusqlite::types::Type::Text, Box::new(e)))).transpose()?,
        since: r.get("since")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
        resolved_at: r.get("resolved_at")?,
        resolution: r.get("resolution")?,
    })
}

fn collect<T, P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    p: P,
    f: fn(&Row) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(p, f)?;
    Ok(rows.collect::<rusqlite::Result<Vec<T>>>()?)
}

fn enum_col<T>(r: &Row, col: &str, parse: fn(&str) -> Result<T>) -> rusqlite::Result<T> {
    let idx = r.as_ref().column_index(col)?;
    let raw: String = r.get(idx)?;
    parse(&raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn opt_enum_col<T>(
    r: &Row,
    col: &str,
    parse: fn(&str) -> Result<T>,
) -> rusqlite::Result<Option<T>> {
    let idx = r.as_ref().column_index(col)?;
    let raw: Option<String> = r.get(idx)?;
    raw.map(|s| {
        parse(&s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
        })
    })
    .transpose()
}

fn node_row(r: &Row) -> rusqlite::Result<Node> {
    Ok(Node {
        id: r.get("id")?,
        display_name: r.get("display_name")?,
        parent_id: r.get("parent_id")?,
        os: r.get("os")?,
        user: r.get("user")?,
        host: r.get("host")?,
        fingerprint: r.get("fingerprint")?,
        role: enum_col(r, "role", Role::parse)?,
        status: enum_col(r, "status", NodeStatus::parse)?,
        bound_at: r.get("bound_at")?,
        last_seen: r.get("last_seen")?,
        client_version: r.get("client_version")?,
        inventory_json: r.get("inventory_json")?,
    })
}

fn pending_row(r: &Row) -> rusqlite::Result<PendingNode> {
    Ok(PendingNode {
        id: r.get("id")?,
        parent_id: r.get("parent_id")?,
        name: r.get("name")?,
        address: r.get("address")?,
        pairing_endpoint: r.get("pairing_endpoint")?,
        inventory_json: r.get("inventory_json")?,
        os: r.get("os")?,
        user: r.get("user")?,
        fingerprint: r.get("fingerprint")?,
        app: enum_col(r, "app", App::parse)?,
        role: opt_enum_col(r, "role", Role::parse)?,
        source: enum_col(r, "source", PendingSource::parse)?,
        first_seen: r.get("first_seen")?,
        expires_at: r.get("expires_at")?,
    })
}

fn cert_row(r: &Row) -> rusqlite::Result<Certificate> {
    Ok(Certificate {
        serial: r.get("serial")?,
        node_id: r.get("node_id")?,
        role: enum_col(r, "role", Role::parse)?,
        fingerprint: r.get("fingerprint")?,
        bundle_sent_at: r.get("bundle_sent_at")?,
        not_before: r.get("not_before")?,
        not_after: r.get("not_after")?,
        revoked_at: r.get("revoked_at")?,
        revoke_reason: r.get("revoke_reason")?,
    })
}

fn task_row(r: &Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get("id")?,
        node_id: r.get("node_id")?,
        kind: r.get("kind")?,
        request_json: r.get("request_json")?,
        state: enum_col(r, "state", TaskState::parse)?,
        created_at: r.get("created_at")?,
        started_at: r.get("started_at")?,
        finished_at: r.get("finished_at")?,
        exit_code: r.get("exit_code")?,
        ttl_secs: r.get("ttl")?,
    })
}

fn audit_row(r: &Row) -> rusqlite::Result<AuditEntry> {
    Ok(AuditEntry {
        seq: r.get("seq")?,
        ts: r.get("ts")?,
        actor: r.get("actor")?,
        action: r.get("action")?,
        target_node: r.get("target_node")?,
        params_json: r.get("params_json")?,
        outcome: r.get("outcome")?,
        prev_hash: r.get("prev_hash")?,
        hash: r.get("hash")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question() -> nova_proto::QuestionInfo {
        nova_proto::QuestionInfo { following: vec![], multi: true, header: Some("header".into()), text: Some("question".into()), descriptions: vec![Some("description".into())], checked: vec![true], free_text: true, position: Some(1), total: Some(2) }
    }

    fn question_item() -> Attention {
        Attention { id: 0, node: "n".into(), session: "s".into(), kind: "needs_you".into(), title: "title".into(), cwd: "/".into(), detail: None, question_id: Some("q".into()), options: Some(vec!["a".into()]), question: Some(question()), since: 1, created_at: 1, updated_at: 1, resolved_at: None, resolution: None }
    }

    #[test]
    fn attention_question_migrates_v22_rows() {
        let conn = Connection::open_in_memory().unwrap();
        for migration in &MIGRATIONS[..22] { conn.execute_batch(migration).unwrap(); }
        conn.execute_batch("PRAGMA user_version=22; INSERT INTO attention(node,session,kind,title,cwd,question_id,since,created_at,updated_at,options_json) VALUES('n','s','needs_you','title','/','q',1,1,1,'[\"a\"]');").unwrap();
        let store = Store::init(conn).unwrap();
        let row = store.get_attention(1).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(row.question, None);
        assert_eq!(row.question_id.as_deref(), Some("q"));
        assert_eq!(row.options, Some(vec!["a".into()]));
    }

    #[test]
    fn attention_question_round_trip_insert_update_and_reopen() {
        let store = Store::open_in_memory().unwrap();
        let mut item = question_item();
        let (first, created) = store.upsert_attention(&item).unwrap();
        assert!(created);
        assert_eq!(first.question, item.question);
        assert!(serde_json::to_value(&first).unwrap().get("question").is_some());
        item.question.as_mut().unwrap().header = Some("updated".into());
        let (updated, created) = store.upsert_attention(&item).unwrap();
        assert!(!created);
        assert_eq!(updated.question, item.question);
        store.resolve_attention(first.id, "cleared", 2).unwrap();
        item.created_at = 3;
        let (reopened, created) = store.upsert_attention(&item).unwrap();
        assert!(!created);
        assert_eq!(reopened.id, first.id);
        assert_eq!(reopened.question, item.question);
    }

    #[test]
    fn attention_question_idless_reopen_preserves_metadata() {
        let store = Store::open_in_memory().unwrap();
        let mut item = question_item();
        let first = store.upsert_attention(&item).unwrap().0;
        store.resolve_attention(first.id, "cleared", 2).unwrap();
        item.question_id = None; item.options = None; item.question = None; item.created_at = 3;
        let (reopened, created) = store.upsert_attention(&item).unwrap();
        assert!(!created);
        assert_eq!(reopened.id, first.id);
        assert_eq!(reopened.question_id, first.question_id);
        assert_eq!(reopened.options, first.options);
        assert_eq!(reopened.question, first.question);
    }

    #[test]
    fn attention_idless_recurrence_enriches_cleared_row() {
        let store = Store::open_in_memory().unwrap();
        let mut item = Attention { question: None, id: 0, node: "n".into(), session: "s".into(), kind: "needs_you".into(), title: "question".into(), cwd: "/".into(), detail: Some("text".into()), question_id: Some("q".into()), options: None, since: 20, created_at: 20, updated_at: 20, resolved_at: None, resolution: None };
        let first = store.upsert_attention(&item).unwrap().0;
        store.resolve_attention(first.id, "cleared", 30).unwrap();
        item.question_id = None; item.since = 29; item.created_at = 30; item.updated_at = 30;
        let pending = store.upsert_attention(&item).unwrap().0;
        item.question_id = Some("q".into());
        let enriched = store.upsert_attention(&item).unwrap().0;
        assert_eq!(pending.id, first.id); assert_eq!(pending.question_id, first.question_id); assert_eq!(enriched.id, first.id);
        assert_eq!(store.list_attention(false).unwrap().len(), 1);
    }

    #[test]
    fn attention_question_repeated_after_clear_is_reopened() {
        let store = Store::open_in_memory().unwrap();
        let mut item = Attention { question: None, id: 0, node: "n".into(), session: "s".into(), kind: "needs_you".into(), title: "question".into(), cwd: "/".into(), detail: Some("text".into()), question_id: Some("q".into()), options: None, since: 20, created_at: 20, updated_at: 20, resolved_at: None, resolution: None };
        let (first, created) = store.upsert_attention(&item).unwrap();
        assert!(created);
        item.since = 21; item.updated_at = 21; item.detail = Some("updated".into());
        let (updated, created) = store.upsert_attention(&item).unwrap();
        assert!(!created); assert_eq!(updated.id, first.id); assert_eq!(updated.detail, item.detail); assert_eq!(updated.since, 21);
        store.resolve_attention(first.id, "cleared", 30).unwrap();
        item.created_at = 30; item.updated_at = 30; item.since = 29;
        let (reopened, created) = store.upsert_attention(&item).unwrap();
        assert!(!created); assert_eq!(reopened.id, first.id);
        assert_eq!(reopened.resolved_at, None);
        assert_eq!(store.list_attention(true).unwrap().len(), 1);
        store.resolve_attention(first.id, "cleared", 34).unwrap();
        assert_eq!(store.list_attention(false).unwrap().len(), 1);
        item.created_at = 35; item.updated_at = 35;
        store.upsert_attention(&item).unwrap();
        store.resolve_attention(first.id, "resolved", 36).unwrap();
        item.created_at = 95; item.updated_at = 95;
        assert!(store.upsert_attention(&item).unwrap().0.resolved_at.is_some());
        item.created_at = 96; item.updated_at = 96;
        let (reopened, created) = store.upsert_attention(&item).unwrap();
        assert!(created); assert_ne!(reopened.id, first.id); assert_eq!(reopened.resolved_at, None);
    }
}

#[cfg(test)]
mod ca_switch_audit_tests {
    use super::*;

    #[test]
    fn web_activity_filters_and_pages_exclusively_newest_first() {
        let store = Store::open(":memory:").unwrap();
        for actor in ["web:one", "operator", "web:two", "web", "web:one", "web:two"] {
            store.append_audit(&NewAuditEntry {
                ts: 1, actor: actor.into(), action: "test".into(), target_node: None,
                params_json: "{}".into(), outcome: "ok".into(),
            }).unwrap();
        }
        let first = store.web_activity(None, 2).unwrap();
        assert_eq!(first.iter().map(|row| row.seq).collect::<Vec<_>>(), [6, 5]);
        let second = store.web_activity(Some(first.last().unwrap().seq), 2).unwrap();
        assert_eq!(second.iter().map(|row| row.seq).collect::<Vec<_>>(), [3, 1]);
        assert!(first.iter().chain(&second).all(|row| row.actor.starts_with("web:")));
        assert!(store.web_activity(Some(second.last().unwrap().seq), 2).unwrap().is_empty());
        assert_eq!(store.web_activity(None, 1).unwrap()[0].seq, 6);
    }

    #[test]
    fn latest_audit_time_uses_maximum_timestamp_not_sequence() {
        let store = Store::open(":memory:").unwrap();
        assert_eq!(store.latest_audit_time().unwrap(), None);
        for ts in [10, 30, 20] {
            store.append_audit(&NewAuditEntry {
                ts, actor: "core".into(), action: "test".into(), target_node: None,
                params_json: "{}".into(), outcome: "ok".into(),
            }).unwrap();
        }
        assert_eq!(store.latest_audit_time().unwrap(), Some(30));
    }

    #[test]
    fn switch_query_returns_only_exact_actions_in_sequence() {
        let store = Store::open(":memory:").unwrap();
        for action in ["task.done", "ca.server.switch.intent", "ca.server.switch.other",
            "ca.server.switch", "ca.server.switch.cancelled"]
        {
            store.append_audit(&NewAuditEntry {
                ts: 1, actor: "core".into(), action: action.into(), target_node: None,
                params_json: "{}".into(), outcome: "ok".into(),
            }).unwrap();
        }
        let entries = store.list_ca_switch_audit().unwrap();
        assert_eq!(entries.iter().map(|entry| entry.action.as_str()).collect::<Vec<_>>(),
            ["ca.server.switch.intent", "ca.server.switch", "ca.server.switch.cancelled"]);
        assert!(entries.windows(2).all(|pair| pair[0].seq < pair[1].seq));
        assert_eq!(store.list_audit().unwrap().len(), 5);
    }
}
