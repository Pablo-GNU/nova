//! Public-API tests for nova-core storage (design §7, §5).

use nova_core::storage::*;
use rusqlite::Connection;

fn mem() -> Store {
    Store::open_in_memory().unwrap()
}

fn node(id: &str) -> Node {
    Node {
        id: id.into(),
        display_name: format!("name-{id}"),
        parent_id: None,
        os: "linux".into(),
        user: "alice".into(),
        host: "h".into(),
        fingerprint: format!("fp-{id}"),
        role: Role::Node,
        status: NodeStatus::Offline,
        bound_at: 100,
        last_seen: None,
        client_version: Some("0.1.0".into()),
        inventory_json: None,
    }
}

fn pending(id: &str, fp: &str, expires_at: i64) -> PendingNode {
    PendingNode {
        parent_id: None,
        id: id.into(),
        name: "n".into(),
        address: "10.0.0.2".into(),
        pairing_endpoint: "10.0.0.2:7000".into(),
        inventory_json: None,
        os: "windows".into(),
        user: "u".into(),
        fingerprint: fp.into(),
        app: App::Client,
        role: None,
        source: PendingSource::Mdns,
        first_seen: 10,
        expires_at,
    }
}

fn cert(serial: &str, node_id: &str) -> Certificate {
    Certificate {
        serial: serial.into(),
        node_id: node_id.into(),
        role: Role::Node,
        fingerprint: "cf".into(),
        bundle_sent_at: Some(5),
        not_before: 0,
        not_after: 2_592_000,
        revoked_at: None,
        revoke_reason: None,
    }
}

fn task(id: &str, node_id: &str, state: TaskState, ttl: Option<i64>) -> Task {
    Task {
        id: id.into(),
        node_id: node_id.into(),
        kind: "exec.run".into(),
        request_json: "{}".into(),
        state,
        created_at: 1000,
        started_at: None,
        finished_at: None,
        exit_code: None,
        ttl_secs: ttl,
    }
}

fn new_entry(i: i64) -> NewAuditEntry {
    NewAuditEntry {
        ts: 1000 + i,
        actor: "operator".into(),
        action: format!("action-{i}"),
        target_node: if i % 2 == 0 {
            Some("win-desktop".into())
        } else {
            None
        },
        params_json: format!("{{\"i\":{i}}}"),
        outcome: "ok".into(),
    }
}

fn file_db() -> (tempfile::TempDir, std::path::PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("nova.db");
    (d, p)
}

#[test]
fn attention_schema_is_current() {
    assert_eq!(mem().schema_version().unwrap(), SCHEMA_VERSION);
}

#[test]
fn attention_upsert_resolve_and_clear() {
    let store = mem();
    let mut item = Attention { question: None,
        id: 0,
        node: "n".into(),
        session: "s".into(),
        kind: "needs_you".into(),
        title: "first".into(),
        cwd: "/".into(),
        detail: Some("private".into()),
        question_id: Some("q".into()),
        options: Some(vec![" first ".into(), "sí".into()]),
        since: 10,
        created_at: 20,
        updated_at: 20,
        resolved_at: None,
        resolution: None,
    };
    let (first, created) = store.upsert_attention(&item).unwrap();
    assert!(created);
    assert_eq!(first.options, item.options);
    item.options = None;
    item.title = "second".into();
    item.detail = None;
    item.question_id = None;
    item.updated_at = 21;
    let (updated, created) = store.upsert_attention(&item).unwrap();
    assert!(!created);
    assert_eq!(updated.id, first.id);
    assert_eq!(updated.options, None);
    assert_eq!(updated.title, "second");
    assert_eq!(updated.detail, None);
    assert_eq!(updated.question_id, None);
    assert_eq!(updated.created_at, 20);
    assert!(matches!(
        store.resolve_attention(999, "resolved", 22),
        Err(Error::NotFound { .. })
    ));
    assert_eq!(store.auto_clear("n", "s", 22).unwrap().len(), 1);
    assert!(store.list_attention(true).unwrap().is_empty());
    assert!(matches!(
        store.resolve_attention(first.id, "resolved", 23),
        Err(Error::InvalidState(_))
    ));
    assert_eq!(
        store.list_attention(false).unwrap()[0]
            .resolution
            .as_deref(),
        Some("cleared")
    );
    assert!(store.upsert_attention(&item).unwrap().1);
}

#[test]
fn migrate_v5_preserves_attention_and_accepts_options() {
    let (_d, path) = file_db();
    let c = Connection::open(&path).unwrap();
    c.execute_batch(include_str!("fixtures/schema-v2.sql"))
        .unwrap();
    c.execute_batch("ALTER TABLE pending_nodes ADD COLUMN inventory_json TEXT NULL; ALTER TABLE nodes ADD COLUMN inventory_updated_at INTEGER NULL; CREATE TABLE attention (id INTEGER PRIMARY KEY, node TEXT NOT NULL, session TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, cwd TEXT NOT NULL, detail TEXT, question_id TEXT, since INTEGER NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, resolved_at INTEGER, resolution TEXT); CREATE UNIQUE INDEX attention_open ON attention(node, session, kind) WHERE resolved_at IS NULL; INSERT INTO attention VALUES(42,'node','session','needs_you','title','/tmp','detail','question',1,2,3,NULL,NULL);").unwrap();
    c.pragma_update(None, "user_version", 5).unwrap();
    drop(c);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let mut item = store.get_attention(42).unwrap();
    assert_eq!(item.node, "node");
    assert_eq!(item.session, "session");
    assert_eq!(item.question_id.as_deref(), Some("question"));
    assert_eq!(item.options, None);
    item.options = Some(vec![" rojo ".into(), "sí".into()]);
    let (updated, created) = store.upsert_attention(&item).unwrap();
    assert!(!created);
    assert_eq!(updated.id, 42);
    drop(store);
    assert_eq!(
        Store::open(&path).unwrap().get_attention(42).unwrap().options,
        item.options
    );
}

#[test]
fn migrate_v4_preserves_data() {
    let (_d, path) = file_db();
    let c = Connection::open(&path).unwrap();
    c.execute_batch(include_str!("fixtures/schema-v2.sql"))
        .unwrap();
    c.execute_batch("ALTER TABLE pending_nodes ADD COLUMN inventory_json TEXT NULL; ALTER TABLE nodes ADD COLUMN inventory_updated_at INTEGER NULL; INSERT INTO settings(key,value) VALUES('keep','value');").unwrap();
    c.pragma_update(None, "user_version", 4).unwrap();
    drop(c);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(store.get_setting("keep").unwrap().as_deref(), Some("value"));
    assert!(store.list_attention(false).unwrap().is_empty());
}

// ---------- migrations ----------

