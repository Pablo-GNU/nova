#![cfg(unix)]
use nova_core::{
    daemon::{
        init,
        serve::{self, Config},
    },
    secret_store::{Destination, SecretStore},
    storage::Store,
};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, UnixStream},
};

fn fixture_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

async fn pending_action_request(dir: &std::path::Path, socket: &str, request: &Value, listener: &TcpListener, sent: bool) -> Value {
    use std::time::Duration;
    let mut client = UnixStream::connect(dir.join(socket)).await.unwrap();
    client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    if sent {
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
        let mut bytes = [0; 4096];
        peer.read(&mut bytes).await.unwrap();
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    }
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(3), BufReader::new(client).read_line(&mut line)).await.unwrap().unwrap();
    if !sent {
        assert!(tokio::time::timeout(Duration::from_millis(50), listener.accept()).await.is_err());
    }
    serde_json::from_str(&line).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_action_http_classification_dedup_and_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let db = Store::open(dir.join("core.db")).unwrap();
    SecretStore::new(&db, &dir).create("TOKEN", "private-value", vec![Destination::parse(&origin).unwrap()], "test", 1).unwrap();
    db.set_setting("approvals.home_assistant", &origin).unwrap();
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut request = json!({"id":1,"op":"http.request","method":"POST","url":format!("{origin}/api/services/automation/turn_off"),"headers":{"Authorization":"Bearer ${secret:TOKEN}"},"body":"{\"entity_id\":\"automation.limit\"}"});
    let reply = pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await;
    assert_eq!(reply, json!({"id":1,"ok":true,"pending_approval":true,"message":"Pendiente de tu aprobación en el móvil o en el PC. Todavía no se ha hecho."}));
    let items = db.list_attention(true).unwrap();
    assert!(!items.iter().any(|item| item.session == "nova.server.cert"), "{items:?}");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].options, Some(vec!["Permitir".into(), "Rechazar".into()]));
    assert_eq!(db.list_pending_actions().unwrap().len(), 1);
    request["id"] = json!(2);
    assert_eq!(pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await["pending_approval"], true);
    assert_eq!(db.list_attention(true).unwrap().len(), 1);
    assert_eq!(db.list_pending_actions().unwrap().len(), 1);
    request["url"] = json!(format!("{origin}/api/services/light/turn_on"));
    request["body"] = json!("{\"entity_id\":\"light.lamp\"}");
    assert_eq!(pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, true).await["status"], 200);
    db.set_setting("approvals.home_assistant", "").unwrap();
    assert_eq!(pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await["pending_approval"], true);
    request["method"] = json!("GET");
    request["url"] = json!(format!("{origin}/api/states/light.lamp"));
    request.as_object_mut().unwrap().remove("body");
    assert_eq!(pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, true).await["status"], 200);
    request["method"] = json!("POST");
    request["url"] = json!(format!("{origin}/api/services/automation/turn_off"));
    request["body"] = json!("{\"entity_id\":\"automation.limit\"}");
    assert_eq!(pending_action_request(&dir, "operator.sock", &request, &listener, true).await["status"], 200);
    for i in 2..20 {
        request["body"] = json!(format!("{{\"entity_id\":\"automation.limit{i}\"}}"));
        assert_eq!(pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await["pending_approval"], true);
    }
    assert_eq!(db.list_pending_actions().unwrap().len(), 20);
    request["body"] = json!("{\"entity_id\":\"automation.overflow\"}");
    let reply = pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await;
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["error"]["message"], "Hay demasiadas acciones esperando tu aprobación. Revisa los avisos.");
    assert_eq!(db.list_pending_actions().unwrap().len(), 20);
    assert_eq!(db.list_attention(true).unwrap().len(), 20);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_action_storage_failure_returns_safe_error() {
    const CHILD: &str = "NOVA_PENDING_STORAGE_FAILURE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "pending_action_storage_failure_returns_safe_error", "--nocapture"]).env(CHILD, "1").output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("pending action: could not store approval request"), "{stderr}");
        assert!(!stderr.contains("request contents"));
        assert!(!stderr.contains("sensitive storage diagnostic"));
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let db = Store::open(dir.join("core.db")).unwrap();
    SecretStore::new(&db, &dir).create("TOKEN", "private-value", vec![], "test", 1).unwrap();
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let raw = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    raw.execute_batch("CREATE TRIGGER fail_action_insert BEFORE INSERT ON pending_actions BEGIN SELECT RAISE(FAIL, 'sensitive storage diagnostic'); END;").unwrap();
    let request = json!({"id":1,"op":"http.request","method":"POST","url":format!("{origin}/path"),"headers":{"Authorization":"${secret:TOKEN}"},"body":"request contents"});
    let reply = pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await;
    assert_eq!(reply["error"]["message"], "No se pudo guardar la solicitud de aprobación");
    assert!(!reply.to_string().contains("sensitive storage diagnostic"));
    assert!(db.list_pending_actions().unwrap().is_empty());
    assert!(db.list_attention(true).unwrap().is_empty());
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_action_cover_device_class_checks() {
    use std::time::Duration;
    for (classes, status, expected) in [
        (vec![Some("blind")], 200, true),
        (vec![Some("garage")], 200, false),
        (vec![Some("gate")], 200, false),
        (vec![Some("door")], 200, false),
        (vec![None], 200, false),
        (vec![Some("blind"), Some("garage")], 200, false),
        (vec![Some("blind")], 500, false),
        (vec![Some("blind")], 201, false),
        (vec![Some("blind")], 0, false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
        let db = Store::open(dir.join("core.db")).unwrap();
        SecretStore::new(&db, &dir).create("TOKEN", "private-value", vec![Destination::parse(&origin).unwrap()], "test", 1).unwrap();
        db.set_setting("approvals.home_assistant", &origin).unwrap();
        let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let entities: Vec<String> = (0..classes.len()).map(|i| format!("cover.item{i}")).collect();
        let request = json!({"id":1,"op":"http.request","method":"POST","url":format!("{origin}/api/services/cover/open_cover"),"headers":{"Authorization":"Bearer ${secret:TOKEN}"},"body":json!({"entity_id":entities}).to_string()});
        let server = async {
            for class in &classes {
                let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
                let mut bytes=[0;4096]; let n=peer.read(&mut bytes).await.unwrap();
                let text=String::from_utf8_lossy(&bytes[..n]).to_ascii_lowercase();
                assert!(text.starts_with("get /api/states/cover.item"));
                assert!(text.contains("authorization: bearer private-value"));
                if status == 0 { tokio::time::sleep(Duration::from_secs(6)).await; break; }
                let body = if status == 201 { json!({"attributes":{"device_class":class},"padding":"x".repeat(70000)}).to_string() } else { json!({"attributes":{"device_class":class}}).to_string() };
                let code = if status == 201 { 200 } else { status };
                let _ = peer.write_all(format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await;
                if status != 200 { break; }
            }
            if expected {
                let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
                let mut bytes=[0;4096]; let n=peer.read(&mut bytes).await.unwrap();
                assert!(String::from_utf8_lossy(&bytes[..n]).starts_with("POST /api/services/cover/open_cover"));
                peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
            }
        };
        let client = async {
            let mut client=UnixStream::connect(dir.join("brain/ipc/operator.sock")).await.unwrap();
            client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let mut line=String::new();
            tokio::time::timeout(Duration::from_secs(8), BufReader::new(client).read_line(&mut line)).await.unwrap().unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let (_, reply) = tokio::join!(server, client);
        if expected { assert_eq!(reply["status"], 200); assert!(db.list_pending_actions().unwrap().is_empty()); }
        else { assert_eq!(reply["pending_approval"], true); assert_eq!(db.list_pending_actions().unwrap().len(), 1); }
        assert!(tokio::time::timeout(Duration::from_millis(50), listener.accept()).await.is_err());
        core.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_action_rejects_plaintext_secret_without_storing_or_sending() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let db = Store::open(dir.join("core.db")).unwrap();
    SecretStore::new(&db, &dir).create("TOKEN", "private-value", vec![], "test", 1).unwrap();
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut request = json!({"id":1,"op":"http.request","method":"POST","url":format!("{origin}/path"),"headers":{"Authorization":"Bearer ${secret:TOKEN}"},"body":"private-value"});
    for (url, body, header) in [(format!("{origin}/path"), "private-value", "ok"), (format!("{origin}/path?token=private%2Dvalue"), "ok", "ok"), (format!("{origin}/path?token=%ZZprivate%2Dvalue"), "ok", "ok"), (format!("{origin}/path"), "ok", "private-value")] {
        request["url"] = json!(url); request["body"] = json!(body); request["headers"]["X-Test"] = json!(header);
        let reply = pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await;
        assert_eq!(reply["error"]["message"], "La orden contiene un secreto escrito en claro; usa una referencia al secreto.");
        assert!(db.list_pending_actions().unwrap().is_empty());
        assert!(db.list_attention(true).unwrap().is_empty());
    }
    request["headers"] = json!({"Authorization":"${secret:TOKEN}","private-value":"ok"});
    request["body"] = json!("ok");
    let reply = pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await;
    assert_eq!(reply["error"]["message"], "La orden contiene un secreto escrito en claro; usa una referencia al secreto.");
    assert!(db.list_pending_actions().unwrap().is_empty());
    let audit = db.list_audit().unwrap();
    assert!(audit.iter().filter(|row| row.action == "action.refused").count() >= 5);
    assert!(audit.iter().all(|row| !row.params_json.contains("private-value")));
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_action_notice_details_hide_sensitive_body_strings() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let db = Store::open(dir.join("core.db")).unwrap();
    let vault = SecretStore::new(&db, &dir);
    vault.create("TOKEN", "private-secret-value", vec![], "test", 1).unwrap();
    vault.create("OTHER", "another-private-value", vec![], "test", 1).unwrap();
    vault.create("SHORT", "Q", vec![], "test", 1).unwrap();
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let entities: Vec<_> = (0..21).map(|i| format!("automation.item{i}")).collect();
    let mut body = json!({"entity_id":entities,"brightness":42,"message":"safe words","bidi":"abc\u{202e}def","nested":{"label":"visible"},"list":[1,true],"max":"z".repeat(200),"long":"x".repeat(205)}).to_string();
    body.pop();
    body.push_str(",\"huge\":18446744073709551617,\"enormous\":1e1000}");
    let request = json!({"id":1,"op":"http.request","method":"POST","url":format!("{origin}/api/private/ab123456789012345?mode=secret-value&state=1"),"headers":{"Authorization":"${secret:TOKEN}"},"body":body});
    assert_eq!(pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await["pending_approval"], true);
    let item = db.list_attention(true).unwrap().pop().unwrap();
    assert!(item.title.starts_with("Nova pide permiso: "));
    assert!(item.title.contains("21"));
    let detail = item.detail.as_deref().unwrap();
    for expected in ["POST", "api/private/ab12…", "mode", "state", "automation.item0", "automation.item20", "brightness: 42", "huge: 18446744073709551617", "enormous: 1e1000", "bidi: abc�def", "message: safe words", "nested:", "visible", "list:", "…(205 caracteres)", "incompleto: true"] { assert!(detail.contains(expected), "{expected}: {detail}"); }
    assert!(detail.contains(&format!("max: {}", "z".repeat(200))));
    assert!(!detail.contains("…(200 caracteres)"));
    for private in ["private-secret-value", "another-private-value", "fooQbar"] { assert!(!detail.contains(private), "{detail}"); }
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_action_notice_body_and_unreadable_vault() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let db = Store::open(dir.join("core.db")).unwrap();
    SecretStore::new(&db, &dir).create("TOKEN", "private-value", vec![], "test", 1).unwrap();
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut request = json!({"id":1,"op":"http.request","method":"POST","url":format!("{origin}/path"),"headers":{"Authorization":"${secret:TOKEN}"},"body":"raw payload"});
    assert_eq!(pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await["pending_approval"], true);
    let item = db.list_attention(true).unwrap().pop().unwrap();
    let detail = item.detail.unwrap();
    assert!(detail.contains("cuerpo: raw payload"), "{detail}");
    assert!(detail.contains("11 caracteres"), "{detail}");
    request["body"] = json!("{\"safe\":\"visible\",\"safe\":\"other\",\"nested\":{\"a\":1,\"a\":2}}");
    assert_eq!(pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await["pending_approval"], true);
    let duplicate = db.list_attention(true).unwrap().into_iter().find(|item| item.id != item_id(&db, "raw payload")).unwrap();
    let detail = duplicate.detail.unwrap();
    assert!(detail.contains("safe: visible"), "{detail}");
    assert!(detail.contains("safe: other"), "{detail}");
    assert!(detail.contains("nested: {\"a\":1,\"a\":2}"), "{detail}");
    std::fs::rename(dir.join("secrets.key"), dir.join("saved.key")).unwrap();
    request["body"] = json!("private-value");
    let reply = pending_action_request(&dir, "brain/ipc/operator.sock", &request, &listener, false).await;
    assert_eq!(
        reply["error"]["message"],
        "No puedo comprobar los secretos guardados, así que no preparo esta acción."
    );
    assert_eq!(db.list_pending_actions().unwrap().len(), 2);
    core.shutdown().await;
}

fn item_id(db: &Store, text: &str) -> i64 {
    db.list_attention(true).unwrap().into_iter().find(|item| item.detail.as_deref().is_some_and(|detail| detail.contains(text))).unwrap().id
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_action_restart_recovers_and_expires() {
    use nova_core::storage::Attention;
    use std::time::{SystemTime, UNIX_EPOCH};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let db = Store::open(dir.join("core.db")).unwrap();
    let mut ids = Vec::new();
    for (index, expires) in [(0, now - 1), (1, now + 3600), (2, now + 3600)] {
        let marker = format!("nova.action.restart{index}");
        let item = Attention { question: None, id:0, node:"core".into(), session:marker.clone(), kind:"needs_you".into(), title:"summary".into(), cwd:marker.clone(), detail:None, question_id:Some(marker), options:Some(vec!["Permitir".into(),"Rechazar".into()]), since:now, created_at:now, updated_at:now, resolved_at:None, resolution:None };
        let id = db.upsert_attention(&item).unwrap().0.id;
        db.insert_pending_action(id, "{}", "summary", now, expires).unwrap();
        ids.push(id);
    }
    assert!(db.claim_pending_action(ids[1]).unwrap());
    db.resolve_attention(ids[1], "allowed", now).unwrap();
    drop(db);
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let db = Store::open(dir.join("core.db")).unwrap();
    assert!(db.pending_action(ids[0]).unwrap().is_none());
    assert_eq!(db.get_attention(ids[0]).unwrap().resolution.as_deref(), Some("expired"));
    assert!(db.pending_action(ids[1]).unwrap().is_none());
    assert!(db.list_attention(true).unwrap().iter().any(|item| item.kind == "notice" && item.title == "No se sabe si se completó: summary"));
    assert_eq!(db.pending_action(ids[2]).unwrap().unwrap().state, "pending");
    let audit = db.list_audit().unwrap();
    assert_eq!(audit.iter().filter(|row| row.action == "action.expired").count(), 1);
    assert_eq!(audit.iter().filter(|row| row.action == "action.unknown").count(), 1);
    core.shutdown().await;
}

#[test]
fn missing_key_http_logs_safe_category() {
    if std::env::var_os("NOVA_HTTP_LOG_TEST_CHILD").is_some() {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("state");
            init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
            let db = Store::open(dir.join("core.db")).unwrap();
            SecretStore::new(&db, &dir).create("TOKEN", "private-value", vec![Destination::parse("https://example.com").unwrap()], "test", 1).unwrap();
            std::fs::rename(dir.join("secrets.key"), dir.join("saved.key")).unwrap();
            let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
            let mut client = UnixStream::connect(dir.join("operator.sock")).await.unwrap();
            let request = json!({"id":1,"op":"http.request","method":"GET","url":"https://example.com/","headers":{"Authorization":"${secret:TOKEN}"}});
            client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let mut line = String::new();
            BufReader::new(client).read_line(&mut line).await.unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["error"]["message"], "No se pudo abrir el secreto");
            core.shutdown().await;
        });
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "missing_key_http_logs_safe_category", "--nocapture"])
        .env("NOVA_HTTP_LOG_TEST_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.lines().any(|line| line == "secret vault: http: key missing"), "{stderr}");
    assert!(!stderr.contains("private-value"));
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_and_full_socket_success_and_denial() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://localhost:{port}");
    let db = Store::open(dir.join("core.db")).unwrap();
    let vault = SecretStore::new(&db, &dir);
    vault
        .create(
            "TOKEN",
            "private-value",
            vec![Destination::parse(&origin).unwrap()],
            "test",
            1,
        )
        .unwrap();
    vault
        .create("DENIED", "denied-value", vec![], "test", 1)
        .unwrap();
    let core = serve::start(Config {
        state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse().unwrap(),
    })
    .await
    .unwrap();
    for (socket, actor) in [("operator.sock", "operator")] {
        let server = async {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0; 4096];
            let mut received = Vec::new();
            while !received.ends_with(b"private-body") {
                let n = s.read(&mut buf).await.unwrap();
                assert_ne!(n, 0);
                received.extend_from_slice(&buf[..n]);
            }
            let text = String::from_utf8_lossy(&received).to_ascii_lowercase();
            assert!(text.starts_with("post /private-path?private-query http/1.1"));
            assert!(text.contains("authorization: bearer private-value"));
            assert!(text.contains("accept-encoding: identity"));
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 13\r\n\r\nprivate-value").await.unwrap();
        };
        let client = async {
            let mut s = UnixStream::connect(dir.join(socket)).await.unwrap();
            let request = json!({"id":1,"op":"http.request","method":"POST","url":format!("{origin}/private-path?private-query"),"headers":{"Authorization":"Bearer ${secret:TOKEN}"},"body":"private-body"});
            s.write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line).await.unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let (_, reply) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(server, client)
        })
        .await
        .expect("request did not reach server");
        assert_eq!(
            reply,
            json!({"id":1,"ok":true,"status":200,"headers":{"content-type":"text/plain"},"body":"*************","encoding":"utf-8","truncated":false})
        );
        let rows = db.list_audit().unwrap();
        let row = rows
            .iter()
            .rev()
            .find(|r| r.action == "secret.http_request")
            .unwrap();
        assert_eq!(row.actor, actor);
        assert_eq!(row.outcome, "200");
        for s in [
            "private-value",
            "private-path",
            "private-query",
            "private-body",
            "Authorization",
        ] {
            assert!(!row.params_json.contains(s));
        }
    }
    assert!(vault.get("TOKEN").unwrap().last_used_at.is_some());
    for (name, msg) in [
        ("MISSING", "El secreto MISSING no existe".to_string()),
        (
            "DENIED",
            format!("El secreto DENIED no está aprobado para {origin}"),
        ),
    ] {
        let mut s = UnixStream::connect(dir.join("brain/ipc/operator.sock"))
            .await
            .unwrap();
        let request = json!({"id":2,"op":"http.request","method":"GET","url":origin,"headers":{"Authorization":format!("${{secret:{name}}}")}});
        s.write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).await.unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["error"]["code"], "denied");
        assert_eq!(reply["error"]["message"], msg);
        assert_eq!(db.list_audit().unwrap().last().unwrap().outcome, "denied");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
    }
    assert_eq!(vault.get("DENIED").unwrap().last_used_at, None);
    for row in db.list_audit().unwrap().iter().filter(|r| r.action == "secret.http_request") {
        for private in ["private-value", "denied-value", "private-path", "private-query", "private-body", "Authorization"] {
            assert!(!format!("{row:?}").contains(private));
        }
    }
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn extra_input_and_failed_audit_do_not_prevent_reply() {
    use std::time::Duration;
    for fail_audit in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
        let db = Store::open(dir.join("core.db")).unwrap();
        SecretStore::new(&db, &dir).create("TOKEN", "private-value", vec![Destination::parse(&origin).unwrap()], "test", 1).unwrap();
        if fail_audit {
            let raw = rusqlite::Connection::open(dir.join("core.db")).unwrap();
            raw.execute_batch("CREATE TRIGGER reject_http_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'no'); END;").unwrap();
        }
        let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let mut client = UnixStream::connect(dir.join("operator.sock")).await.unwrap();
        let request = json!({"id":1,"op":"http.request","method":"GET","url":origin,"headers":{"Authorization":"${secret:TOKEN}"}});
        client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
        let mut buf = [0; 4096]; peer.read(&mut buf).await.unwrap();
        client.write_all(b"ignored extra input\n").await.unwrap();
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await.unwrap();
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(3), BufReader::new(client).read_line(&mut line)).await.unwrap().unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["body"], "ok");
        assert_eq!(db.list_audit().unwrap().iter().filter(|row| row.action == "secret.http_request").count(), usize::from(!fail_audit));
        core.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_limit_disconnect_and_shutdown() {
    use std::time::Duration;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://localhost:{port}");
    let db = Store::open(dir.join("core.db")).unwrap();
    SecretStore::new(&db, &dir)
        .create(
            "TOKEN",
            "private-value",
            vec![Destination::parse(&origin).unwrap()],
            "test",
            1,
        )
        .unwrap();
    let core = serve::start(Config {
        state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse().unwrap(),
    })
    .await
    .unwrap();
    let request = json!({"id":9,"op":"http.request","method":"GET","url":format!("{origin}/path?query"),"headers":{"Authorization":"${secret:TOKEN}"}});
    let mut clients = Vec::new();
    let mut upstream = Vec::new();
    for i in 0..8 {
        let mut client = UnixStream::connect(dir.join(if i % 2 == 0 {
            "operator.sock"
        } else {
            "brain/ipc/operator.sock"
        }))
        .await
        .unwrap();
        client
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut buf = [0; 4096];
        peer.read(&mut buf).await.unwrap();
        clients.push(client);
        upstream.push(peer);
    }
    let mut extra = UnixStream::connect(dir.join("brain/ipc/operator.sock"))
        .await
        .unwrap();
    extra
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    BufReader::new(extra).read_line(&mut line).await.unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        v["error"],
        json!({"code":"busy","message":"Demasiadas peticiones en curso"})
    );
    drop(clients.pop());
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if db
                .list_audit()
                .unwrap()
                .iter()
                .filter(|r| r.action == "secret.http_request" && r.outcome == "cancelled")
                .count()
                == 1
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(SecretStore::new(&db, &dir).get("TOKEN").unwrap().last_used_at.is_some());
    let mut replacement = UnixStream::connect(dir.join("operator.sock"))
        .await
        .unwrap();
    replacement
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let (mut accepted, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut buf = [0; 4096];
    accepted.read(&mut buf).await.unwrap();
    accepted
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        .await
        .unwrap();
    let mut line = String::new();
    BufReader::new(replacement)
        .read_line(&mut line)
        .await
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["ok"], true);
    tokio::time::timeout(Duration::from_secs(3), core.shutdown())
        .await
        .expect("shutdown hung");
    assert_eq!(
        db.list_audit()
            .unwrap()
            .iter()
            .filter(|r| r.action == "secret.http_request" && r.outcome == "cancelled")
            .count(),
        8
    );
    drop(upstream);
    drop(clients);
}

