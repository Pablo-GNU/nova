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
    let visible = nova_core::storage::Attention { id: 0, node: "n".into(), session: "s".into(), kind: "needs_you".into(), title: "normal".into(), cwd: "/".into(), detail: Some("ordinary detail".into()), question_id: None, options: None, since: 1, created_at: 1, updated_at: 1, resolved_at: None, resolution: None };
    let (visible, _) = store.upsert_attention(&visible).unwrap();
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
        assert_eq!(response["items"], json!([visible]));
        assert_eq!(response["counts"], json!({"needs_you":1,"failed":0,"finished":0,"notice":0,"attention":1}));
    }
    for action in ["resolve", "dismiss"] {
        let response = request(&dir, json!({"id":1,"op":"attention","action":action,"attention_id":id})).await;
        assert_eq!(response["error"]["code"], "forbidden");
    }
    assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn real_operator_accepts_brain_token_and_rotates_on_restart() {
    use nova_core::{brain::BrainEnv, daemon::{init, serve::{self, Config}}};
    use serde_json::{json, Value};
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    const CHILD: &str = "NOVA_EMAIL_SOCKET_TEST_CHILD";
    let Some(base) = std::env::var_os(CHILD) else {
        let tmp = tempfile::tempdir().unwrap();
        let executable = tmp.path().join("email-test");
        fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        fs::write(tmp.path().join("nova"), "test executable placeholder").unwrap();
        let out = std::process::Command::new(executable).args(["--exact", "real_operator_accepts_brain_token_and_rotates_on_restart", "--nocapture"]).env(CHILD, tmp.path()).output().unwrap();
        assert!(out.status.success(), "stdout: {}\nstderr: {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return;
    };
    let dir = std::path::PathBuf::from(base).join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let account = input(); EmailStore::new(&store, &dir).create(&account).unwrap();
    let env = BrainEnv::new(&dir);
    fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
    fs::write(env.launcher(), "#!/bin/sh\nwhile IFS= read -r line; do :; done\n").unwrap();
    fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
    let runtime = env.root.join(".gentle-shell/runtime/engram-test");
    fs::create_dir_all(&runtime).unwrap(); fs::write(runtime.join("engram"), "").unwrap();
    let config = env.root.join(".gentle-shell/agent/mcp.json");
    async fn token(path: &std::path::Path, previous: Option<&str>) -> String {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(bytes) = std::fs::read(path) {
                    let value: Value = serde_json::from_slice(&bytes).unwrap();
                    if let Some(token) = value["mcpServers"]["nova"]["env"]["NOVA_BRAIN_TOKEN"].as_str().filter(|v| Some(*v) != previous) { return token.to_owned(); }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("brain config was not refreshed")
    }
    async fn request(dir: &std::path::Path, value: Value) -> Value {
        let mut socket = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
        socket.write_all(format!("{value}\n").as_bytes()).await.unwrap();
        let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap(); serde_json::from_str(&line).unwrap()
    }
    let start = || serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() });
    let server = start().await.unwrap();
    let first = token(&config, None).await;
    assert_eq!(first.len(), 64); assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(fs::metadata(&config).unwrap().permissions().mode() & 0o777, 0o600);
    let forbidden = json!({"id":7,"ok":false,"error":{"code":"forbidden","message":"El correo solo está disponible para Nova"}});
    for value in [json!({"id":7,"op":"email","action":"accounts_list"}), json!({"id":7,"op":"email","action":"accounts_list","brain_token":"wrong"}), json!({"id":7,"op":"email","action":"accounts_create","brain_token":first})] {
        assert_eq!(request(&dir, value).await, forbidden);
    }
    let accepted = request(&dir, json!({"id":7,"op":"email","action":"accounts_list","brain_token":first})).await;
    assert_eq!(accepted, json!({"id":7,"ok":true,"accounts":[account.account]}));
    assert_eq!(EmailStore::new(&store, &dir).list().unwrap(), vec![account.account.clone()]);
    server.shutdown().await;
    let server = start().await.unwrap();
    let second = token(&config, Some(&first)).await;
    assert_ne!(first, second);
    assert_eq!(request(&dir, json!({"id":7,"op":"email","action":"accounts_list","brain_token":first})).await, forbidden);
    assert_eq!(request(&dir, json!({"id":7,"op":"email","action":"accounts_list","brain_token":second})).await, json!({"id":7,"ok":true,"accounts":[account.account]}));
    server.shutdown().await;
}

