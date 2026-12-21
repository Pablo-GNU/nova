#![cfg(unix)]

use nova_core::storage::{EmailAccount, EmailInput, EmailStore, Store};

fn input() -> EmailInput {
    EmailInput { account: EmailAccount {
        id: "one".into(), name: "Principal".into(), address: "a@example.com".into(),
        imap_host: "imap.example.com".into(), imap_port: 993, imap_tls: "tls".into(),
        smtp_host: "smtp.example.com".into(), smtp_port: 587, smtp_tls: "starttls".into(),
        username: "a".into(), can_read: true, can_send: false, can_reply: true,
        created_at: 1, updated_at: 1,
    }, password: Some("private-password".into()) }
}

#[test]
fn crud_keeps_password_private_and_preserves_it_on_update() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).unwrap();
    let email = EmailStore::new(&store, dir.path());
    let mut value = input();
    assert_eq!(email.create(&value).unwrap(), value.account);
    assert_eq!(email.get("one").unwrap(), value.account);
    assert_eq!(email.list().unwrap(), vec![value.account.clone()]);
    assert!(!serde_json::to_string(&email.list().unwrap()).unwrap().contains("password"));
    let db = rusqlite::Connection::open(path).unwrap();
    let sealed: String = db.query_row("SELECT password_sealed FROM email_accounts WHERE id='one'", [], |r| r.get(0)).unwrap();
    assert_ne!(sealed, "private-password");
    value.account.name = "Modificado".into(); value.account.updated_at = 2; value.password = None;
    assert_eq!(email.update(&value).unwrap(), value.account);
    let retained: String = db.query_row("SELECT password_sealed FROM email_accounts WHERE id='one'", [], |r| r.get(0)).unwrap();
    assert_eq!(sealed, retained);
    email.delete("one").unwrap();
    assert!(email.get("one").is_err());
    assert!(email.list().unwrap().is_empty());
}

#[test]
fn validation_rejects_bad_fields_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let email = EmailStore::new(&store, dir.path());
    let good = input();
    email.create(&good).unwrap();
    let mut bad = good.clone(); bad.account.imap_host = "  ".into();
    assert!(email.update(&bad).unwrap_err().contains("servidor"));
    let mut bad = good.clone(); bad.account.smtp_host.clear();
    assert!(email.update(&bad).unwrap_err().contains("servidor"));
    for port in [0, 65536] {
        let mut bad = good.clone(); bad.account.imap_port = port;
        assert!(email.update(&bad).unwrap_err().contains("puerto"));
        let mut bad = good.clone(); bad.account.smtp_port = port;
        assert!(email.update(&bad).unwrap_err().contains("puerto"));
    }
    let mut bad = good.clone(); bad.account.address = "invalid".into();
    assert!(email.update(&bad).unwrap_err().contains("correo"));
    assert_eq!(email.get("one").unwrap(), good.account);
    assert_eq!(email.list().unwrap().len(), 1);
}