#[test]
fn abandoned_reply_logs_only_shutdown_reason() {
    if std::env::var_os("NOVA_HTTP_ABANDON_TEST_CHILD").is_some() {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("state");
            init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
            let db = Store::open(dir.join("core.db")).unwrap();
            SecretStore::new(&db, &dir).create("TOKEN", "private-value", vec![Destination::parse(&origin).unwrap()], "test", 1).unwrap();
            let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
            let mut client = UnixStream::connect(dir.join("operator.sock")).await.unwrap();
            let request = json!({"id":1,"op":"http.request","method":"GET","url":origin,"headers":{"Authorization":"${secret:TOKEN}"}});
            client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let (mut peer, _) = listener.accept().await.unwrap();
            let mut buf = [0; 4096]; peer.read(&mut buf).await.unwrap();
            peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 262144\r\n\r\n").await.unwrap();
            peer.write_all(&vec![b'a'; 262144]).await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while !db.list_audit().unwrap().iter().any(|r| r.action == "secret.http_request" && r.outcome == "200") { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
            }).await.unwrap();
            core.shutdown().await;
            drop(client);
        });
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "abandoned_reply_logs_only_shutdown_reason", "--nocapture"]).env("NOVA_HTTP_ABANDON_TEST_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr.lines().filter(|line| line.starts_with("secret http: reply abandoned:")).collect::<Vec<_>>(), ["secret http: reply abandoned: shutdown"]);
    assert!(!stderr.contains("private-value"));
}