#[tokio::test]
async fn search_limit_and_unicode_window_note() {
    use nova_core::daemon::email_ops;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    EmailStore::new(&store, dir.path()).create(&input()).unwrap();
    let before = store.list_audit().unwrap().len();
    for (limit, message) in [(json!(51), "Como máximo 50 resultados."), (json!(101), "Como máximo 50 resultados."), (json!(0), "Límite inválido"), (json!("50"), "Límite inválido"), (json!(-1), "Límite inválido")] {
        let response = email_ops::request(&store, dir.path(), &FakeFactory, &json!({"id":7,"action":"search","account_id":"one","folder":"INBOX","limit":limit}), "control:test", 100).await;
        assert_eq!(response, json!({"id":7,"ok":false,"error":{"code":"invalid","message":message}}));
        assert_eq!(store.list_audit().unwrap().len(), before);
        assert_eq!(EmailStore::new(&store, dir.path()).get("one").unwrap(), input().account);
    }
    let note = "Solo se han revisado los 50 correos más recientes de la carpeta.";
    for (field, value) in [("subject", "reunión"), ("from", "josé@example.com")] {
        let mut query = json!({"id":7,"action":"search","account_id":"one","folder":"INBOX","limit":50});
        query[field] = json!(value);
        assert_eq!(email_ops::request(&store, dir.path(), &FakeFactory, &query, "control:test", 100).await, json!({"id":7,"ok":true,"messages":[],"note":note}));
    }
    let response = email_ops::request(&store, dir.path(), &FakeFactory, &json!({"id":7,"action":"search","account_id":"one","folder":"INBOX","subject":"meeting","limit":50}), "control:test", 100).await;
    assert_eq!(response, json!({"id":7,"ok":true,"messages":[]}));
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

#[tokio::test]
async fn delivery_results_create_attention_only_for_failures() {
    use nova_core::daemon::email_ops::{self, MailError};
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).unwrap();
    let mut account = input(); account.account.can_send = true;
    EmailStore::new(&store, dir.path()).create(&account).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    for (failure, status, title) in [
        (Some(MailError::Auth), "failed", Some("No se pudo enviar el correo")),
        (Some(MailError::Unknown), "unknown", Some("No se sabe si el correo se envió")),
        (Some(MailError::Timeout), "unknown", Some("No se sabe si el correo se envió")),
        (None, "sent", None),
    ] {
        let error = failure.as_ref().map(MailError::user_message);
        let fake = RecordingTransport { failure, ..Default::default() };
        let response = email_ops::request(&store, dir.path(), &fake, &json!({"action":"send_request","account_id":"one","to":["to@example.com"],"cc":["cc@example.com"],"subject":"Hello","body":"secret"}), "mcp", 100).await;
        let outbox = response["outbox_id"].as_str().unwrap();
        email_ops::answer_confirmation(&store, dir.path(), &fake, response["attention_id"].as_i64().unwrap(), "Enviar", "control:app", 101).await.unwrap();
        let row: (String, Option<String>) = db.query_row("SELECT status,result FROM email_outbox WHERE id=?1", [outbox], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(row, (status.into(), error.clone()));
        let marker = format!("nova.email.result:{outbox}");
        let items: Vec<_> = store.list_attention(false).unwrap().into_iter().filter(|item| item.session == marker).collect();
        if let Some(title) = title {
            assert_eq!(items.len(), 1);
            let item = &items[0];
            assert_eq!(item.title, title);
            assert!(item.options.is_none());
            let detail = item.detail.as_deref().unwrap();
            for part in ["Hello", "to@example.com", "cc@example.com", error.as_deref().unwrap()] { assert!(detail.contains(part), "{detail}"); }
            assert_eq!(detail.contains("Revisa la carpeta Enviados antes de volver a intentarlo."), status == "unknown");
            assert!(!detail.contains("secret"));
        } else { assert!(items.is_empty()); }
    }
}

#[tokio::test]
async fn changing_destination_requires_new_password() {
    use nova_core::daemon::email_ops;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let email = EmailStore::new(&store, dir.path());
    let account = input();
    email.create(&account).unwrap();
    for (field, value) in [("imap_host",json!("other.example.com")), ("imap_port",json!(994)), ("smtp_host",json!("other.example.com")), ("smtp_port",json!(465)), ("username",json!("other")), ("address",json!("other@example.com"))] {
        let before = store.list_audit().unwrap().len();
        let previous = email.get("one").unwrap();
        for password in [None, Some(json!(null)), Some(json!(""))] {
            let mut request = json!({"id":7,"action":"accounts_update","account_id":"one"});
            request[field] = value.clone();
            if let Some(password) = password { request["password"] = password; }
            let result = email_ops::request(&store, dir.path(), &FakeFactory, &request, "control:test", 2).await;
            assert_eq!(result, json!({"id":7,"ok":false,"error":{"code":"invalid","message":"Si cambias el servidor o el usuario, vuelve a escribir la contraseña."}}));
            assert_eq!(email.get("one").unwrap(), previous);
            assert_eq!(store.list_audit().unwrap().len(), before);
        }
        let mut request = json!({"id":8,"action":"accounts_update","account_id":"one","password":"replacement"});
        request[field] = value;
        let result = email_ops::request(&store, dir.path(), &FakeFactory, &request, "control:test", 2).await;
        assert_eq!(result["ok"], true, "{result}");
    }
    let result = email_ops::request(&store, dir.path(), &FakeFactory, &json!({"action":"accounts_update","account_id":"one","name":"Changed"}), "control:test", 3).await;
    assert_eq!(result["ok"], true, "{result}");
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
