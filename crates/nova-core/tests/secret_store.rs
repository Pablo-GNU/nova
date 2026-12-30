use base64::{engine::general_purpose::STANDARD, Engine};
use nova_core::secret_store::{valid_name, Destination, SecretStore};
use nova_core::storage::{Store, SCHEMA_VERSION};

fn destination(s: &str) -> Destination { Destination::parse(s).unwrap() }
fn safe(error: String, value: &str) { assert!(!error.contains(value), "error leaked value"); }

#[test]
fn names_and_destinations() {
    assert!(valid_name("A")); assert!(valid_name(&format!("A{}", "_".repeat(63))));
    for n in ["", "a", "_A", "A-", &format!("A{}", "_".repeat(64))] { assert!(!valid_name(n)); }
    for (input, expected) in [("HTTPS://Example.COM/", "https://example.com:443"), ("http://127.0.0.2", "http://127.0.0.2:80"), ("https://[0:0::1]:443", "https://[::1]:443"), ("http://[::1]", "http://[::1]:80"), ("https://example.com:65535", "https://example.com:65535"), ("http://localhost:1234", "http://localhost:1234")] {
        assert_eq!(destination(input).to_string(), expected);
        assert_eq!(serde_json::from_str::<Destination>(&format!("\"{input}\"")).unwrap().to_string(), expected);
    }
    assert_ne!(destination("http://localhost"), destination("http://127.0.0.1"));
    assert_eq!(Destination::of_url("https://EXAMPLE.com/a?q=x").unwrap().to_string(), "https://example.com:443");
    for s in ["http://192.168.1.1", "http://[::2]", "https://x/path", "https://user@x", "https://x.", "https://x:0", "https://x:", "https://x:65536", "https://127.1", "https://0x7f.1", "https://2130706433", "https://127.00.0.1", "https://é.com", "https://x\\y", "https://x/?x", "https://*.x"] { assert!(Destination::parse(s).is_err(), "{s}"); }
    for s in ["https://user@x/path", "http://192.168.1.1/path", "http://[::2]/path"] { assert!(Destination::of_url(s).is_err(), "{s}"); }
}