#[tokio::test(flavor = "multi_thread")]
async fn unread_large_replies_do_not_hold_request_permits_or_shutdown() {
    use std::time::Duration;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let db = Store::open(dir.join("core.db")).unwrap();
    SecretStore::new(&db, &dir).create("TOKEN", "private-value", vec![Destination::parse(&origin).unwrap()], "test", 1).unwrap();
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let request = json!({"id":1,"op":"http.request","method":"GET","url":origin,"headers":{"Authorization":"${secret:TOKEN}"}});
    let mut clients = Vec::new();
    for _ in 0..8 {
        let mut client = UnixStream::connect(dir.join("brain/ipc/operator.sock")).await.unwrap();
        client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
        let mut buf = [0; 4096]; peer.read(&mut buf).await.unwrap();
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 262144\r\n\r\n").await.unwrap();
        peer.write_all(&vec![b'a'; 262144]).await.unwrap();
        clients.push(client);
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while db.list_audit().unwrap().iter().filter(|r| r.action == "secret.http_request" && r.outcome == "200").count() < 8 { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    let mut ninth = UnixStream::connect(dir.join("brain/ipc/operator.sock")).await.unwrap();
    ninth.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.expect("ninth request not forwarded").unwrap();
    let mut buf = [0; 4096]; peer.read(&mut buf).await.unwrap();
    peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(3), BufReader::new(ninth).read_line(&mut line)).await.unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["ok"], true);
    tokio::time::timeout(Duration::from_secs(3), core.shutdown()).await.expect("shutdown hung");
    drop(clients);
}

