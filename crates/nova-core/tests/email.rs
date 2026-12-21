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

#[cfg(unix)]
#[tokio::test]
async fn operator_socket_hides_email_and_rejects_untrusted_requests() {
    use nova_core::daemon::{email_ops, init, serve::{self, Config}};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let mut account = input(); account.account.can_send = true;
    EmailStore::new(&store, &dir).create(&account).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let pending = email_ops::request(&store, &dir, &FakeFactory, &json!({"action":"send_request","account_id":"one","to":["to@example.com"],"subject":"private subject","body":"private message"}), "mcp", now).await;
    let id = pending["attention_id"].as_i64().unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    async fn request(dir: &std::path::Path, value: Value) -> Value {
        let mut socket = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
        socket.write_all(format!("{value}\n").as_bytes()).await.unwrap();
        let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap(); serde_json::from_str(&line).unwrap()
    }
    for actor in ["operator", "mcp", "control", "other"] {
        for action in ["accounts_list", "search", "read", "send_request", "reply_request", "accounts_create", "accounts_update", "accounts_delete", "accounts_test"] {
            for token in [None, Some("wrong")] {
                let mut v = json!({"id":7,"op":"email","actor":actor,"action":action});
                if let Some(token) = token { v["brain_token"] = json!(token); }
                assert_eq!(request(&dir, v).await, json!({"id":7,"ok":false,"error":{"code":"forbidden","message":"El correo solo está disponible para Nova"}}));
            }
        }
    }
    for all in [false, true] {
        let response = request(&dir, json!({"id":1,"op":"attention","action":"list","all":all})).await;
        assert_eq!(response["items"], json!([])); assert_eq!(response["counts"]["attention"], 0);
    }
    for action in ["resolve", "dismiss"] {
        let response = request(&dir, json!({"id":1,"op":"attention","action":action,"attention_id":id})).await;
        assert_eq!(response["error"]["code"], "forbidden");
    }
    assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    server.shutdown().await;
}