#[test]
fn vault_roundtrip_and_limits() {
    let dir = tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=SecretStore::new(&db,dir.path()); let actor="control:test";
    for v in ["", "bad\0value", "bad\rvalue", "bad\nvalue", &"x".repeat(16385)] { assert!(s.create("BAD",v,vec![],actor,1).is_err()); }
    let d=destination("https://example.com");
    let info=s.create("TOKEN", "private-value-384", vec![d.clone(),d.clone()],actor,10).unwrap();
    assert_eq!(info.destinations,vec![d.clone()]); assert_eq!(s.list().unwrap().len(),1);
    let (_, value)=s.open("TOKEN").unwrap(); assert_eq!(value.expose(),"private-value-384"); assert!(!format!("{value:?}").contains(value.expose()));
    assert!(s.create("TOKEN","different",vec![],actor,11).is_err());
    assert_eq!(s.open("TOKEN").unwrap().1.expose(),"private-value-384"); assert_eq!(s.get("TOKEN").unwrap().destinations,vec![d]);
    let updated=s.update("TOKEN",Some("new-value"),None,actor,12).unwrap(); assert_eq!(updated.id,info.id); assert_eq!(updated.created_at,10);
    s.update("TOKEN",None,Some(vec![]),actor,13).unwrap(); assert_eq!(s.open("TOKEN").unwrap().1.expose(),"new-value");
    s.mark_used("TOKEN",100).unwrap(); s.mark_used("TOKEN",159).unwrap(); assert_eq!(s.get("TOKEN").unwrap().last_used_at,Some(100));
    s.mark_used("TOKEN",160).unwrap(); assert_eq!(s.get("TOKEN").unwrap().last_used_at,Some(160)); assert_eq!(s.get("TOKEN").unwrap().updated_at,13); assert!(s.mark_used("MISSING",160).is_err());
    s.delete("TOKEN",actor,14).unwrap(); assert!(s.get("TOKEN").is_err()); assert!(s.open("TOKEN").is_err()); assert!(s.update("TOKEN",None,None,actor,1).is_err()); assert!(s.delete("TOKEN",actor,1).is_err());
    let audit=db.list_audit().unwrap(); assert_eq!(audit.len(),4);
    for (entry,action,ts,expected) in [(&audit[0],"secret.create",10,serde_json::json!({"name":"TOKEN","destinations":["https://example.com:443"]})), (&audit[1],"secret.update",12,serde_json::json!({"name":"TOKEN","destinations":["https://example.com:443"],"value_changed":true})), (&audit[2],"secret.update",13,serde_json::json!({"name":"TOKEN","destinations":[],"value_changed":false})), (&audit[3],"secret.delete",14,serde_json::json!({"name":"TOKEN","destinations":[]}))] {
        assert_eq!(entry.action,action); assert_eq!(entry.actor,actor); assert_eq!(entry.ts,ts); assert_eq!(serde_json::from_str::<serde_json::Value>(&entry.params_json).unwrap(),expected);
        assert!(!format!("{entry:?}").contains("private-value-384")); assert!(!format!("{entry:?}").contains("new-value"));
    }
    for (name,value) in [("ONE","x".to_string()),("MAX","x".repeat(16384)),("UTF","é".repeat(8192))] { s.create(name,&value,vec![],actor,1).unwrap(); }
    let many:Vec<_>=(0..17).map(|i|destination(&format!("https://h{i}.example"))).collect();
    assert_eq!(s.create("SIXTEEN","x",many[..16].to_vec(),actor,1).unwrap().destinations.len(),16);
    let mut duplicates=many[..16].to_vec(); duplicates.push(many[0].clone()); assert_eq!(s.create("DUPDEST","x",duplicates,actor,1).unwrap().destinations.len(),16);
    assert!(s.create("SEVENTEEN","x",many.clone(),actor,1).is_err()); assert!(s.get("SEVENTEEN").is_err()); assert!(s.update("SIXTEEN",None,Some(many),actor,2).is_err()); assert_eq!(s.get("SIXTEEN").unwrap().destinations.len(),16);
}

#[test]
fn future_last_use_is_reset_to_now() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path());
    vault.create("TOKEN","value",vec![],"test",1).unwrap(); vault.mark_used("TOKEN",200).unwrap(); vault.mark_used("TOKEN",100).unwrap();
    assert_eq!(vault.get("TOKEN").unwrap().last_used_at,Some(100)); vault.mark_used("TOKEN",159).unwrap(); assert_eq!(vault.get("TOKEN").unwrap().last_used_at,Some(100)); vault.mark_used("TOKEN",160).unwrap(); assert_eq!(vault.get("TOKEN").unwrap().last_used_at,Some(160));
}