#[test]
fn pwa_session_schema_fresh_and_v21_migration() {
    let (_dir, path) = file_db();
    let store = Store::open(&path).unwrap();
    store.insert_node(&node("keep")).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    drop(store);
    let db = Connection::open(&path).unwrap();
    db.execute_batch("DROP TRIGGER pwa_session_revoke; DROP TABLE pwa_sessions; \
        DROP TABLE pending_skill_proposals; DROP TABLE repeated_requests; ALTER TABLE scheduled_tasks DROP COLUMN voice_targets_json; DROP TABLE voice_groups; ALTER TABLE attention DROP COLUMN question_json; PRAGMA user_version=21;").unwrap();
    drop(db);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(store.get_node("keep").unwrap().id, "keep");
    drop(store);
    let db = Connection::open(&path).unwrap();
    db.pragma_update(None, "foreign_keys", true).unwrap();
    assert!(db.execute("INSERT INTO pwa_sessions VALUES ('keep',x'01',1,1)", []).is_err());
    db.execute("INSERT INTO pwa_sessions VALUES ('keep',zeroblob(32),1,1)", []).unwrap();
    db.execute("UPDATE nodes SET status='revoked' WHERE id='keep'", []).unwrap();
    let count: i64 = db.query_row("SELECT count(*) FROM pwa_sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}


#[test]
fn email_outbox_migration_has_expected_columns_and_constraints() {
    let (_dir, path) = file_db();
    drop(Store::open(&path).unwrap());
    let db = Connection::open(path).unwrap();
    let mut statement = db.prepare("PRAGMA table_info(email_outbox)").unwrap();
    let columns = statement.query_map([], |row| row.get::<_, String>(1)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(columns, ["id", "account_id", "kind", "to_json", "cc_json", "subject", "body", "in_reply_to", "references_json", "requested_by", "created_at", "status", "result", "decided_at"]);
    let insert = "INSERT INTO email_outbox (id,account_id,kind,to_json,cc_json,subject,body,requested_by,created_at,status) VALUES ('1','a',?1,'[]','[]','s','b','mcp',1,?2)";
    assert!(db.execute(insert, ["invalid", "pending"]).is_err());
    assert!(db.execute(insert, ["send", "invalid"]).is_err());
    assert_eq!(db.execute(insert, ["send", "pending"]).unwrap(), 1);
}

#[test]
fn file_transfers_schema_has_expected_columns_and_constraints() {
    let (_dir, path) = file_db();
    drop(Store::open(&path).unwrap());
    let db = Connection::open(path).unwrap();
    let mut statement = db.prepare("PRAGMA table_info(file_transfers)").unwrap();
    let columns = statement.query_map([], |row| row.get::<_, String>(1)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(columns, ["id", "from_kind", "from_id", "to_kind", "to_id", "name", "size", "sha256", "mime", "path", "conversation", "received", "state", "error", "created_at", "updated_at", "session", "note"]);
    let insert = "INSERT INTO file_transfers(id,from_kind,to_kind,name,size,sha256,mime,state,created_at,updated_at) VALUES (?1,'control','core','n',1,'hash','mime',?2,1,1)";
    assert!(db.execute(insert, ["bad", "invalid"]).is_err());
    assert_eq!(db.execute(insert, ["ok", "receiving"]).unwrap(), 1);
    assert_eq!(db.query_row("SELECT received FROM file_transfers WHERE id='ok'", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn migration_16_preserves_existing_file_transfer() {
    let (_source_dir, source) = file_db();
    let (_old_dir, old) = file_db();
    drop(Store::open(&source).unwrap());
    let source_db = Connection::open(source).unwrap();
    let mut statement = source_db.prepare("SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 ELSE 2 END,name").unwrap();
    let schema = statement.query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    let old_db = Connection::open(&old).unwrap();
    for (name, sql) in schema {
        if matches!(name.as_str(), "secrets" | "pending_secret_proposals" | "pending_actions"
            | "trust_confirmations" | "trust_confirmation_revoke" | "push_subscriptions"
            | "push_subscription_revoke" | "pwa_sessions" | "pwa_session_revoke" | "voice_groups" | "pending_skill_proposals" | "repeated_requests" | "repeated_requests_actor") { continue; }
        let sql = if name == "file_transfers" { sql.replace(", session TEXT NULL", "").replace(", note TEXT NULL", "") } else if name == "attention" { sql.replace(", question_json TEXT NULL", "") } else if name == "scheduled_tasks" { sql.replace(", voice_targets_json TEXT NULL", "") } else { sql };
        old_db.execute_batch(&sql).unwrap();
    }
    old_db.execute("INSERT INTO file_transfers(id,from_kind,to_kind,name,size,sha256,mime,state,created_at,updated_at) VALUES ('old','control','node','a',1,'hash','text/plain','receiving',1,1)", []).unwrap();
    old_db.pragma_update(None, "user_version", 15).unwrap();
    drop(old_db);
    let store = Store::open(&old).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    drop(store);
    let migrated = Connection::open(old).unwrap();
    let row:(String,Option<String>,Option<String>) = migrated.query_row("SELECT name,session,note FROM file_transfers WHERE id='old'", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(row, ("a".into(),None,None));
}

#[test]
fn pending_action_migrates_v18_and_claims_once() {
    let (_source_dir, source) = file_db();
    let (_old_dir, old) = file_db();
    drop(Store::open(&source).unwrap());
    let source_db = Connection::open(source).unwrap();
    let mut statement = source_db.prepare("SELECT name,sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 ELSE 2 END,name").unwrap();
    let schema = statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    let old_db = Connection::open(&old).unwrap();
    for (name, sql) in schema {
        if !matches!(name.as_str(), "pending_actions" | "trust_confirmations"
            | "trust_confirmation_revoke" | "push_subscriptions" | "push_subscription_revoke"
            | "pwa_sessions" | "pwa_session_revoke" | "voice_groups" | "pending_skill_proposals" | "repeated_requests" | "repeated_requests_actor") {
            let sql = if name == "attention" { sql.replace(", question_json TEXT NULL", "") } else if name == "scheduled_tasks" { sql.replace(", voice_targets_json TEXT NULL", "") } else { sql };
            old_db.execute_batch(&sql).unwrap();
        }
    }
    old_db.execute("INSERT INTO settings(key,value) VALUES ('keep','value')", []).unwrap();
    old_db.pragma_update(None, "user_version", 18).unwrap();
    drop(old_db);
    let store = Store::open(&old).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(store.get_setting("keep").unwrap().as_deref(), Some("value"));
    let item = Attention { question: None, id: 0, node: "core".into(), session: "nova.action.test".into(), kind: "needs_you".into(), title: "title".into(), cwd: "".into(), detail: None, question_id: None, options: None, since: 1, created_at: 1, updated_at: 1, resolved_at: None, resolution: None };
    let id = store.upsert_attention(&item).unwrap().0.id;
    store.insert_pending_action(id, "{}", "summary", 1, 3601).unwrap();
    let action = store.pending_action(id).unwrap().unwrap();
    assert_eq!((action.request.as_str(), action.summary.as_str(), action.created_at, action.expires_at, action.state.as_str()), ("{}", "summary", 1, 3601, "pending"));
    assert!(store.claim_pending_action(id).unwrap());
    assert!(!store.claim_pending_action(id).unwrap());
    assert_eq!(store.pending_action(id).unwrap().unwrap().state, "executing");
    store.delete_pending_action(id).unwrap();
    assert!(store.pending_action(id).unwrap().is_none());
}

#[test]
fn push_schema_fresh_and_migrates_v20() {
    let (_dir, path) = file_db();
    let store = Store::open(&path).unwrap();
    store.insert_node(&node("keep")).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    drop(store);
    let db = Connection::open(&path).unwrap();
    let count: i64 = db.query_row("SELECT count(*) FROM push_subscriptions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
    db.execute_batch("DROP TRIGGER pwa_session_revoke; DROP TABLE pwa_sessions; \
        DROP TRIGGER push_subscription_revoke; DROP TABLE push_subscriptions; \
        DROP TABLE pending_skill_proposals; DROP TABLE repeated_requests; ALTER TABLE scheduled_tasks DROP COLUMN voice_targets_json; DROP TABLE voice_groups; ALTER TABLE attention DROP COLUMN question_json; PRAGMA user_version=20;").unwrap();
    drop(db);
    let migrated = Store::open(&path).unwrap();
    assert_eq!(migrated.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(migrated.get_node("keep").unwrap().id, "keep");
    assert!(migrated.push_subscriptions().unwrap().is_empty());
}

#[test]
fn push_subscriptions_replace_conditional_delete_revoke_and_cascade() {
    let store = mem();
    store.insert_node(&node("a")).unwrap();
    store.insert_node(&node("b")).unwrap();
    store.set_push_subscription("a", b"old", 1).unwrap();
    store.set_push_subscription("a", b"new", 2).unwrap();
    store.set_push_subscription("b", b"other", 3).unwrap();
    assert_eq!(store.push_subscriptions().unwrap(), vec![
        ("a".into(), b"new".to_vec(), 2), ("b".into(), b"other".to_vec(), 3)]);
    assert!(!store.delete_push_subscription("a", b"old").unwrap());
    assert_eq!(store.push_subscriptions().unwrap().len(), 2);
    assert!(store.delete_push_subscription("a", b"new").unwrap());
    store.set_push_subscription("a", b"again", 4).unwrap();
    store.set_node_status("a", NodeStatus::Revoked).unwrap();
    assert!(store.set_push_subscription("a", b"refused", 5).is_err());
    assert_eq!(store.push_subscriptions().unwrap().len(), 1);
    store.delete_node("b").unwrap();
    assert!(store.push_subscriptions().unwrap().is_empty());
    store.set_node_status("a", NodeStatus::Offline).unwrap();
    assert!(store.push_subscriptions().unwrap().is_empty());
    assert!(store.set_push_subscription("missing", b"x", 1).is_err());
}

#[test]
fn migrate_v24_preserves_rows_and_creates_skill_tables() {
    let (_dir, path) = file_db();
    let store = Store::open(&path).unwrap();
    drop(store);
    let db = Connection::open(&path).unwrap();
    db.execute_batch("DROP TABLE IF EXISTS pending_skill_proposals; DROP TABLE IF EXISTS repeated_requests;
        INSERT INTO settings(key,value) VALUES ('v24-keep','value'); PRAGMA user_version=24;").unwrap();
    drop(db);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 25);
    drop(store);
    let db = Connection::open(&path).unwrap();
    assert_eq!(db.query_row("SELECT value FROM settings WHERE key='v24-keep'", [], |r| r.get::<_, String>(0)).unwrap(), "value");
    db.execute_batch("INSERT INTO attention(id,node,session,kind,title,cwd,since,created_at,updated_at) VALUES (42,'n','s','k','t','/',1,1,1);
        INSERT INTO pending_skill_proposals VALUES (42,'{}',100);
        INSERT INTO repeated_requests(actor,words_json,created_at,offered_at) VALUES ('person','[]',1,NULL);").unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM pending_skill_proposals", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(db.query_row("SELECT count(*) FROM repeated_requests", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(db.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND name='repeated_requests_actor'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    drop(db);
    assert!(Store::open(&path).is_ok());
}

#[test]
fn fresh_db_is_migrated_to_current_version() {
    let s = mem();
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 25);
}

#[test]
fn fresh_schema_matches_migrated_v1() {
    let (_fresh_dir, fresh) = file_db();
    let (_old_dir, old) = file_db();
    drop(Store::open(&fresh).unwrap());
    let c = Connection::open(&old).unwrap();
    c.execute_batch(include_str!("fixtures/schema-v1.sql"))
        .unwrap();
    c.pragma_update(None, "user_version", 1).unwrap();
    drop(c);
    drop(Store::open(&old).unwrap());
    let schema = |path: &std::path::Path| {
        let c = Connection::open(path).unwrap();
        let version: u32 = c
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        let mut stmt = c.prepare("SELECT type, name, sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY type, name").unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        (version, rows)
    };
    assert_eq!(schema(&fresh), schema(&old));
    let (_v2_dir, v2) = file_db();
    let c = Connection::open(&v2).unwrap();
    c.execute_batch(include_str!("fixtures/schema-v2.sql"))
        .unwrap();
    c.pragma_update(None, "user_version", 2).unwrap();
    drop(c);
    drop(Store::open(&v2).unwrap());
    assert_eq!(schema(&fresh), schema(&v2));
    let (_v3_dir, v3) = file_db();
    let c = Connection::open(&v3).unwrap();
    c.execute_batch(include_str!("fixtures/schema-v2.sql"))
        .unwrap();
    c.execute_batch("ALTER TABLE pending_nodes ADD COLUMN inventory_json TEXT NULL;")
        .unwrap();
    c.pragma_update(None, "user_version", 3).unwrap();
    drop(c);
    drop(Store::open(&v3).unwrap());
    assert_eq!(schema(&fresh), schema(&v3));
}

#[test]
fn migrated_v3_keeps_inventory_and_adds_timestamp() {
    let (_d, path) = file_db();
    let c = Connection::open(&path).unwrap();
    c.execute_batch(include_str!("fixtures/schema-v2.sql"))
        .unwrap();
    c.execute_batch("ALTER TABLE pending_nodes ADD COLUMN inventory_json TEXT NULL;")
        .unwrap();
    c.pragma_update(None, "user_version", 3).unwrap();
    c.execute_batch("INSERT INTO nodes (id,display_name,os,user,host,fingerprint,status,bound_at,inventory_json) VALUES ('old','Old','linux','u','h','fp','offline',1,'{}');").unwrap();
    drop(c);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(
        store.get_node("old").unwrap().inventory_json.as_deref(),
        Some("{}")
    );
    let c = Connection::open(&path).unwrap();
    let ts: Option<i64> = c
        .query_row(
            "SELECT inventory_updated_at FROM nodes WHERE id='old'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ts, None);
}

#[test]
fn migrated_v2_moves_child_inventory() {
    let (_d, path) = file_db();
    let c = Connection::open(&path).unwrap();
    c.execute_batch(include_str!("fixtures/schema-v2.sql"))
        .unwrap();
    c.pragma_update(None, "user_version", 2).unwrap();
    c.execute_batch(r#"INSERT INTO pending_nodes
        (id,name,address,pairing_endpoint,os,user,fingerprint,source,first_seen,expires_at,parent_id)
        VALUES ('parent/wsl','wsl','via parent','{"hostname":"wsl"}','linux','u','child:parent/wsl','relayed',1,999,'parent'),
               ('normal','normal','host','host:123','linux','u','normal','manual',1,999,NULL);"#).unwrap();
    drop(c);
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    let child = s.get_pending("parent/wsl").unwrap();
    assert_eq!(child.pairing_endpoint, "");
    let c = Connection::open(&path).unwrap();
    let inventory: String = c
        .query_row(
            "SELECT inventory_json FROM pending_nodes WHERE id='parent/wsl'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(inventory, r#"{"hostname":"wsl"}"#);
    assert_eq!(
        s.get_pending("normal").unwrap().pairing_endpoint,
        "host:123"
    );
}

#[test]
fn reopen_is_idempotent_and_keeps_data() {
    let (_d, p) = file_db();
    {
        let s = Store::open(&p).unwrap();
        s.insert_node(&node("win-desktop")).unwrap();
        s.set_setting("k", "v").unwrap();
    }
    let s = Store::open(&p).unwrap();
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(s.get_node("win-desktop").unwrap().display_name, "name-win-desktop");
    assert_eq!(s.get_setting("k").unwrap().as_deref(), Some("v"));
}

#[test]
fn newer_schema_is_refused() {
    let (_d, p) = file_db();
    drop(Store::open(&p).unwrap());
    Connection::open(&p)
        .unwrap()
        .pragma_update(None, "user_version", 99)
        .unwrap();
    match Store::open(&p) {
        Err(Error::UnsupportedSchema {
            found: 99,
            supported,
        }) => assert_eq!(supported, SCHEMA_VERSION),
        other => panic!("unexpected: {:?}", other.map(|_| ())),
    }
}

// ---------- nodes ----------

#[test]
fn node_roundtrip_list_and_updates() {
    let s = mem();
    s.insert_node(&node("win-desktop")).unwrap();
    let mut child = node("win-desktop/wsl");
    child.parent_id = Some("win-desktop".into());
    s.insert_node(&child).unwrap();
    assert_eq!(s.get_node("win-desktop/wsl").unwrap(), child);
    let ids: Vec<_> = s.list_nodes().unwrap().into_iter().map(|n| n.id).collect();
    assert_eq!(ids, ["win-desktop", "win-desktop/wsl"]);

    s.set_node_status("win-desktop", NodeStatus::Online).unwrap();
    s.touch_node("win-desktop", 555).unwrap();
    s.set_node_inventory("win-desktop", "{\"cpu\":4}", 556).unwrap();
    assert_eq!(s.inventory_updated_at("win-desktop").unwrap(), Some(556));
    let n = s.get_node("win-desktop").unwrap();
    assert_eq!(n.status, NodeStatus::Online);
    assert_eq!(n.last_seen, Some(555));
    assert_eq!(n.inventory_json.as_deref(), Some("{\"cpu\":4}"));
}

#[test]
fn node_errors() {
    let s = mem();
    s.insert_node(&node("a")).unwrap();
    assert!(matches!(
        s.insert_node(&node("a")),
        Err(Error::Constraint(_))
    ));
    let mut orphan = node("b");
    orphan.parent_id = Some("missing".into());
    assert!(matches!(s.insert_node(&orphan), Err(Error::Constraint(_))));
    assert!(matches!(s.get_node("zz"), Err(Error::NotFound { .. })));
    assert!(matches!(
        s.set_node_status("zz", NodeStatus::Online),
        Err(Error::NotFound { .. })
    ));
    assert!(matches!(s.touch_node("zz", 1), Err(Error::NotFound { .. })));
    assert!(matches!(
        s.set_node_inventory("zz", "{}", 1),
        Err(Error::NotFound { .. })
    ));
    assert!(matches!(s.delete_node("zz"), Err(Error::NotFound { .. })));
}

#[test]
fn delete_node_removes_certs_and_tasks_but_keeps_audit_and_refuses_with_children() {
    let s = mem();
    s.insert_node(&node("p")).unwrap();
    let mut c = node("p/wsl");
    c.parent_id = Some("p".into());
    s.insert_node(&c).unwrap();
    s.insert_certificate(&cert("01", "p")).unwrap();
    s.insert_task(&task("t1", "p", TaskState::Done, None))
        .unwrap();
    s.append_audit(&new_entry(1)).unwrap();

    assert!(matches!(s.delete_node("p"), Err(Error::Constraint(_))));
    s.delete_node("p/wsl").unwrap();
    s.delete_node("p").unwrap();
    assert!(matches!(s.get_node("p"), Err(Error::NotFound { .. })));
    assert!(s.list_certificates("p").unwrap().is_empty());
    assert!(matches!(s.get_task("t1"), Err(Error::NotFound { .. })));
    assert_eq!(s.list_audit().unwrap().len(), 1);
}

// ---------- pending nodes ----------

#[test]
fn pending_lifecycle() {
    let s = mem();
    s.insert_pending(&pending("p1", "fpA", 200), 10).unwrap();
    s.insert_pending(&pending("p2", "fpB", 50), 10).unwrap();
    assert_eq!(s.get_pending("p1").unwrap().fingerprint, "fpA");
    // listing hides expired entries
    let ids: Vec<_> = s
        .list_pending(100)
        .unwrap()
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(ids, ["p1"]);
    assert_eq!(s.purge_expired_pending(100).unwrap(), 1);
    assert!(matches!(s.get_pending("p2"), Err(Error::NotFound { .. })));
    s.delete_pending("p1").unwrap();
    assert!(matches!(
        s.delete_pending("p1"),
        Err(Error::NotFound { .. })
    ));
}

#[test]
fn pending_errors() {
    let s = mem();
    s.insert_pending(&pending("p1", "fpA", 200), 10).unwrap();
    assert!(matches!(
        s.insert_pending(&pending("p1", "other", 200), 10),
        Err(Error::Constraint(_))
    ));
    assert!(matches!(
        s.insert_pending(&pending("p9", "fpA", 200), 10),
        Err(Error::Constraint(_))
    ));
    assert!(matches!(s.get_pending("nope"), Err(Error::NotFound { .. })));
    assert_eq!(s.list_pending(0).unwrap().len(), 1);
}

#[test]
fn pending_source_variants_roundtrip() {
    let s = mem();
    for (i, src) in [
        PendingSource::Mdns,
        PendingSource::Manual,
        PendingSource::Local,
        PendingSource::Relayed,
    ]
    .into_iter()
    .enumerate()
    {
        let mut p = pending(&format!("p{i}"), &format!("f{i}"), 99);
        p.source = src;
        s.insert_pending(&p, 10).unwrap();
        assert_eq!(s.get_pending(&format!("p{i}")).unwrap().source, src);
    }
}

// ---------- certificates ----------

#[test]
fn certificate_insert_get_list_revoke() {
    let s = mem();
    s.insert_node(&node("p")).unwrap();
    s.insert_certificate(&cert("01", "p")).unwrap();
    s.insert_certificate(&cert("02", "p")).unwrap();
    assert_eq!(s.get_certificate("01").unwrap(), cert("01", "p"));
    assert_eq!(s.list_certificates("p").unwrap().len(), 2);
    assert_eq!(s.cert_status("01").unwrap(), CertStatus::Valid);
    s.revoke_certificate("01", 777, "stolen").unwrap();
    assert_eq!(s.cert_status("01").unwrap(), CertStatus::Revoked);
    assert_eq!(s.cert_status("02").unwrap(), CertStatus::Valid);
    let c = s.get_certificate("01").unwrap();
    assert_eq!(c.revoked_at, Some(777));
    assert_eq!(c.revoke_reason.as_deref(), Some("stolen"));
}

#[test]
fn certificate_errors() {
    let s = mem();
    s.insert_node(&node("p")).unwrap();
    s.insert_certificate(&cert("01", "p")).unwrap();
    assert!(matches!(
        s.insert_certificate(&cert("01", "p")),
        Err(Error::Constraint(_))
    ));
    assert!(matches!(
        s.insert_certificate(&cert("09", "ghost")),
        Err(Error::Constraint(_))
    ));
    assert!(matches!(
        s.get_certificate("zz"),
        Err(Error::NotFound { .. })
    ));
    assert!(matches!(
        s.revoke_certificate("zz", 1, "x"),
        Err(Error::NotFound { .. })
    ));
    s.revoke_certificate("01", 5, "a").unwrap();
    assert!(matches!(
        s.revoke_certificate("01", 6, "b"),
        Err(Error::InvalidState(_))
    ));
    // first revocation untouched
    assert_eq!(s.get_certificate("01").unwrap().revoked_at, Some(5));
    assert_eq!(s.cert_status("unknown").unwrap(), CertStatus::Unknown);
}

// ---------- tasks ----------

#[test]
fn task_lifecycle_done_and_failed() {
    let s = mem();
    s.insert_node(&node("p")).unwrap();
    s.insert_task(&task("t1", "p", TaskState::Queued, Some(600)))
        .unwrap();
    assert_eq!(s.get_task("t1").unwrap().state, TaskState::Queued);
    s.start_task("t1", 1010).unwrap();
    let t = s.get_task("t1").unwrap();
    assert_eq!((t.state, t.started_at), (TaskState::Running, Some(1010)));
    s.finish_task("t1", TaskState::Done, 1020, Some(0)).unwrap();
    let t = s.get_task("t1").unwrap();
    assert_eq!(
        (t.state, t.finished_at, t.exit_code),
        (TaskState::Done, Some(1020), Some(0))
    );

    s.insert_task(&task("t2", "p", TaskState::Running, None))
        .unwrap();
    s.finish_task("t2", TaskState::Failed, 1030, Some(2))
        .unwrap();
    assert_eq!(s.get_task("t2").unwrap().state, TaskState::Failed);
}

#[test]
fn task_cancel_and_errors() {
    let s = mem();
    s.insert_node(&node("p")).unwrap();
    s.insert_task(&task("t1", "p", TaskState::Queued, Some(60)))
        .unwrap();
    s.cancel_task("t1", 1005).unwrap();
    let t = s.get_task("t1").unwrap();
    assert_eq!((t.state, t.finished_at), (TaskState::Cancelled, Some(1005)));
    // terminal states cannot move
    assert!(matches!(s.start_task("t1", 1), Err(Error::InvalidState(_))));
    assert!(matches!(
        s.cancel_task("t1", 1),
        Err(Error::InvalidState(_))
    ));
    assert!(matches!(
        s.finish_task("t1", TaskState::Done, 1, None),
        Err(Error::InvalidState(_))
    ));
    // finish needs running, and only done/failed
    s.insert_task(&task("t2", "p", TaskState::Queued, None))
        .unwrap();
    assert!(matches!(
        s.finish_task("t2", TaskState::Done, 1, None),
        Err(Error::InvalidState(_))
    ));
    s.start_task("t2", 1).unwrap();
    assert!(matches!(
        s.finish_task("t2", TaskState::Queued, 1, None),
        Err(Error::InvalidState(_))
    ));
    assert_eq!(s.get_task("t2").unwrap().state, TaskState::Running);
    // missing / duplicate / orphan
    assert!(matches!(s.start_task("zz", 1), Err(Error::NotFound { .. })));
    assert!(matches!(
        s.cancel_task("zz", 1),
        Err(Error::NotFound { .. })
    ));
    assert!(matches!(
        s.finish_task("zz", TaskState::Done, 1, None),
        Err(Error::NotFound { .. })
    ));
    assert!(matches!(s.get_task("zz"), Err(Error::NotFound { .. })));
    assert!(matches!(
        s.insert_task(&task("t1", "p", TaskState::Queued, None)),
        Err(Error::Constraint(_))
    ));
    assert!(matches!(
        s.insert_task(&task("t9", "ghost", TaskState::Queued, None)),
        Err(Error::Constraint(_))
    ));
}

#[test]
fn queued_ttl_expiry() {
    let s = mem();
    s.insert_node(&node("p")).unwrap();
    s.insert_task(&task("short", "p", TaskState::Queued, Some(60)))
        .unwrap(); // dies at 1060
    s.insert_task(&task("long", "p", TaskState::Queued, Some(600)))
        .unwrap();
    s.insert_task(&task("nottl", "p", TaskState::Queued, None))
        .unwrap();
    s.insert_task(&task("run", "p", TaskState::Running, Some(1)))
        .unwrap();

    // before expiry boundary
    let ids: Vec<_> = s
        .list_queued("p", 1059)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["short", "long", "nottl"]);
    assert_eq!(s.expire_queued(1059).unwrap(), 0);
    // at the boundary the task is expired (created_at + ttl <= now)
    assert_eq!(s.expire_queued(1060).unwrap(), 1);
    assert_eq!(s.get_task("short").unwrap().state, TaskState::Expired);
    assert_eq!(s.get_task("short").unwrap().finished_at, Some(1060));
    let ids: Vec<_> = s
        .list_queued("p", 1060)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["long", "nottl"]);
    // running task with a ttl is never expired
    assert_eq!(s.get_task("run").unwrap().state, TaskState::Running);
}

#[test]
fn list_queued_hides_due_tasks_even_before_sweep() {
    let s = mem();
    s.insert_node(&node("p")).unwrap();
    s.insert_task(&task("short", "p", TaskState::Queued, Some(10)))
        .unwrap();
    assert!(s.list_queued("p", 5000).unwrap().is_empty());
    assert!(s.list_queued("other", 0).unwrap().is_empty());
}

// ---------- settings ----------

#[test]
fn settings_get_set_overwrite() {
    let s = mem();
    assert_eq!(s.get_setting("cert_lifetime_days").unwrap(), None);
    s.set_setting("cert_lifetime_days", "30").unwrap();
    s.set_setting("cert_lifetime_days", "7").unwrap();
    assert_eq!(
        s.get_setting("cert_lifetime_days").unwrap().as_deref(),
        Some("7")
    );
}

// ---------- audit chain ----------

fn filled(n: i64) -> (tempfile::TempDir, std::path::PathBuf, Store) {
    let (d, p) = file_db();
    let s = Store::open(&p).unwrap();
    for i in 1..=n {
        s.append_audit(&new_entry(i)).unwrap();
    }
    (d, p, s)
}

fn raw(p: &std::path::Path) -> Connection {
    Connection::open(p).unwrap()
}

#[test]
fn audit_genesis_convention_is_pinned() {
    assert_eq!(GENESIS_PREV_HASH, "0".repeat(64));
    let s = mem();
    let e = s.append_audit(&new_entry(1)).unwrap();
    assert_eq!(e.seq, 1);
    assert_eq!(e.prev_hash, GENESIS_PREV_HASH);
    assert_eq!(e.hash.len(), 64);
    assert!(e
        .hash
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    let e2 = s.append_audit(&new_entry(2)).unwrap();
    assert_eq!((e2.seq, e2.prev_hash.as_str()), (2, e.hash.as_str()));
    assert_eq!(s.list_audit().unwrap(), vec![e, e2]);
}

#[test]
fn audit_hash_is_deterministic_and_covers_every_field() {
    let base = new_entry(2);
    let h = |e: &NewAuditEntry| audit_hash(1, e, GENESIS_PREV_HASH);
    assert_eq!(h(&base), h(&base.clone()));
    let mut v = base.clone();
    v.ts += 1;
    assert_ne!(h(&v), h(&base));
    let mut v = base.clone();
    v.actor = "core".into();
    assert_ne!(h(&v), h(&base));
    let mut v = base.clone();
    v.action.push('x');
    assert_ne!(h(&v), h(&base));
    let mut v = base.clone();
    v.target_node = None;
    assert_ne!(h(&v), h(&base));
    let mut v = base.clone();
    v.target_node = Some(String::new());
    assert_ne!(
        h(&v),
        h(&NewAuditEntry {
            target_node: None,
            ..base.clone()
        })
    );
    let mut v = base.clone();
    v.params_json.push(' ');
    assert_ne!(h(&v), h(&base));
    let mut v = base.clone();
    v.outcome = "denied".into();
    assert_ne!(h(&v), h(&base));
    assert_ne!(audit_hash(2, &base, GENESIS_PREV_HASH), h(&base));
    assert_ne!(audit_hash(1, &base, &"1".repeat(64)), h(&base));
    // field boundaries are unambiguous
    let a = NewAuditEntry {
        actor: "ab".into(),
        action: "c".into(),
        ..base.clone()
    };
    let b = NewAuditEntry {
        actor: "a".into(),
        action: "bc".into(),
        ..base.clone()
    };
    assert_ne!(h(&a), h(&b));
}

#[test]
fn audit_empty_and_valid_chain_verify() {
    let s = mem();
    assert_eq!(s.verify_chain().unwrap(), ChainStatus::Valid { entries: 0 });
    for i in 1..=10 {
        s.append_audit(&new_entry(i)).unwrap();
    }
    assert_eq!(
        s.verify_chain().unwrap(),
        ChainStatus::Valid { entries: 10 }
    );
}

#[test]
fn audit_chain_survives_reopen() {
    let (_d, p, s) = filled(3);
    drop(s);
    let s = Store::open(&p).unwrap();
    let e = s.append_audit(&new_entry(4)).unwrap();
    assert_eq!(e.seq, 4);
    assert_eq!(s.verify_chain().unwrap(), ChainStatus::Valid { entries: 4 });
}

#[test]
fn audit_update_and_delete_are_rejected_by_triggers() {
    let (_d, p, s) = filled(3);
    assert!(raw(&p)
        .execute("UPDATE audit_log SET params_json='x' WHERE seq=2", [])
        .is_err());
    assert!(raw(&p)
        .execute("DELETE FROM audit_log WHERE seq=2", [])
        .is_err());
    assert_eq!(s.verify_chain().unwrap(), ChainStatus::Valid { entries: 3 });
}

#[test]
fn audit_tamper_details_detected_at_right_seq() {
    let (_d, p, s) = filled(5);
    let c = raw(&p);
    c.execute_batch("DROP TRIGGER audit_log_no_update").unwrap();
    c.execute(
        "UPDATE audit_log SET params_json='{\"evil\":1}' WHERE seq=3",
        [],
    )
    .unwrap();
    assert_eq!(
        s.verify_chain().unwrap(),
        ChainStatus::Broken {
            seq: 3,
            reason: BrokenReason::HashMismatch
        }
    );
}

#[test]
fn audit_tamper_with_rehash_breaks_next_link() {
    // attacker rewrites row 2 and recomputes its own hash but not the following rows
    let (_d, p, s) = filled(4);
    let orig = s.list_audit().unwrap();
    let c = raw(&p);
    c.execute_batch("DROP TRIGGER audit_log_no_update").unwrap();
    let mut forged = new_entry(2);
    forged.action = "forged".into();
    let h = audit_hash(2, &forged, &orig[0].hash);
    c.execute(
        "UPDATE audit_log SET action='forged', hash=?1 WHERE seq=2",
        [&h],
    )
    .unwrap();
    assert_eq!(
        s.verify_chain().unwrap(),
        ChainStatus::Broken {
            seq: 3,
            reason: BrokenReason::PrevHashMismatch
        }
    );
}

#[test]
fn audit_delete_middle_row_detected() {
    let (_d, p, s) = filled(5);
    let c = raw(&p);
    c.execute_batch("DROP TRIGGER audit_log_no_delete").unwrap();
    c.execute("DELETE FROM audit_log WHERE seq=3", []).unwrap();
    assert_eq!(
        s.verify_chain().unwrap(),
        ChainStatus::Broken {
            seq: 3,
            reason: BrokenReason::MissingSeq
        }
    );
}

#[test]
fn audit_delete_first_row_detected() {
    let (_d, p, s) = filled(3);
    let c = raw(&p);
    c.execute_batch("DROP TRIGGER audit_log_no_delete").unwrap();
    c.execute("DELETE FROM audit_log WHERE seq=1", []).unwrap();
    assert_eq!(
        s.verify_chain().unwrap(),
        ChainStatus::Broken {
            seq: 1,
            reason: BrokenReason::MissingSeq
        }
    );
}

#[test]
fn audit_swap_two_rows_detected() {
    let (_d, p, s) = filled(5);
    let c = raw(&p);
    c.execute_batch("DROP TRIGGER audit_log_no_update").unwrap();
    c.execute_batch(
        "UPDATE audit_log SET seq=-1 WHERE seq=2;
         UPDATE audit_log SET seq=2 WHERE seq=4;
         UPDATE audit_log SET seq=4 WHERE seq=-1;",
    )
    .unwrap();
    assert_eq!(
        s.verify_chain().unwrap(),
        ChainStatus::Broken {
            seq: 2,
            reason: BrokenReason::HashMismatch
        }
    );
}

#[test]
fn audit_append_after_tamper_is_not_hidden() {
    let (_d, p, s) = filled(3);
    let c = raw(&p);
    c.execute_batch("DROP TRIGGER audit_log_no_update").unwrap();
    c.execute("UPDATE audit_log SET outcome='x' WHERE seq=1", [])
        .unwrap();
    s.append_audit(&new_entry(4)).unwrap();
    assert!(matches!(
        s.verify_chain().unwrap(),
        ChainStatus::Broken { seq: 1, .. }
    ));
}

// ---------- reopened T2: hardening ----------

#[test]
fn audit_replace_is_rejected() {
    let (_d, p, s) = filled(3);
    let before = s.list_audit().unwrap();
    let result = raw(&p).execute_batch(
        "INSERT OR REPLACE INTO audit_log
         SELECT seq, ts, actor, action, target_node, params_json,
                'changed', prev_hash, hash
         FROM audit_log WHERE seq = 3",
    );
    assert!(result.is_err());
    assert_eq!(s.list_audit().unwrap(), before);
}

#[test]
fn audit_insert_must_be_exactly_next_seq() {
    let (_d, p, s) = filled(2);
    let before = s.list_audit().unwrap();
    let c = raw(&p);
    let ins = |seq: &str| {
        c.execute_batch(&format!(
            "INSERT INTO audit_log VALUES ({seq}, 1, 'a', 'b', NULL, '{{}}', 'ok', 'p', 'h')"
        ))
    };
    assert!(ins("2").is_err()); // re-insert
    assert!(ins("4").is_err()); // gap
    assert!(ins("NULL").is_err()); // implicit rowid
    assert_eq!(s.list_audit().unwrap(), before);
    // genesis must also be seq 1
    let (_d2, p2) = file_db();
    drop(Store::open(&p2).unwrap());
    let c2 = raw(&p2);
    assert!(c2
        .execute_batch("INSERT INTO audit_log VALUES (5, 1, 'a', 'b', NULL, '{}', 'ok', 'p', 'h')")
        .is_err());
    c2.execute_batch("INSERT INTO audit_log VALUES (1, 1, 'a', 'b', NULL, '{}', 'ok', 'p', 'h')")
        .unwrap();
}

#[test]
fn text_primary_keys_reject_null() {
    let (_d, p) = file_db();
    drop(Store::open(&p).unwrap());
    let c = raw(&p);
    for sql in [
        "INSERT INTO settings VALUES(NULL,'a')",
        "INSERT INTO nodes (id,display_name,os,user,host,fingerprint,status,bound_at)
         VALUES (NULL,'d','o','u','h','f','offline',1)",
        "INSERT INTO pending_nodes (id,name,address,pairing_endpoint,os,user,fingerprint,source,
            first_seen,expires_at) VALUES (NULL,'n','a','e','o','u','f','mdns',1,2)",
        "INSERT INTO certificates (serial,node_id,fingerprint,not_before,not_after)
         VALUES (NULL,'x','f',0,1)",
        "INSERT INTO tasks (id,node_id,kind,request_json,state,created_at)
         VALUES (NULL,'x','k','{}','queued',1)",
        "INSERT INTO revoked_serials (serial,revoked_at,reason) VALUES (NULL,1,'r')",
    ] {
        let err = c.execute_batch(sql).unwrap_err().to_string();
        assert!(err.contains("NOT NULL"), "{sql}: {err}");
    }
}

#[test]
fn audit_hash_canonical_vectors() {
    for (actor, action, target, expected) in [
        (
            "é",
            "ab",
            None,
            "519fbcc54ef7a844f422782f1489ef8045003f016c0358225c1c4eb95b77f16b",
        ),
        (
            "éa",
            "b",
            None,
            "976b4b65c5a930a1cdb8622e3c6a13072d1138c7b0e2efd54c44fca5239b2718",
        ),
        (
            "é",
            "ab",
            Some(String::new()),
            "69d5c3f0b554a7889e7fc6930fac79f5176a32afd7e9ca766893626396c603be",
        ),
    ] {
        let entry = NewAuditEntry {
            ts: -1,
            actor: actor.into(),
            action: action.into(),
            target_node: target,
            params_json: "{}".into(),
            outcome: "ok".into(),
        };
        assert_eq!(audit_hash(1, &entry, GENESIS_PREV_HASH), expected);
    }
}

#[test]
fn start_task_refuses_elapsed_ttl_and_is_atomic_across_connections() {
    let (_d, p) = file_db();
    let a = Store::open(&p).unwrap();
    let b = Store::open(&p).unwrap();
    a.insert_node(&node("p")).unwrap();
    a.insert_task(&task("t1", "p", TaskState::Queued, Some(60)))
        .unwrap(); // created 1000, dies at 1060
                   // not yet swept, but TTL elapsed: refused, still queued
    assert!(matches!(
        a.start_task("t1", 1060),
        Err(Error::InvalidState(_))
    ));
    assert_eq!(a.get_task("t1").unwrap().state, TaskState::Queued);
    // expire via one connection, start via the other
    assert_eq!(a.expire_queued(1060).unwrap(), 1);
    assert!(matches!(
        b.start_task("t1", 1000),
        Err(Error::InvalidState(_))
    ));
    let t = b.get_task("t1").unwrap();
    assert_eq!((t.state, t.started_at), (TaskState::Expired, None));
    // inside the TTL it starts
    a.insert_task(&task("t2", "p", TaskState::Queued, Some(60)))
        .unwrap();
    b.start_task("t2", 1059).unwrap();
    assert_eq!(a.get_task("t2").unwrap().state, TaskState::Running);
    // terminal tasks stay put via a stale view
    assert!(matches!(
        a.cancel_task("t1", 2000),
        Err(Error::InvalidState(_))
    ));
    assert_eq!(a.get_task("t1").unwrap().state, TaskState::Expired);
}

#[test]
fn second_revoke_keeps_first_revocation() {
    let (_d, p) = file_db();
    let a = Store::open(&p).unwrap();
    let b = Store::open(&p).unwrap();
    a.insert_node(&node("p")).unwrap();
    a.insert_certificate(&cert("01", "p")).unwrap();
    a.revoke_certificate("01", 5, "first").unwrap();
    assert!(matches!(
        b.revoke_certificate("01", 9, "second"),
        Err(Error::InvalidState(_))
    ));
    let c = b.get_certificate("01").unwrap();
    assert_eq!(
        (c.revoked_at, c.revoke_reason.as_deref()),
        (Some(5), Some("first"))
    );
    assert!(matches!(
        b.revoke_certificate("zz", 9, "x"),
        Err(Error::NotFound { .. })
    ));
}

#[test]
fn invalid_stored_enum_is_corrupt() {
    let (_d, p) = file_db();
    let s = Store::open(&p).unwrap();
    s.insert_node(&node("p")).unwrap();
    // recreate tables without their CHECK constraints, then store bad values
    raw(&p)
        .execute_batch(
            "DROP TABLE pending_nodes;
             CREATE TABLE pending_nodes (id, name, address, pairing_endpoint, os, user,
                fingerprint, app, role, source, first_seen, expires_at, parent_id, inventory_json);
             INSERT INTO pending_nodes VALUES ('x','n','a','e','o','u','f','client',NULL,'bogus',1,99,NULL,NULL);
             DROP TABLE tasks;
             CREATE TABLE tasks (id, node_id, kind, request_json, state, created_at,
                started_at, finished_at, exit_code, ttl);
             INSERT INTO tasks VALUES ('t','p','k','{}','weird',1,NULL,NULL,NULL,NULL);",
        )
        .unwrap();
    assert!(matches!(s.get_pending("x"), Err(Error::Corrupt(m)) if m.contains("bogus")));
    assert!(matches!(s.list_pending(0), Err(Error::Corrupt(_))));
    assert!(matches!(s.get_task("t"), Err(Error::Corrupt(m)) if m.contains("weird")));
}

#[test]
fn verify_chain_reports_undecodable_row_as_broken() {
    let (_d, p, s) = filled(4);
    let c = raw(&p);
    c.execute_batch("DROP TRIGGER audit_log_no_update").unwrap();
    c.execute("UPDATE audit_log SET ts = 'not-a-number' WHERE seq = 3", [])
        .unwrap();
    assert_eq!(
        s.verify_chain().unwrap(),
        ChainStatus::Broken {
            seq: 3,
            reason: BrokenReason::UndecodableRow
        }
    );
}

#[cfg(unix)]
#[test]
fn database_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let (_d, p) = file_db();
    drop(Store::open(&p).unwrap());
    assert_eq!(mode(&p), 0o600);
    // a looser existing file is tightened on open
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    let s = Store::open(&p).unwrap();
    s.set_setting("k", "v").unwrap();
    assert_eq!(mode(&p), 0o600);
}

#[test]
fn revocation_survives_node_removal() {
    let s = mem();
    s.insert_node(&node("p")).unwrap();
    s.insert_certificate(&cert("01", "p")).unwrap();
    s.insert_certificate(&cert("02", "p")).unwrap();
    s.revoke_certificate("01", 5, "stolen").unwrap();
    s.delete_node("p").unwrap();
    assert!(matches!(
        s.get_certificate("01"),
        Err(Error::NotFound { .. })
    ));
    assert_eq!(s.cert_status("01").unwrap(), CertStatus::Revoked);
    // an unrevoked cert of the removed node is simply unknown (fail closed)
    assert_eq!(s.cert_status("02").unwrap(), CertStatus::Unknown);
    assert_eq!(s.cert_status("nope").unwrap(), CertStatus::Unknown);
}

#[test]
fn insert_of_already_revoked_cert_is_recorded_and_ledger_is_append_only() {
    let (_d, p) = file_db();
    let s = Store::open(&p).unwrap();
    s.insert_node(&node("p")).unwrap();
    let mut c = cert("07", "p");
    c.revoked_at = Some(3);
    c.revoke_reason = Some("pre".into());
    s.insert_certificate(&c).unwrap();
    s.delete_node("p").unwrap();
    assert_eq!(s.cert_status("07").unwrap(), CertStatus::Revoked);
    let r = raw(&p);
    assert!(r.execute_batch("DELETE FROM revoked_serials").is_err());
    assert!(r
        .execute_batch("UPDATE revoked_serials SET revoked_at = 0")
        .is_err());
    assert_eq!(s.cert_status("07").unwrap(), CertStatus::Revoked);
}

#[test]
fn pending_reannounce_replaces_expired_entry() {
    let s = mem();
    s.insert_pending(&pending("old", "fpA", 50), 10).unwrap();
    // same fingerprint, new id, after the old entry expired but before any purge
    s.insert_pending(&pending("new", "fpA", 500), 50).unwrap();
    assert!(matches!(s.get_pending("old"), Err(Error::NotFound { .. })));
    assert_eq!(s.get_pending("new").unwrap().expires_at, 500);
    // same id after expiry also replaces
    s.insert_pending(&pending("new", "fpA", 900), 500).unwrap();
    assert_eq!(s.get_pending("new").unwrap().expires_at, 900);
    // a live entry still conflicts and is left untouched
    assert!(matches!(
        s.insert_pending(&pending("other", "fpA", 999), 600),
        Err(Error::Constraint(_))
    ));
    assert_eq!(s.get_pending("new").unwrap().expires_at, 900);
}

#[cfg(unix)]
mod file_mode {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn new_database_is_created_0600_without_warnings() {
        let (_d, p) = file_db();
        let s = Store::open(&p).unwrap();
        assert_eq!(mode(&p), 0o600);
        assert!(s.warnings().is_empty());
    }

    #[test]
    fn owned_0644_database_is_tightened_to_0600() {
        let (_d, p) = file_db();
        drop(Store::open(&p).unwrap());
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        let s = Store::open(&p).unwrap();
        assert_eq!(mode(&p), 0o600);
        assert!(s.warnings().is_empty());
    }

    #[test]
    fn read_only_archive_opens_and_verifies_chain() {
        let (_d, p) = file_db();
        {
            let s = Store::open(&p).unwrap();
            s.append_audit(&NewAuditEntry {
                ts: 1,
                actor: "a".into(),
                action: "x".into(),
                target_node: None,
                params_json: "{}".into(),
                outcome: "ok".into(),
            })
            .unwrap();
        }
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o444)).unwrap();
        let s = Store::open(&p).unwrap();
        assert_eq!(s.verify_chain().unwrap(), ChainStatus::Valid { entries: 1 });
        // group/other bits dropped, but the archive is not made writable
        assert_eq!(mode(&p), 0o400);
    }

    #[test]
    fn symlinked_database_tightens_the_target_through_the_handle() {
        let (d, p) = file_db();
        drop(Store::open(&p).unwrap());
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        let link = d.path().join("link.db");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        drop(Store::open(&link).unwrap());
        assert_eq!(mode(&p), 0o600);
    }

    #[test]
    fn special_names_leave_no_file_behind() {
        let cwd = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        // run in a child with a temp cwd so a stray ":memory:" file would show up there
        let out = std::process::Command::new(exe)
            .args(["--exact", "file_mode::special_names_child", "--nocapture"])
            .envs([("NOVA_TEST_CHILD", "1")])
            .current_dir(cwd.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
        assert_eq!(std::fs::read_dir(cwd.path()).unwrap().count(), 0);
    }

    #[test]
    fn special_names_child() {
        if std::env::var_os("NOVA_TEST_CHILD").is_none() {
            return;
        }
        let s = Store::open(":memory:").unwrap();
        assert!(s.warnings().is_empty());
        drop(s);
        drop(Store::open("file::memory:").unwrap());
    }
}

#[test]
fn start_task_ttl_refusal_message_differs_from_wrong_state() {
    let s = mem();
    s.insert_node(&node("p")).unwrap();
    s.insert_task(&task("t1", "p", TaskState::Queued, Some(60)))
        .unwrap(); // created 1000, dies at 1060
    let Err(Error::InvalidState(ttl_msg)) = s.start_task("t1", 1060) else {
        panic!("expected InvalidState")
    };
    assert!(ttl_msg.contains("TTL elapsed"), "{ttl_msg}");
    assert_eq!(s.get_task("t1").unwrap().state, TaskState::Queued);

    s.insert_task(&task("t2", "p", TaskState::Queued, None))
        .unwrap();
    s.start_task("t2", 1).unwrap();
    let Err(Error::InvalidState(state_msg)) = s.start_task("t2", 2) else {
        panic!("expected InvalidState")
    };
    assert!(!state_msg.contains("TTL"), "{state_msg}");
    assert!(
        state_msg.contains("running -> running not allowed"),
        "{state_msg}"
    );

    // an already-expired task is a wrong-state refusal, not a TTL one
    s.insert_task(&task("t3", "p", TaskState::Queued, Some(10)))
        .unwrap();
    s.expire_queued(2000).unwrap();
    let Err(Error::InvalidState(m)) = s.start_task("t3", 1) else {
        panic!("expected InvalidState")
    };
    assert!(m.contains("expired -> running"), "{m}");
}

// ---------- roles (nova-control §4, §14) ----------

fn ctl(id: &str) -> Node {
    let mut n = node(id);
    n.role = Role::Control;
    n
}

#[test]
fn role_and_app_text_values_are_pinned() {
    assert_eq!(Role::Node.as_str(), "node");
    assert_eq!(Role::Control.as_str(), "control");
    assert_eq!(App::Client.as_str(), "client");
    assert_eq!(App::Control.as_str(), "control");
}

#[test]
fn role_check_rejects_other_values_on_every_table() {
    let (_d, p) = file_db();
    let s = Store::open(&p).unwrap();
    s.insert_node(&node("n")).unwrap();
    let c = raw(&p);
    let node_ins = |role: &str| {
        format!(
            "INSERT INTO nodes (id, display_name, os, user, host, fingerprint, role, status, bound_at)
             VALUES ('x','d','o','u','h','f',{role},'offline',1)"
        )
    };
    for bad in ["'admin'", "''", "'NODE'", "'Control'", "NULL"] {
        assert!(
            c.execute(&node_ins(bad), []).is_err(),
            "nodes accepted {bad}"
        );
        let cert_sql = format!(
            "INSERT INTO certificates (serial, node_id, role, fingerprint, not_before, not_after)
             VALUES ('s','n',{bad},'f',0,1)"
        );
        assert!(
            c.execute(&cert_sql, []).is_err(),
            "certificates accepted {bad}"
        );
        if bad != "NULL" {
            let pend = format!(
                "INSERT INTO pending_nodes (id, name, address, pairing_endpoint, os, user,
                    fingerprint, role, source, first_seen, expires_at)
                 VALUES ('p','n','a','e','o','u','f',{bad},'mdns',1,2)"
            );
            assert!(c.execute(&pend, []).is_err(), "pending accepted role {bad}");
        }
    }
    for bad in ["'server'", "''", "'Client'", "NULL"] {
        let pend = format!(
            "INSERT INTO pending_nodes (id, name, address, pairing_endpoint, os, user,
                fingerprint, app, source, first_seen, expires_at)
             VALUES ('p','n','a','e','o','u','f',{bad},'mdns',1,2)"
        );
        assert!(c.execute(&pend, []).is_err(), "pending accepted app {bad}");
    }
    // nothing leaked in, and the valid values are accepted
    assert_eq!(s.list_nodes().unwrap().len(), 1);
    assert!(s.list_pending(0).unwrap().is_empty());
    c.execute(&node_ins("'control'"), []).unwrap();
}

#[test]
fn absent_role_and_app_default_to_node_and_client() {
    let (_d, p) = file_db();
    let s = Store::open(&p).unwrap();
    let c = raw(&p);
    c.execute(
        "INSERT INTO nodes (id, display_name, os, user, host, fingerprint, status, bound_at)
         VALUES ('n','d','o','u','h','f','offline',1)",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO certificates (serial, node_id, fingerprint, not_before, not_after)
         VALUES ('s','n','f',0,1)",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO pending_nodes (id, name, address, pairing_endpoint, os, user, fingerprint,
            source, first_seen, expires_at) VALUES ('p','n','a','e','o','u','pf','mdns',1,99)",
        [],
    )
    .unwrap();
    assert_eq!(s.get_node("n").unwrap().role, Role::Node);
    assert_eq!(s.get_certificate("s").unwrap().role, Role::Node);
    let p = s.get_pending("p").unwrap();
    assert_eq!(p.app, App::Client);
    assert_eq!(p.role, None);
}

#[test]
fn role_and_app_roundtrip_on_every_function() {
    let s = mem();
    s.insert_node(&node("win-desktop")).unwrap();
    s.insert_node(&ctl("win-desktop-control")).unwrap();
    assert_eq!(s.get_node("win-desktop-control").unwrap().role, Role::Control);
    assert_eq!(s.get_node("win-desktop").unwrap().role, Role::Node);
    let roles: Vec<_> = s
        .list_nodes()
        .unwrap()
        .into_iter()
        .map(|n| (n.id, n.role))
        .collect();
    assert_eq!(
        roles,
        [
            ("win-desktop".to_string(), Role::Node),
            ("win-desktop-control".to_string(), Role::Control)
        ]
    );

    let mut c = cert("s1", "win-desktop-control");
    c.role = Role::Control;
    s.insert_certificate(&c).unwrap();
    s.insert_certificate(&cert("s2", "win-desktop")).unwrap();
    assert_eq!(s.get_certificate("s1").unwrap(), c);
    assert_eq!(s.list_certificates("win-desktop-control").unwrap(), [c]);
    assert_eq!(s.list_certificates("win-desktop").unwrap()[0].role, Role::Node);

    let mut p = pending("pc", "fpc", 100);
    p.app = App::Control;
    p.role = Some(Role::Control);
    s.insert_pending(&p, 0).unwrap();
    s.insert_pending(&pending("pn", "fpn", 100), 0).unwrap();
    assert_eq!(s.get_pending("pc").unwrap(), p);
    assert_eq!(s.get_pending("pn").unwrap().app, App::Client);
    assert_eq!(s.get_pending("pn").unwrap().role, None);
    let listed = s.list_pending(0).unwrap();
    assert_eq!(listed.iter().find(|x| x.id == "pc").unwrap(), &p);
}

#[test]
fn list_nodes_by_role_filters() {
    let s = mem();
    s.insert_node(&node("b")).unwrap();
    s.insert_node(&node("a")).unwrap();
    s.insert_node(&ctl("room")).unwrap();
    let ids = |v: Vec<Node>| v.into_iter().map(|n| n.id).collect::<Vec<_>>();
    assert_eq!(ids(s.list_nodes_by_role(Role::Node).unwrap()), ["a", "b"]);
    assert_eq!(ids(s.list_nodes_by_role(Role::Control).unwrap()), ["room"]);
    assert_eq!(s.list_nodes().unwrap().len(), 3);
    assert!(mem().list_nodes_by_role(Role::Control).unwrap().is_empty());
}

#[test]
fn exec_target_only_resolves_role_node() {
    let s = mem();
    s.insert_node(&node("win-desktop")).unwrap();
    s.insert_node(&ctl("room")).unwrap();
    assert_eq!(s.exec_target("win-desktop").unwrap().id, "win-desktop");
    // a control exists but is never a target: same error as an unknown id
    assert!(matches!(
        s.exec_target("room"),
        Err(Error::NotFound { entity: "node", ref key }) if key == "room"
    ));
    assert!(matches!(
        s.exec_target("ghost"),
        Err(Error::NotFound { .. })
    ));
    // get_node is unrestricted
    assert_eq!(s.get_node("room").unwrap().role, Role::Control);
}

#[test]
fn list_pending_by_app_filters_unexpired() {
    let s = mem();
    let mut c = pending("c", "f1", 100);
    c.app = App::Control;
    s.insert_pending(&c, 0).unwrap();
    s.insert_pending(&pending("n", "f2", 100), 0).unwrap();
    s.insert_pending(&pending("old", "f3", 5), 0).unwrap();
    let ids = |v: Vec<PendingNode>| v.into_iter().map(|n| n.id).collect::<Vec<_>>();
    assert_eq!(ids(s.list_pending_by_app(App::Control, 10).unwrap()), ["c"]);
    assert_eq!(ids(s.list_pending_by_app(App::Client, 10).unwrap()), ["n"]);
    assert_eq!(
        ids(s.list_pending_by_app(App::Client, 0).unwrap()),
        ["n", "old"]
    );
}

#[test]
fn invalid_stored_role_is_corrupt() {
    let (_d, p) = file_db();
    let s = Store::open(&p).unwrap();
    raw(&p)
        .execute_batch(
            "DROP TABLE pending_nodes;
             CREATE TABLE pending_nodes (id, name, address, pairing_endpoint, os, user,
                fingerprint, app, role, source, first_seen, expires_at, parent_id, inventory_json);
             INSERT INTO pending_nodes VALUES ('x','n','a','e','o','u','f','client','root','mdns',1,99,NULL,NULL);
             INSERT INTO pending_nodes VALUES ('y','n','a','e','o','u','g','tv',NULL,'mdns',1,99,NULL,NULL);",
        )
        .unwrap();
    assert!(matches!(s.get_pending("x"), Err(Error::Corrupt(m)) if m.contains("root")));
    assert!(matches!(s.get_pending("y"), Err(Error::Corrupt(m)) if m.contains("tv")));
}

// ---------- follow-ups of 3a9cc02 ----------

#[test]
fn exec_target_resolves_online_and_offline_but_never_revoked() {
    let s = mem();
    for (id, st) in [
        ("on", NodeStatus::Online),
        ("off", NodeStatus::Offline),
        ("rev", NodeStatus::Revoked),
    ] {
        let mut n = node(id);
        n.status = st;
        s.insert_node(&n).unwrap();
    }
    assert_eq!(s.exec_target("on").unwrap().status, NodeStatus::Online);
    assert_eq!(s.exec_target("off").unwrap().status, NodeStatus::Offline);
    assert!(matches!(
        s.exec_target("rev"),
        Err(Error::NotFound { entity: "node", ref key }) if key == "rev"
    ));
    // a status change is honoured at once, in both directions
    s.set_node_status("on", NodeStatus::Revoked).unwrap();
    assert!(matches!(s.exec_target("on"), Err(Error::NotFound { .. })));
    s.set_node_status("rev", NodeStatus::Offline).unwrap();
    assert!(s.exec_target("rev").is_ok());
    // a revoked control is also just NotFound
    let mut c = ctl("room");
    c.status = NodeStatus::Revoked;
    s.insert_node(&c).unwrap();
    assert!(matches!(s.exec_target("room"), Err(Error::NotFound { .. })));
}

#[test]
fn certificate_role_must_match_node_role() {
    let s = mem();
    s.insert_node(&node("win-desktop")).unwrap();
    s.insert_node(&ctl("room")).unwrap();
    let mut bad = cert("s1", "win-desktop");
    bad.role = Role::Control;
    assert!(matches!(
        s.insert_certificate(&bad),
        Err(Error::Constraint(_))
    ));
    let mut bad2 = cert("s2", "room");
    bad2.role = Role::Node;
    assert!(matches!(
        s.insert_certificate(&bad2),
        Err(Error::Constraint(_))
    ));
    assert!(s.list_certificates("win-desktop").unwrap().is_empty());
    assert!(s.list_certificates("room").unwrap().is_empty());
    // matching roles still work
    s.insert_certificate(&cert("s3", "win-desktop")).unwrap();
    let mut ok = cert("s4", "room");
    ok.role = Role::Control;
    s.insert_certificate(&ok).unwrap();
    // unknown node keeps its previous error
    assert!(matches!(
        s.insert_certificate(&cert("s5", "ghost")),
        Err(Error::Constraint(_))
    ));
}

#[test]
fn certificate_role_mismatch_is_blocked_on_a_raw_connection() {
    let (_d, p) = file_db();
    let s = Store::open(&p).unwrap();
    s.insert_node(&node("win-desktop")).unwrap();
    let c = raw(&p);
    let ins = "INSERT INTO certificates (serial,node_id,role,fingerprint,not_before,not_after)
               VALUES ('r1','win-desktop','control','f',0,1)";
    assert!(c.execute(ins, []).is_err());
    // foreign keys off on the raw connection: still blocked
    c.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    assert!(c.execute(ins, []).is_err());
    // changing the role of an existing certificate is blocked too
    c.execute(
        "INSERT INTO certificates (serial,node_id,role,fingerprint,not_before,not_after)
         VALUES ('r2','win-desktop','node','f',0,1)",
        [],
    )
    .unwrap();
    assert!(c
        .execute(
            "UPDATE certificates SET role='control' WHERE serial='r2'",
            []
        )
        .is_err());
    assert_eq!(s.get_certificate("r2").unwrap().role, Role::Node);
}

#[test]
fn schema_drift_is_detected_at_open() {
    let (_d, p) = file_db();
    drop(Store::open(&p).unwrap());
    // earlier in-place v1: same user_version, `nodes` without `role`
    raw(&p)
        .execute_batch(
            "DROP TRIGGER certificates_role_matches_node_ins;
             DROP TRIGGER certificates_role_matches_node_upd;
             ALTER TABLE nodes DROP COLUMN role;",
        )
        .unwrap();
    let Err(e) = Store::open(&p) else {
        panic!("drifted database opened")
    };
    assert!(matches!(e, Error::SchemaDrift(_)), "{e:?}");
    let m = e.to_string();
    assert!(m.contains("nodes.role") && m.contains("recreate"), "{m}");
}

#[test]
fn schema_drift_detects_missing_table_and_missing_trigger() {
    let (_d, p) = file_db();
    drop(Store::open(&p).unwrap());
    raw(&p)
        .execute_batch("DROP TRIGGER certificates_role_matches_node_ins")
        .unwrap();
    assert!(matches!(Store::open(&p), Err(Error::SchemaDrift(_))));
    let (_d2, p2) = file_db();
    drop(Store::open(&p2).unwrap());
    raw(&p2).execute_batch("DROP TABLE settings").unwrap();
    assert!(matches!(Store::open(&p2), Err(Error::SchemaDrift(_))));
}

fn audit_entry(action: &str) -> NewAuditEntry {
    NewAuditEntry {
        ts: 1,
        actor: "core".into(),
        action: action.into(),
        target_node: None,
        params_json: "{}".into(),
        outcome: "ok".into(),
    }
}

#[test]
fn transaction_commits_together_and_rolls_back_on_error_and_panic() {
    let s = mem();
    s.insert_node(&node("a")).unwrap();
    s.transaction(|s| {
        s.set_node_status("a", NodeStatus::Online)?;
        s.append_audit(&audit_entry("x")).map(|_| ())
    })
    .unwrap();
    assert_eq!(s.get_node("a").unwrap().status, NodeStatus::Online);
    assert_eq!(s.list_audit().unwrap().len(), 1);
    let e = s
        .transaction(|s| {
            s.set_node_status("a", NodeStatus::Offline)?;
            s.append_audit(&audit_entry("y"))?;
            s.get_node("missing").map(|_| ())
        })
        .unwrap_err();
    assert!(matches!(e, Error::NotFound { .. }));
    assert_eq!(s.get_node("a").unwrap().status, NodeStatus::Online);
    assert_eq!(s.list_audit().unwrap().len(), 1);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = s.transaction(|s| -> Result<()> {
            s.set_node_status("a", NodeStatus::Offline)?;
            panic!("boom");
        });
    }));
    assert!(r.is_err());
    assert_eq!(s.get_node("a").unwrap().status, NodeStatus::Online);
    s.append_audit(&audit_entry("z")).unwrap();
    assert_eq!(s.verify_chain().unwrap(), ChainStatus::Valid { entries: 2 });
}

#[test]
fn nested_transaction_is_a_savepoint() {
    let s = mem();
    s.transaction(|s| {
        s.append_audit(&audit_entry("outer"))?;
        let inner = s.transaction(|s| {
            s.append_audit(&audit_entry("inner"))?;
            s.get_node("missing").map(|_| ())
        });
        assert!(inner.is_err());
        Ok(())
    })
    .unwrap();
    let a = s.list_audit().unwrap();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].action, "outer");
    assert_eq!(s.verify_chain().unwrap(), ChainStatus::Valid { entries: 1 });
}

#[test]
fn transition_node_status_is_conditional() {
    let s = mem();
    s.insert_node(&node("a")).unwrap();
    let from = s.get_node("a").unwrap().status;
    assert!(s
        .transition_node_status("a", from, NodeStatus::Online)
        .unwrap());
    assert!(!s
        .transition_node_status("a", from, NodeStatus::Online)
        .unwrap());
    assert!(matches!(
        s.transition_node_status("nope", from, NodeStatus::Online),
        Err(Error::NotFound { .. })
    ));
}

#[test]
fn requeue_task_only_for_running_opted_in_unexpired() {
    let s = mem();
    s.insert_node(&node("n")).unwrap();
    s.insert_task(&task("r", "n", TaskState::Running, Some(100)))
        .unwrap();
    s.insert_task(&task("i", "n", TaskState::Running, None))
        .unwrap();
    s.insert_task(&task("q", "n", TaskState::Queued, Some(100)))
        .unwrap();
    let created = s.get_task("r").unwrap().created_at;
    assert!(matches!(
        s.requeue_task("r", created + 100),
        Err(Error::InvalidState(_))
    ));
    assert!(matches!(
        s.requeue_task("i", created),
        Err(Error::InvalidState(_))
    ));
    assert!(matches!(
        s.requeue_task("q", created),
        Err(Error::InvalidState(_))
    ));
    assert!(matches!(
        s.requeue_task("zz", created),
        Err(Error::NotFound { .. })
    ));
    s.requeue_task("r", created + 99).unwrap();
    let t = s.get_task("r").unwrap();
    assert_eq!((t.state, t.started_at), (TaskState::Queued, None));
}

#[test]
fn transaction_ended_by_sqlite_is_a_hard_error() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("db");
    let s = Store::open(&p).unwrap();
    Connection::open(&p)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER kill BEFORE INSERT ON audit_log WHEN NEW.action='boom'
             BEGIN SELECT RAISE(ROLLBACK,'killed'); END;",
        )
        .unwrap();
    s.append_audit(&audit_entry("before")).unwrap();
    let mut swallowed = false;
    let r = s.transaction(|s| {
        s.append_audit(&audit_entry("outer"))?;
        let inner = s.transaction(|s| s.append_audit(&audit_entry("boom")).map(|_| ()));
        swallowed = inner.is_err();
        // SQLite already ended the transaction: further writes must be refused, not
        // silently autocommitted outside any transaction.
        assert!(s.append_audit(&audit_entry("late")).is_err());
        // a caller that ignores the inner error must still not commit anything
        Ok(())
    });
    assert!(swallowed);
    assert!(r.is_err(), "outer must not report success: {r:?}");
    let actions: Vec<_> = s
        .list_audit()
        .unwrap()
        .into_iter()
        .map(|e| e.action)
        .collect();
    assert_eq!(actions, ["before"]);
    s.append_audit(&audit_entry("after")).unwrap();
    assert_eq!(s.verify_chain().unwrap(), ChainStatus::Valid { entries: 2 });
}

#[test]
fn migrate_exact_v1_preserves_records_and_chain() {
    let (_d, path) = file_db();
    let c = Connection::open(&path).unwrap();
    c.execute_batch(include_str!("fixtures/schema-v1.sql"))
        .unwrap();
    c.pragma_update(None, "user_version", 1).unwrap();
    c.execute_batch("INSERT INTO nodes (id,display_name,os,user,host,fingerprint,status,bound_at)
        VALUES ('win-desktop','name-win-desktop','linux','alice','h','fp-win-desktop','offline',100);
        INSERT INTO pending_nodes (id,name,address,pairing_endpoint,os,user,fingerprint,source,first_seen,expires_at)
        VALUES ('old','n','a','e','o','u','old-fp','mdns',10,200);").unwrap();
    let e = new_entry(1);
    let hash = audit_hash(1, &e, GENESIS_PREV_HASH);
    c.execute(
        "INSERT INTO audit_log VALUES (1,?1,?2,?3,?4,?5,?6,?7,?8)",
        rusqlite::params![
            e.ts,
            e.actor,
            e.action,
            e.target_node,
            e.params_json,
            e.outcome,
            GENESIS_PREV_HASH,
            hash
        ],
    )
    .unwrap();
    drop(c);
    for _ in 0..2 {
        let s = Store::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(s.get_node("win-desktop").unwrap().display_name, "name-win-desktop");
        let p = s.get_pending("old").unwrap();
        assert_eq!(p.fingerprint, "old-fp");
        assert_eq!(p.parent_id, None);
        assert_eq!(s.verify_chain().unwrap(), ChainStatus::Valid { entries: 1 });
        assert_eq!(s.list_audit().unwrap().len(), 1);
    }
}

#[test]
fn pending_children_refresh_coexist_and_validate() {
    let s = mem();
    s.insert_node(&node("win-desktop")).unwrap();
    s.upsert_pending_child("win-desktop/wsl", "win-desktop", "old", "linux", "u", 10, 100)
        .unwrap();
    s.upsert_pending_child("win-desktop/wsl", "win-desktop", "new", "debian", "v", 20, 200)
        .unwrap();
    s.upsert_pending_child("win-desktop/other", "win-desktop", "other", "linux", "u", 20, 200)
        .unwrap();
    let p = s.get_pending("win-desktop/wsl").unwrap();
    assert_eq!(
        (
            p.parent_id.as_deref(),
            p.name.as_str(),
            p.os.as_str(),
            p.user.as_str()
        ),
        (Some("win-desktop"), "new", "debian", "v")
    );
    assert_eq!(
        (
            p.fingerprint.as_str(),
            p.address.as_str(),
            p.first_seen,
            p.expires_at
        ),
        ("child:win-desktop/wsl", "via win-desktop", 10, 200)
    );
    let before = s.list_pending(20).unwrap();
    assert_eq!(before.len(), 2);
    for (id, parent) in [
        ("win-desktop", "win-desktop"),
        ("win-desktop/", "win-desktop"),
        ("/wsl", ""),
        ("win-desktop/a/b", "win-desktop"),
        ("other/wsl", "win-desktop"),
        ("win-desktop/W", "win-desktop"),
        ("missing/x", "missing"),
    ] {
        assert!(
            s.upsert_pending_child(id, parent, "x", "x", "x", 20, 200)
                .is_err(),
            "{id}"
        );
        assert_eq!(s.list_pending(20).unwrap(), before);
    }
    s.set_node_status("win-desktop", NodeStatus::Revoked).unwrap();
    assert!(matches!(
        s.upsert_pending_child("win-desktop/wsl", "win-desktop", "x", "x", "x", 20, 200),
        Err(Error::NotFound { .. })
    ));
    assert_eq!(s.list_pending(20).unwrap(), before);
}