#[tokio::test]
async fn operator_email_token_gate_and_fake_transport() {
    use nova_core::daemon::email_ops;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let mut account = input(); account.account.can_send = true;
    EmailStore::new(&store, dir.path()).create(&account).unwrap();
    let before = store.list_audit().unwrap().len();
    for actor in ["operator", "mcp", "control", "other"] {
        for action in ["accounts_list", "search", "read", "send_request", "reply_request", "accounts_create", "accounts_update", "accounts_delete", "accounts_test"] {
            for token in [None, Some("wrong")] {
                let mut v = json!({"id":7,"actor":actor,"action":action,"account_id":"one"});
                if let Some(token) = token { v["brain_token"] = json!(token); }
                assert_eq!(email_ops::operator_request(&store, dir.path(), &FakeFactory, &v, "correct", 100).await, json!({"id":7,"ok":false,"error":{"code":"forbidden","message":"El correo solo está disponible para Nova"}}));
            }
        }
        for action in ["accounts_create", "accounts_update", "accounts_delete", "accounts_test"] {
            let v = json!({"id":7,"actor":actor,"action":action,"brain_token":"correct","account_id":"one"});
            assert_eq!(email_ops::operator_request(&store, dir.path(), &FakeFactory, &v, "correct", 100).await["error"]["code"], "forbidden");
        }
    }
    assert_eq!(store.list_audit().unwrap().len(), before);
    assert_eq!(EmailStore::new(&store, dir.path()).list().unwrap(), vec![account.account]);
    let v = json!({"id":7,"actor":"operator","action":"search","brain_token":"correct","account_id":"one","folder":"INBOX"});
    assert_eq!(email_ops::operator_request(&store, dir.path(), &FakeFactory, &v, "correct", 100).await, json!({"id":7,"ok":true,"messages":[]}));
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

#[derive(Clone, Default)]
struct RecordingTransport {
    sent: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
    failure: Option<nova_core::daemon::email_ops::MailError>,
}
impl nova_core::daemon::email_ops::MailTransport for RecordingTransport {
    async fn list_folders(&self) -> Result<Vec<String>, nova_core::daemon::email_ops::MailError> { Ok(vec![]) }
    async fn search(&self, _: &str, _: &nova_core::daemon::email_ops::MailSearchQuery, _: usize) -> Result<Vec<nova_core::daemon::email_ops::MailSummary>, nova_core::daemon::email_ops::MailError> { Ok(vec![]) }
    async fn fetch(&self, folder: &str, uid: u32) -> Result<nova_core::daemon::email_ops::RawMail, nova_core::daemon::email_ops::MailError> {
        nova_core::daemon::email_ops::MailTransport::fetch(&FakeTransport, folder, uid).await
    }
    async fn send(&self, raw: Vec<u8>) -> Result<(), nova_core::daemon::email_ops::MailError> {
        self.sent.lock().unwrap().push(raw);
        match &self.failure { Some(error) => Err(error.clone()), None => Ok(()) }
    }
}
impl nova_core::daemon::email_ops::MailFactory for RecordingTransport {
    type Transport = Self;
    fn transport(&self, _: &EmailStore<'_>, _: &EmailAccount) -> Result<Self, nova_core::daemon::email_ops::MailError> { Ok(self.clone()) }
    async fn test_connection(&self, _: &EmailStore<'_>, _: &EmailAccount) -> Result<(), nova_core::daemon::email_ops::MailError> { Ok(()) }
}

#[tokio::test]
async fn confirmation_sends_frozen_reply_once_and_rejects_bad_answers() {
    use nova_core::daemon::email_ops;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).unwrap();
    EmailStore::new(&store, dir.path()).create(&input()).unwrap();
    let factory = RecordingTransport::default();
    let response = email_ops::request(&store, dir.path(), &factory, &json!({"action":"reply_request","account_id":"one","folder":"INBOX","uid":42,"reply_all":true,"body":"Full reply"}), "mcp", 100).await;
    let id = response["attention_id"].as_i64().unwrap();
    assert!(email_ops::answer_confirmation(&store,dir.path(),&factory,id,"maybe","control:app",101).await.unwrap_err().to_string().contains("Responde Enviar o Descartar"));
    assert!(factory.sent.lock().unwrap().is_empty());
    email_ops::answer_confirmation(&store,dir.path(),&factory,id,"Enviar","control:app",101).await.unwrap();
    let sent = factory.sent.lock().unwrap();
    assert_eq!(sent.len(),1);
    let raw = String::from_utf8_lossy(&sent[0]);
    assert!(raw.contains("To: author@example.com, other@example.com\r\n"), "{raw}");
    assert!(raw.contains("Cc: copy@example.com\r\n"), "{raw}");
    assert!(raw.contains("In-Reply-To: <original@example.com>\r\n"), "{raw}");
    assert!(raw.contains("Subject: Re: Original\r\n"), "{raw}");
    assert!(raw.ends_with("Full reply"));
    drop(sent);
    assert!(email_ops::answer_confirmation(&store,dir.path(),&factory,id,"Enviar","control:app",102).await.unwrap_err().to_string().contains("Este envío ya no está pendiente"));
    assert_eq!(factory.sent.lock().unwrap().len(),1);
    let db = rusqlite::Connection::open(path).unwrap();
    let row: (String, Option<String>, i64) = db.query_row("SELECT status,result,decided_at FROM email_outbox",[],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(row,("sent".into(),None,101));
    assert!(store.get_attention(id).unwrap().resolved_at.is_some());
    assert!(!format!("{:?}",store.list_audit().unwrap()).contains("Full reply"));
}

#[tokio::test]
async fn reject_failure_timeout_and_expiry_have_distinct_outcomes() {
    use nova_core::daemon::email_ops::{self, MailError};
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).unwrap();
    let mut account = input(); account.account.can_send = true;
    EmailStore::new(&store, dir.path()).create(&account).unwrap();
    let factory = RecordingTransport::default();
    let db = rusqlite::Connection::open(path).unwrap();
    for (answer, failure, expected, message) in [("Descartar",None,"rejected",None), ("send",Some(MailError::Auth),"failed",Some("Usuario o contraseña incorrectos")), ("yes",Some(MailError::Timeout),"unknown",Some("El servidor tardó demasiado"))] {
        let fake = RecordingTransport { sent:factory.sent.clone(), failure };
        let response = email_ops::request(&store, dir.path(), &fake, &json!({"action":"send_request","account_id":"one","to":["to@example.com"],"subject":"Hello","body":"secret body"}), "mcp", 100).await;
        let id = response["attention_id"].as_i64().unwrap();
        let before = factory.sent.lock().unwrap().len();
        email_ops::answer_confirmation(&store,dir.path(),&fake,id,answer,"control:app",101).await.unwrap();
        assert_eq!(factory.sent.lock().unwrap().len(),before + usize::from(answer != "Descartar"));
        let row: (String,Option<String>) = db.query_row("SELECT status,result FROM email_outbox WHERE id=?1",[response["outbox_id"].as_str().unwrap()],|r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(row,(expected.into(),message.map(str::to_owned)));
        assert!(store.get_attention(id).unwrap().resolved_at.is_some());
    }
    let response = email_ops::request(&store, dir.path(), &factory, &json!({"action":"send_request","account_id":"one","to":["to@example.com"],"subject":"Hello","body":"secret body"}), "mcp", 100).await;
    let id = response["attention_id"].as_i64().unwrap();
    assert!(email_ops::expire_confirmations(&store,86499).unwrap().is_empty());
    assert_eq!(email_ops::expire_confirmations(&store,86500).unwrap(),vec![id]);
    let status: String = db.query_row("SELECT status FROM email_outbox WHERE id=?1",[response["outbox_id"].as_str().unwrap()],|r| r.get(0)).unwrap();
    assert_eq!(status,"expired");
    assert_eq!(store.get_attention(id).unwrap().resolution.as_deref(),Some("expired"));
    assert!(email_ops::answer_confirmation(&store,dir.path(),&factory,id,"yes","control:app",86501).await.is_err());
    assert!(!format!("{:?}",store.list_audit().unwrap()).contains("secret body"));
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
