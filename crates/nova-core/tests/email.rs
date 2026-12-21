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

#[derive(Clone)]
struct FakeTransport;
impl nova_core::daemon::email_ops::MailTransport for FakeTransport {
    async fn list_folders(&self) -> Result<Vec<String>, nova_core::daemon::email_ops::MailError> { Ok(vec!["INBOX".into()]) }
    async fn search(&self, _: &str, _: &nova_core::daemon::email_ops::MailSearchQuery, _: usize) -> Result<Vec<nova_core::daemon::email_ops::MailSummary>, nova_core::daemon::email_ops::MailError> { Ok(vec![]) }
    async fn fetch(&self, _: &str, uid: u32) -> Result<nova_core::daemon::email_ops::RawMail, nova_core::daemon::email_ops::MailError> {
        Ok(nova_core::daemon::email_ops::RawMail { summary: nova_core::daemon::email_ops::MailSummary { uid, from:"author@example.com".into(), to:vec!["a@example.com".into(), "other@example.com".into()], subject:"Original".into(), date:None, unseen:false, snippet:String::new() }, cc:vec!["copy@example.com".into()], message_id:Some("<original@example.com>".into()), references:None, text:None, html:None })
    }
    async fn send(&self, _: Vec<u8>) -> Result<(), nova_core::daemon::email_ops::MailError> { panic!("a request must not send") }
}
struct FakeFactory;
impl nova_core::daemon::email_ops::MailFactory for FakeFactory {
    type Transport = FakeTransport;
    fn transport(&self, _: &EmailStore<'_>, _: &EmailAccount) -> Result<FakeTransport, nova_core::daemon::email_ops::MailError> { Ok(FakeTransport) }
    async fn test_connection(&self, _: &EmailStore<'_>, _: &EmailAccount) -> Result<(), nova_core::daemon::email_ops::MailError> { Ok(()) }
}

#[tokio::test]
async fn email_requests_require_confirmation_and_mcp_cannot_manage_accounts() {
    use nova_core::daemon::email_ops;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).unwrap();
    let mut account = input(); account.account.can_send = true;
    EmailStore::new(&store, dir.path()).create(&account).unwrap();
    for action in ["accounts_create", "accounts_update", "accounts_delete", "accounts_test"] {
        let response = email_ops::request(&store, dir.path(), &FakeFactory, &json!({"id":7,"action":action,"account_id":"one"}), "mcp", 100).await;
        assert_eq!(response["ok"], false); assert_eq!(response["error"]["code"], "forbidden");
    }
    assert_eq!(EmailStore::new(&store, dir.path()).list().unwrap(), vec![account.account.clone()]);
    let body = "A complete message\nwith a second line";
    let response = email_ops::request(&store, dir.path(), &FakeFactory, &json!({"id":1,"action":"send_request","account_id":"one","to":["to@example.com"],"cc":["cc@example.com"],"subject":"Hello","body":body}), "mcp", 100).await;
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(response["message"], "Pendiente de tu confirmación en la app");
    let item = store.get_attention(response["attention_id"].as_i64().unwrap()).unwrap();
    assert_eq!(item.session, format!("nova.email.confirm:{}", response["outbox_id"].as_str().unwrap()));
    assert_eq!(item.title, "Nova quiere enviar un correo desde a@example.com");
    assert_eq!(item.detail.as_deref(), Some("De: a@example.com\nPara: to@example.com\nCc: cc@example.com\nAsunto: Hello\n\nA complete message\nwith a second line"));
    assert_eq!(item.options.unwrap(), ["Enviar", "Descartar"]);
    let db = rusqlite::Connection::open(path).unwrap();
    let row: (String, String, String, String) = db.query_row("SELECT to_json,cc_json,body,status FROM email_outbox WHERE id=?1", [response["outbox_id"].as_str().unwrap()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(row, ("[\"to@example.com\"]".into(), "[\"cc@example.com\"]".into(), body.into(), "pending".into()));
    let audit = store.list_audit().unwrap();
    assert!(!format!("{audit:?}").contains(body));
    assert!(!format!("{audit:?}").contains("private-password"));
}

#[tokio::test]
async fn reply_confirmation_uses_prepared_recipients() {
    use nova_core::daemon::email_ops;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    EmailStore::new(&store, dir.path()).create(&input()).unwrap();
    let response = email_ops::request(&store, dir.path(), &FakeFactory, &json!({"action":"reply_request","account_id":"one","folder":"INBOX","uid":42,"reply_all":true,"body":"Full reply"}), "mcp", 123).await;
    assert_eq!(response["ok"], true, "{response}");
    let item = store.get_attention(response["attention_id"].as_i64().unwrap()).unwrap();
    assert_eq!(item.title, "Nova quiere responder un correo desde a@example.com");
    assert_eq!(item.detail.as_deref(), Some("De: a@example.com\nPara: author@example.com, other@example.com\nCc: copy@example.com\nAsunto: Re: Original\n\nFull reply"));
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
