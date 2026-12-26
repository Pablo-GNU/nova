#![cfg(unix)]

use nova_core::storage::{EmailAccount, EmailInput, EmailStore, Store};
#[path = "common/fake_bwrap.rs"]
mod fake_bwrap;

fn input() -> EmailInput {
    EmailInput { account: EmailAccount {
        id: "one".into(), name: "Principal".into(), address: "a@example.com".into(),
        imap_host: "imap.example.com".into(), imap_port: 993, imap_tls: "tls".into(),
        smtp_host: "smtp.example.com".into(), smtp_port: 587, smtp_tls: "starttls".into(),
        username: "a".into(), can_read: true, can_send: false, can_reply: true, can_delete: false,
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
    async fn trash(&self, _: &str, _: u32) -> Result<(), nova_core::daemon::email_ops::MailError> { panic!("unexpected trash") }
}
struct FakeFactory;
impl nova_core::daemon::email_ops::MailFactory for FakeFactory {
    type Transport = FakeTransport;
    fn transport(&self, _: &EmailStore<'_>, _: &EmailAccount) -> Result<FakeTransport, nova_core::daemon::email_ops::MailError> { Ok(FakeTransport) }
    async fn test_connection(&self, _: &EmailStore<'_>, _: &EmailAccount) -> Result<(), nova_core::daemon::email_ops::MailError> { Ok(()) }
}

#[cfg(unix)]
#[tokio::test]
async fn operator_socket_lists_attention_and_rejects_untrusted_email_requests() {
    use nova_core::daemon::{email_ops, init, serve::{self, Config}};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let mut account = input(); account.account.can_send = true;
    EmailStore::new(&store, &dir).create(&account).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let pending = nova_core::storage::Attention { id: 0, node: "core".into(), session: "nova.email.confirm:legacy".into(), kind: "needs_you".into(), title: "private".into(), cwd: "nova.email.confirm:legacy".into(), detail: Some("private message".into()), question_id: None, options: None, since: now, created_at: now, updated_at: now, resolved_at: None, resolution: None };
    let (pending, _) = store.upsert_attention(&pending).unwrap();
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
        let items = response["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.contains(&json!(visible)));
        assert!(items.contains(&json!(pending)));
        assert_eq!(response["counts"], json!({"needs_you":2,"failed":0,"finished":0,"notice":0,"attention":2}));
    }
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
    fake_bwrap::install();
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
    async fn brain_request(dir: &std::path::Path, value: Value) -> Value {
        let mut socket = tokio::net::UnixStream::connect(dir.join("brain/ipc/operator.sock")).await.unwrap();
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
    assert_eq!(brain_request(&dir, json!({"id":7,"op":"email","action":"accounts_list","brain_token":first})).await, json!({"id":7,"ok":true,"accounts":[account.account]}));
    for action in ["search", "read"] {
        let response = brain_request(&dir, json!({"id":7,"op":"email","action":action,"brain_token":first})).await;
        assert_ne!(response["error"]["code"], "forbidden", "{action}: {response}");
    }
    for (action, mut value, title) in [
        ("delete", json!({"account_id":"one","folder":"INBOX","uid":1}), "Borrar un correo"),
        ("send_request", json!({"account_id":"one","to":["b@example.com"],
            "subject":"Hello","body":"Body"}), "Enviar un correo"),
        ("reply_request", json!({"account_id":"one","folder":"INBOX","uid":1,
            "body":"Body"}), "Responder a un correo"),
    ] {
        let attention = store.list_attention(true).unwrap();
        let pending = store.list_pending_actions().unwrap();
        let accounts = EmailStore::new(&store, &dir).list().unwrap();
        let incomplete = brain_request(&dir, json!({"id":7,"op":"email",
            "action":action,"brain_token":first})).await;
        assert_eq!(incomplete["ok"], false);
        assert_eq!(incomplete["error"]["message"], "El campo account_id es obligatorio");
        assert_eq!(json!(store.list_attention(true).unwrap()), json!(attention));
        assert_eq!(store.list_pending_actions().unwrap(), pending);
        value["id"] = json!(7);
        value["op"] = json!("email");
        value["action"] = json!(action);
        value["brain_token"] = json!("wrong");
        assert_eq!(brain_request(&dir, value.clone()).await, forbidden);
        assert_eq!(json!(store.list_attention(true).unwrap()), json!(attention));
        assert_eq!(store.list_pending_actions().unwrap(), pending);
        value["brain_token"] = json!(first);
        let response = brain_request(&dir, value).await;
        assert_eq!(response["ok"], true);
        assert_eq!(response["pending_approval"], true);
        let items = store.list_attention(true).unwrap();
        assert_eq!(items.len(), attention.len() + 1);
        let item = items.iter()
            .find(|item| !attention.iter().any(|old| old.id == item.id)).unwrap();
        assert!(item.title.starts_with(title));
        assert!(item.resolved_at.is_none());
        assert!(!serde_json::to_string(item).unwrap().contains(&first));
        let actions = store.list_pending_actions().unwrap();
        assert_eq!(actions.len(), pending.len() + 1);
        let held = actions.iter().find(|held| held.attention_id == item.id).unwrap();
        assert!(!format!("{held:?}").contains(&first));
        let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
        let outbox: i64 = db.query_row("SELECT count(*) FROM email_outbox", [], |row| row.get(0))
            .unwrap();
        assert_eq!(outbox, 0);
        assert_eq!(EmailStore::new(&store, &dir).list().unwrap(), accounts);
    }
    for (op, actions) in [("file", &["send", "fetch"][..])] {
        for action in actions {
            let before = store.list_audit().unwrap().len();
            let accounts = EmailStore::new(&store, &dir).list().unwrap();
            let response = brain_request(&dir, json!({"id":7,"op":op,"action":action,"brain_token":first})).await;
            assert_eq!(response, json!({"id":7,"ok":false,"error":{"code":"forbidden","message":"Desde este dispositivo no puedo hacer eso. Pídemelo desde el móvil o el PC."}}));
            let audit = store.list_audit().unwrap(); assert_eq!(audit.len(), before + 1);
            let entry = audit.last().unwrap(); assert_eq!(entry.actor, "mcp"); assert_eq!(entry.action, "action.refused");
            assert_eq!(serde_json::from_str::<Value>(&entry.params_json).unwrap(), json!({"op":op,"action":action,"origin":"unknown"}));
            assert_eq!(EmailStore::new(&store, &dir).list().unwrap(), accounts);
        }
    }
    let audit_before = store.list_audit().unwrap();
    let accounts_before = EmailStore::new(&store, &dir).list().unwrap();
    for action in ["accounts_create", "accounts_update", "accounts_delete", "accounts_test"] {
        let value = json!({"id":7,"op":"email","action":action,"brain_token":first});
        let mut socket = tokio::net::UnixStream::connect(dir.join("brain/ipc/operator.sock")).await.unwrap();
        socket.write_all(format!("{value}\n").as_bytes()).await.unwrap();
        let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["error"]["code"], "forbidden");
        assert_eq!(store.list_audit().unwrap(), audit_before);
        assert_eq!(EmailStore::new(&store, &dir).list().unwrap(), accounts_before);
    }
    assert_eq!(EmailStore::new(&store, &dir).list().unwrap(), vec![account.account.clone()]);
    server.shutdown().await;
    let server = start().await.unwrap();
    let second = token(&config, Some(&first)).await;
    assert_ne!(first, second);
    assert_eq!(request(&dir, json!({"id":7,"op":"email","action":"accounts_list","brain_token":first})).await, forbidden);
    assert_eq!(request(&dir, json!({"id":7,"op":"email","action":"accounts_list","brain_token":second})).await, json!({"id":7,"ok":true,"accounts":[account.account]}));
    assert_eq!(brain_request(&dir, json!({"id":7,"op":"email","action":"accounts_list","brain_token":first})).await, forbidden);
    assert_eq!(brain_request(&dir, json!({"id":7,"op":"email","action":"accounts_list","brain_token":second})).await, json!({"id":7,"ok":true,"accounts":[account.account]}));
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

#[derive(Clone, Default)]
struct RecordingTransport {
    sent: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
    failure: Option<nova_core::daemon::email_ops::MailError>,
    trashed: std::sync::Arc<std::sync::Mutex<Vec<(String, u32)>>>,
}
impl nova_core::daemon::email_ops::MailTransport for RecordingTransport {
    async fn list_folders(&self) -> Result<Vec<String>, nova_core::daemon::email_ops::MailError> { Ok(vec![]) }
    async fn search(&self, _: &str, _: &nova_core::daemon::email_ops::MailSearchQuery, _: usize) -> Result<Vec<nova_core::daemon::email_ops::MailSummary>, nova_core::daemon::email_ops::MailError> { Ok(vec![]) }
    async fn fetch(&self, folder: &str, uid: u32) -> Result<nova_core::daemon::email_ops::RawMail, nova_core::daemon::email_ops::MailError> {
        nova_core::daemon::email_ops::MailTransport::fetch(&FakeTransport, folder, uid).await
    }
    async fn trash(&self, folder: &str, uid: u32) -> Result<(), nova_core::daemon::email_ops::MailError> {
        self.trashed.lock().unwrap().push((folder.to_owned(), uid));
        match &self.failure { Some(error) => Err(error.clone()), None => Ok(()) }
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
async fn delete_requires_permission_and_moves_without_confirmation() {
    use nova_core::daemon::email_ops;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let email = EmailStore::new(&store, dir.path());
    let mut account = input();
    email.create(&account).unwrap();
    let fake = RecordingTransport::default();
    let request = json!({"id":9,"brain_token":"token","action":"delete","account_id":"one","folder":"INBOX","uid":42});
    let before = store.list_audit().unwrap().len();
    let denied = email_ops::operator_request(&store, dir.path(), &fake, &request, "token", 100).await;
    assert_eq!(denied, json!({"id":9,"ok":false,"error":{"code":"forbidden","message":"Nova no tiene permiso para borrar correos de esta cuenta."}}));
    struct UnavailableFactory;
    impl email_ops::MailFactory for UnavailableFactory {
        type Transport = FakeTransport;
        fn transport(&self, _: &EmailStore<'_>, _: &EmailAccount) -> Result<FakeTransport, email_ops::MailError> { Err(email_ops::MailError::Unreachable) }
        async fn test_connection(&self, _: &EmailStore<'_>, _: &EmailAccount) -> Result<(), email_ops::MailError> { Err(email_ops::MailError::Unreachable) }
    }
    assert_eq!(email_ops::operator_request(&store, dir.path(), &UnavailableFactory, &request, "token", 100).await, denied);
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert_eq!(store.list_audit().unwrap().len(), before);
    assert_eq!(email.get("one").unwrap(), account.account);
    let mut wrong = request.clone(); wrong["brain_token"] = json!("wrong");
    assert_eq!(email_ops::operator_request(&store, dir.path(), &fake, &wrong, "token", 100).await["error"]["code"], "forbidden");
    assert!(fake.trashed.lock().unwrap().is_empty());
    account.account.can_delete = true; account.password = None;
    email.update(&account).unwrap();
    for invalid_request in [json!({"id":9,"brain_token":"token","action":"delete","account_id":"one","folder":"INBOX","uid":0}), json!({"id":9,"brain_token":"token","action":"delete","account_id":"one","uid":42})] {
        let result = email_ops::operator_request(&store, dir.path(), &fake, &invalid_request, "token", 101).await;
        assert_eq!(result["error"]["code"], "invalid");
        assert!(fake.trashed.lock().unwrap().is_empty());
        assert_eq!(store.list_audit().unwrap().len(), before);
        assert_eq!(email.get("one").unwrap(), account.account);
    }
    let result = email_ops::operator_request(&store, dir.path(), &fake, &request, "token", 101).await;
    assert_eq!(result, json!({"id":9,"ok":true,"status":"trashed"}));
    assert_eq!(*fake.trashed.lock().unwrap(), vec![("INBOX".to_string(), 42)]);
    let entries = store.list_audit().unwrap();
    assert_eq!(entries.len(), before + 1);
    let entry = entries.last().unwrap();
    assert_eq!(entry.action, "email.delete");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&entry.params_json).unwrap(), json!({"account_id":"one"}));
    assert!(store.list_attention(true).unwrap().is_empty());
}

#[tokio::test]
async fn direct_delivery_records_results_and_reply_headers() {
    use nova_core::daemon::email_ops::{self, MailError};
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).unwrap();
    let mut account = input(); account.account.can_send = true;
    EmailStore::new(&store, dir.path()).create(&account).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    for (failure, status, message) in [
        (None, "sent", None),
        (Some(MailError::Auth), "failed", Some("No se pudo enviar el correo: Usuario o contraseña incorrectos")),
        (Some(MailError::Timeout), "unknown", Some("No se sabe si el correo se envió: El servidor tardó demasiado Revisa la carpeta Enviados antes de volver a intentarlo.")),
        (Some(MailError::Unknown), "unknown", None),
    ] {
        let fake = RecordingTransport { failure, ..Default::default() };
        let response = email_ops::operator_request(&store, dir.path(), &fake, &json!({"id":1,"brain_token":"token","action":"send_request","account_id":"one","to":["to@example.com"],"subject":"Hello","body":"secret body"}), "token", 100).await;
        if status == "sent" { assert_eq!(response, json!({"id":1,"ok":true,"status":"sent"})); }
        else { assert_eq!(response["ok"], false); if let Some(message) = message { assert_eq!(response["error"]["message"], message); } }
        let row: String = db.query_row("SELECT status FROM email_outbox ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0)).unwrap();
        assert_eq!(row, status);
        assert!(store.list_attention(true).unwrap().is_empty());
        assert_eq!(fake.sent.lock().unwrap().len(), 1);
    }
    let fake = RecordingTransport::default();
    let response = email_ops::operator_request(&store, dir.path(), &fake, &json!({"id":2,"brain_token":"token","action":"reply_request","account_id":"one","folder":"INBOX","uid":42,"reply_all":true,"body":"Full reply"}), "token", 101).await;
    assert_eq!(response, json!({"id":2,"ok":true,"status":"sent"}));
    let sent = fake.sent.lock().unwrap();
    let raw = String::from_utf8_lossy(&sent[0]);
    for part in ["To: author@example.com, other@example.com\r\n", "Cc: copy@example.com\r\n", "In-Reply-To: <original@example.com>\r\n", "References: <original@example.com>\r\n", "Subject: Re: Original\r\n"] { assert!(raw.contains(part), "{raw}"); }
    drop(sent);
    assert!(!format!("{:?}",store.list_audit().unwrap()).contains("secret body"));
    assert!(!format!("{:?}",store.list_audit().unwrap()).contains("Full reply"));
}

#[tokio::test]
async fn direct_delivery_denies_disabled_permissions() {
    use nova_core::daemon::email_ops;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let mut account = input(); account.account.can_reply = false;
    EmailStore::new(&store, dir.path()).create(&account).unwrap();
    let fake = RecordingTransport::default();
    for request in [
        json!({"id":1,"brain_token":"token","action":"send_request","account_id":"one","to":["to@example.com"],"subject":"Hi","body":"x"}),
        json!({"id":1,"brain_token":"token","action":"reply_request","account_id":"one","folder":"INBOX","uid":42,"body":"x"}),
    ] {
        let response = email_ops::operator_request(&store, dir.path(), &fake, &request, "token", 100).await;
        assert_eq!(response["ok"], false);
        assert_eq!(response["error"]["code"], "forbidden");
        assert!(response["error"]["message"].as_str().unwrap().contains("permiso"));
    }
    assert!(fake.sent.lock().unwrap().is_empty());
    assert!(store.list_attention(true).unwrap().is_empty());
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