#[tokio::test(flavor = "multi_thread")]
async fn compressed_response_reports_and_audits_status() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let db = Store::open(dir.join("core.db")).unwrap();
    SecretStore::new(&db, &dir).create("TOKEN", "private-value", vec![Destination::parse(&origin).unwrap()], "test", 1).unwrap();
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut client = UnixStream::connect(dir.join("operator.sock")).await.unwrap();
    let request = json!({"id":1,"op":"http.request","method":"GET","url":origin,"headers":{"Authorization":"${secret:TOKEN}"}});
    client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let (mut peer, _) = listener.accept().await.unwrap();
    let mut buf = [0; 4096]; peer.read(&mut buf).await.unwrap();
    peer.write_all(b"HTTP/1.1 201 Created\r\nContent-Encoding: gzip\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    let mut line = String::new(); BufReader::new(client).read_line(&mut line).await.unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["error"], json!({"code":"failed","message":"El destino respondió con el código 201 en un formato comprimido no admitido. La petición se envió: compruébalo antes de repetirla."}));
    assert_eq!(db.list_audit().unwrap().last().unwrap().outcome, "201");
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_tls_handshake_does_not_mark_used() {
    use std::time::Duration;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("https://localhost:{}", listener.local_addr().unwrap().port());
    let db = Store::open(dir.join("core.db")).unwrap();
    let vault = SecretStore::new(&db, &dir);
    vault.create("TOKEN", "private-value", vec![Destination::parse(&origin).unwrap()], "test", 1).unwrap();
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut client = UnixStream::connect(dir.join("operator.sock")).await.unwrap();
    let request = json!({"id":1,"op":"http.request","method":"GET","url":origin,"headers":{"Authorization":"${secret:TOKEN}"}});
    client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let (_peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    drop(client);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if db.list_audit().unwrap().iter().any(|r| r.action == "secret.http_request" && r.outcome == "cancelled") { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(db.list_audit().unwrap().iter().filter(|r| r.action == "secret.http_request" && r.outcome == "cancelled").count(), 1);
    assert_eq!(vault.get("TOKEN").unwrap().last_used_at, None);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn closed_tls_handshake_is_a_connection_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("https://localhost:{}", listener.local_addr().unwrap().port());
    let db = Store::open(dir.join("core.db")).unwrap();
    let vault = SecretStore::new(&db, &dir);
    vault.create("TOKEN", "private-value", vec![Destination::parse(&origin).unwrap()], "test", 1).unwrap();
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut client = UnixStream::connect(dir.join("operator.sock")).await.unwrap();
    let request = json!({"id":1,"op":"http.request","method":"GET","url":origin,"headers":{"Authorization":"${secret:TOKEN}"}});
    client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let (mut peer, _) = listener.accept().await.unwrap();
    let mut hello = [0; 4096]; peer.read(&mut hello).await.unwrap();
    drop(peer);
    let mut line = String::new();
    tokio::time::timeout(std::time::Duration::from_secs(3), BufReader::new(client).read_line(&mut line)).await.unwrap().unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["error"]["message"], "No se pudo conectar con el destino (conexión rechazada o inaccesible)");
    assert_eq!(vault.get("TOKEN").unwrap().last_used_at, None);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tls_failure_and_timeout_are_distinguished() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("https://localhost:{}", listener.local_addr().unwrap().port());
    let db = Store::open(dir.join("core.db")).unwrap();
    let vault = SecretStore::new(&db, &dir);
    vault.create("TOKEN", "private-value", vec![Destination::parse(&origin).unwrap()], "test", 1).unwrap();
    let core = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    for (garbage, expected) in [(true, "No se pudo conectar con el destino (certificado o TLS no válido)"), (false, "No se pudo conectar con el destino a tiempo")] {
        let mut client = UnixStream::connect(dir.join("operator.sock")).await.unwrap();
        let request = json!({"id":1,"op":"http.request","method":"GET","url":origin,"headers":{"Authorization":"${secret:TOKEN}"},"timeout_secs":1});
        client.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        let (mut peer, _) = listener.accept().await.unwrap();
        if garbage { peer.write_all(b"not a TLS handshake at all").await.unwrap(); }
        let mut line = String::new();
        tokio::time::timeout(std::time::Duration::from_secs(3), BufReader::new(client).read_line(&mut line)).await.unwrap().unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["error"], json!({"code":"failed","message":expected}));
        assert_eq!(vault.get("TOKEN").unwrap().last_used_at, None);
        assert_eq!(db.list_audit().unwrap().last().unwrap().outcome, if garbage { "error" } else { "timeout" });
    }
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_failure_does_not_mark_used() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], fixture_now()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://localhost:{port}");
    drop(listener);
    let db = Store::open(dir.join("core.db")).unwrap();
    let vault = SecretStore::new(&db, &dir);
    vault
        .create(
            "TOKEN",
            "private-value",
            vec![Destination::parse(&origin).unwrap()],
            "test",
            1,
        )
        .unwrap();
    let core = serve::start(Config {
        state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse().unwrap(),
    })
    .await
    .unwrap();
    let mut client = UnixStream::connect(dir.join("operator.sock"))
        .await
        .unwrap();
    let request = json!({"id":1,"op":"http.request","method":"GET","url":origin,"headers":{"Authorization":"${secret:TOKEN}"}});
    client
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    BufReader::new(client).read_line(&mut line).await.unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        reply["error"],
        json!({"code":"failed","message":"No se pudo conectar con el destino (conexión rechazada o inaccesible)"})
    );
    assert_eq!(vault.get("TOKEN").unwrap().last_used_at, None);
    assert_eq!(db.list_audit().unwrap().last().unwrap().outcome, "error");
    core.shutdown().await;
}