#[test]
fn disk_integrity_key_loss_and_audit_rollback() {
    let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("vault.db");
    let db=Store::open(&path).unwrap(); let conn=rusqlite::Connection::open(&path).unwrap();
    assert_eq!(conn.pragma_update_and_check(None,"journal_mode","WAL",|r|r.get::<_,String>(0)).unwrap().to_lowercase(),"wal");
    let s=SecretStore::new(&db,dir.path()); let secret="a-unique-value-never-in-the-database-918273"; let actor="control:test";
    s.create("FIRST",secret,vec![],actor,1).unwrap(); s.create("SECOND","other",vec![],actor,1).unwrap();
    let invalid="recognisable-invalid\nvalue"; safe(s.create("BAD",invalid,vec![],actor,2).unwrap_err(),invalid);
    let long=format!("recognisable-long-{}", "z".repeat(16385)); safe(s.create("BAD",&long,vec![],actor,2).unwrap_err(),&long);
    safe(s.create("FIRST",secret,vec![],actor,2).unwrap_err(),secret);
    for suffix in ["", "-wal"] { let p=format!("{}{suffix}",path.display()); let bytes=std::fs::read(&p).expect("database and WAL must exist"); assert!(!bytes.windows(secret.len()).any(|x|x==secret.as_bytes())); }
    assert!(!format!("{:?}",db.list_audit().unwrap()).contains(secret));
    let sealed:String=conn.query_row("SELECT sealed FROM secrets WHERE name='FIRST'",[],|r|r.get(0)).unwrap();
    conn.execute("UPDATE secrets SET sealed=?1 WHERE name='SECOND'",[&sealed]).unwrap(); safe(s.open("SECOND").unwrap_err(),secret);
    let mut bytes=STANDARD.decode(&sealed).unwrap(); let last=bytes.len()-1; bytes[last]^=1;
    conn.execute("UPDATE secrets SET sealed=?1 WHERE name='SECOND'",[STANDARD.encode(bytes)]).unwrap(); safe(s.open("SECOND").unwrap_err(),secret);
    conn.execute_batch("CREATE TRIGGER reject_secret_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'no'); END;").unwrap();
    safe(s.create("ROLLBACK",secret,vec![],actor,2).unwrap_err(),secret); assert!(s.get("ROLLBACK").is_err());
    safe(s.update("FIRST",Some(secret),None,actor,2).unwrap_err(),secret); assert_eq!(s.get("FIRST").unwrap().updated_at,1); assert_eq!(s.open("FIRST").unwrap().1.expose(),secret);
    safe(s.delete("FIRST",actor,2).unwrap_err(),secret); assert!(s.get("FIRST").is_ok());
    std::fs::remove_file(dir.path().join("secrets.key")).unwrap(); safe(s.open("FIRST").unwrap_err(),secret); assert!(!dir.path().join("secrets.key").exists());
}

#[test]
fn proposal_schema_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault.db");
    drop(Store::open(&path).unwrap());
    let conn = rusqlite::Connection::open(&path).unwrap();
    let columns = conn.prepare("PRAGMA table_info(pending_secret_proposals)").unwrap()
        .query_map([], |r| r.get::<_, String>(1)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(columns, ["attention_id", "payload_json", "expires_at"]);
    drop(conn);
    assert_eq!(Store::open(&path).unwrap().schema_version().unwrap(), SCHEMA_VERSION);
}

#[test]
fn migrate_previous_version_preserves_data() {
    let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("vault.db");
    { let _db=Store::open(&path).unwrap(); }
    let conn=rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("DROP TABLE pending_skill_proposals; DROP TABLE repeated_requests; ALTER TABLE scheduled_tasks DROP COLUMN voice_targets_json; DROP TABLE voice_groups; ALTER TABLE attention DROP COLUMN question_json; \
        DROP TRIGGER pwa_session_revoke; DROP TABLE pwa_sessions; \
        DROP TRIGGER push_subscription_revoke; DROP TABLE push_subscriptions; \
        DROP TABLE pending_actions; DROP TABLE pending_secret_proposals; DROP TABLE secrets; \
        DROP TRIGGER trust_confirmation_revoke; DROP TABLE trust_confirmations; \
        PRAGMA user_version=16; INSERT INTO settings(key,value) VALUES('preserved','yes');")
        .unwrap();
    drop(conn);
    let db=Store::open(&path).unwrap(); let s=SecretStore::new(&db,dir.path());
    assert_eq!(db.schema_version().unwrap(),SCHEMA_VERSION); assert!(s.list().unwrap().is_empty());
    let conn=rusqlite::Connection::open(&path).unwrap();
    assert_eq!(conn.query_row("SELECT value FROM settings WHERE key='preserved'",[],|r|r.get::<_,String>(0)).unwrap(),"yes");
    assert_eq!(conn.query_row("SELECT count(*) FROM pragma_table_info('attention') WHERE name='question_json'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
}
