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
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
    assert_eq!(db.list_pending_actions().unwrap().len(), 20);
    assert_eq!(db.list_attention(true).unwrap().len(), 20);
    core.shutdown().await;
}

#[test]
fn missing_key_http_logs_safe_category() {
    if std::env::var_os("NOVA_HTTP_LOG_TEST_CHILD").is_some() {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("state");
            init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
            init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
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
