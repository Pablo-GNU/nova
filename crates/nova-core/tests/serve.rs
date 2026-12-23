use nova_core::storage::TaskState::*;
use nova_core::{
    daemon::{
        init,
        serve::{self, Config},
    },
    runtime::{Dispatch, DispatchRequest, Runtime},
    storage::{Certificate, Node, NodeStatus, Role, Store},
};
use nova_link::{Dialer, Event, LinkError};
use nova_pki::{Ca, PkiKey};
use nova_proto::Hello;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}
fn hello() -> Hello {
    Hello {
        node_id: "node".into(),
        client_version: "1".into(),
        protocol_version: 1,
        os: "linux".into(),
        child_nodes: vec![],
        protocol_minor: 0,
        app: None,
        capabilities: None,
    }
}
async fn wait_status(store: &Store, status: NodeStatus) {
    loop {
        if store.get_node("node").unwrap().status == status {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
async fn gated_fixture() -> (
    tempfile::TempDir,
    Store,
    serve::ServeHandle,
    Dialer,
    tokio::sync::watch::Sender<bool>,
    Arc<tokio::sync::Notify>,
) {
    gated_fixture_with_policy(nova_link::HelloPolicy::default()).await
}

async fn gated_fixture_with_policy(
    policy: nova_link::HelloPolicy,
) -> (
    tempfile::TempDir,
    Store,
    serve::ServeHandle,
    Dialer,
    tokio::sync::watch::Sender<bool>,
    Arc<tokio::sync::Notify>,
) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], now()).unwrap();
    let ca = Ca::load(&dir.join("ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca
        .issue_client(&key.csr_der().unwrap(), "node", nova_pki::Role::Node, now())
        .unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store
        .insert_node(&Node {
            id: "node".into(),
            display_name: "node".into(),
            parent_id: None,
            os: "linux".into(),
            user: "u".into(),
            host: "h".into(),
            fingerprint: key.spki_fingerprint(),
            role: Role::Node,
            status: NodeStatus::Offline,
            bound_at: now(),
            last_seen: None,
            client_version: None,
            inventory_json: None,
        })
        .unwrap();
    store
        .insert_certificate(&Certificate {
            serial: cert.serial.clone(),
            node_id: "node".into(),
            role: Role::Node,
            fingerprint: key.spki_fingerprint(),
            bundle_sent_at: Some(now()),
            not_before: cert.not_before,
            not_after: cert.not_after,
            revoked_at: None,
            revoke_reason: None,
        })
        .unwrap();
    let (gate, receiver) = tokio::sync::watch::channel(false);
    let handoff = Arc::new(tokio::sync::Notify::new());
    let server = serve::start_with_hello_policy(
        Config {
            state_dir: dir,
            listen: "127.0.0.1:0".parse().unwrap(),
        },
        Some(receiver),
        Some(handoff.clone()),
        Duration::from_millis(50),
        Duration::from_millis(300),
        policy,
    )
    .await
    .unwrap();
    for id in ["task-1", "task-2"] {
        let request = serde_json::json!({"v": 1, "id": id, "node": "node", "type": "exec.request", "ref": null, "payload": {"command": {"kind": "shell", "line": "echo queued"}, "env": {}, "stdin": false}});
        assert!(matches!(
            Runtime::new(&store)
                .dispatch(
                    DispatchRequest {
                        task_id: id.into(),
                        node_id: "node".into(),
                        kind: "exec.request".into(),
                        request_json: request.to_string(),
                        queue_ttl_secs: Some(60),
                    },
                    now()
                )
                .unwrap(),
            Dispatch::Queued(_)
        ));
    }
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(
        server.local_addr.to_string(),
        "127.0.0.1",
        Arc::new(tls),
        nova_link::Config::new("node"),
    );
    (tmp, store, server, dial, gate, handoff)
}

#[tokio::test]
async fn revoked_node_with_unrevoked_certificate_cannot_connect() {
    let (_tmp, store, server, dial, _gate, _handoff) = gated_fixture().await;
    store.set_node_status("node", NodeStatus::Revoked).unwrap();
    assert!(dial.connect(&hello(), Some(1)).await.is_err());
    assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Revoked);
    server.shutdown().await;
}

#[tokio::test]
async fn idle_client_receives_core_heartbeats_and_stays_online() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let policy = nova_link::HelloPolicy { heartbeat_interval_secs: Some(1), ..Default::default() };
        let (_tmp, store, server, dial, _gate, _) = gated_fixture_with_policy(policy).await;
        let (mut client, ack) = dial.connect(&hello(), Some(1)).await.unwrap();
        assert_eq!(ack.heartbeat_interval_secs, 1);
        wait_status(&store, NodeStatus::Online).await;
        let end = tokio::time::Instant::now() + Duration::from_millis(4500);
        let mut tick = tokio::time::interval(Duration::from_millis(400));
        let mut heartbeats = 0;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(end) => break,
                _ = tick.tick() => {
                    assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Online);
                    client.send_heartbeat(0).await.unwrap();
                }
                event = client.next() => match event.unwrap() {
                    Event::Offline => panic!("client declared core offline"),
                    Event::Message(e) if matches!(e.message, nova_proto::Message::Heartbeat(_)) => heartbeats += 1,
                    Event::Missed(_) => {},
                    other => panic!("unexpected event: {other:?}"),
                }
            }
        }
        assert!(heartbeats >= 3, "received {heartbeats} heartbeats");
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Online);
        let (request, envelope) = dispatch_request("heartbeat-registration", None);
        assert!(matches!(server.dispatch(request, envelope).await.unwrap().outcome, Dispatch::Deliver(_)));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn heartbeat_disabled_policy_sends_none() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let policy = nova_link::HelloPolicy {
            heartbeat_interval_secs: None,
            ..Default::default()
        };
        let (_tmp, store, server, dial, _gate, _) = gated_fixture_with_policy(policy).await;
        let (mut client, ack) = dial.connect(&hello(), Some(1)).await.unwrap();
        assert_eq!(ack.heartbeat_interval_secs, nova_link::MAX_HEARTBEAT_SECS);
        wait_status(&store, NodeStatus::Online).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(1500), client.next())
                .await
                .is_err()
        );
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Online);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

fn dispatch_request(id: &str, ttl: Option<i64>) -> (DispatchRequest, nova_proto::Envelope) {
    let json = serde_json::json!({"v":1,"id":id,"node":"node","type":"exec.request","ref":null,"payload":{"command":{"kind":"shell","line":"true"},"env":{},"stdin":false}}).to_string();
    (
        DispatchRequest {
            task_id: id.into(),
            node_id: "node".into(),
            kind: "exec.request".into(),
            request_json: json.clone(),
            queue_ttl_secs: ttl,
        },
        nova_proto::decode_frame(&json).unwrap(),
    )
}

fn frame(id: &str, kind: &str, r: &str, p: serde_json::Value) -> nova_proto::Envelope {
    nova_proto::decode_frame(
        &serde_json::json!({"v":1,"id":id,"node":"node","type":kind,"ref":r,"payload":p})
            .to_string(),
    )
    .unwrap()
}

async fn assert_offline(
    rx: &mut tokio::sync::mpsc::Receiver<nova_proto::Envelope>,
    id: &str,
    message: &str,
) {
    let envelope = rx.recv().await.expect("offline error");
    assert_eq!(envelope.r#ref.as_deref(), Some(id));
    assert!(
        matches!(envelope.message, nova_proto::Message::Error(e) if e.code == nova_proto::ErrorCode::Offline && e.message == message && e.r#ref.as_deref() == Some(id))
    );
    assert!(rx.recv().await.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn operator_session_actions() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        for (request, kind, payload) in [
            (serde_json::json!({"id":1,"op":"session","action":"list","node":"node"}), "session.list", serde_json::json!({"sessions":[]})),
            (serde_json::json!({"id":2,"op":"session","action":"open","node":"node","cwd":"/tmp","prompt":"secret prompt","actor":"mcp"}), "session.open", serde_json::json!({"session":"s"})),
            (serde_json::json!({"id":3,"op":"session","action":"send","node":"node","session":"s","message":"hello"}), "session.send", serde_json::json!({"accepted":true})),
            (serde_json::json!({"id":4,"op":"session","action":"read","node":"node","session":"s","since_seq":2,"max":5}), "session.read", serde_json::json!({"state":"idle","seq":2,"records":[],"questions":[]})),
            (serde_json::json!({"id":5,"op":"session","action":"answer","node":"node","session":"s","question":"q","value":"secret answer"}), "session.answer", serde_json::json!({"ok":true})),
            (serde_json::json!({"id":6,"op":"session","action":"close","node":"node","session":"s"}), "session.close", serde_json::json!({"ok":true})),
            (serde_json::json!({"id":7,"op":"session","action":"list","node":"node"}), "session.list", serde_json::json!({"code":"unsupported","message":"old client","ref":null})),
        ] {
            let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
            socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), client.next()).await.unwrap().unwrap() else { panic!("expected request") };
            assert_eq!(envelope.message.type_name(), kind);
            let response_kind = if request["id"] == 7 { "error".to_owned() } else { format!("{kind}.result") };
            client.send(&frame("reply", &response_kind, &envelope.id, payload.clone())).await.unwrap();
            let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
            let response: serde_json::Value = serde_json::from_str(&line).unwrap();
            if request["id"] == 7 {
                assert_eq!(response, serde_json::json!({"id":7,"ok":false,"error":{"code":"unsupported","message":"old client"}}));
            } else {
                assert_eq!(response, serde_json::json!({"id":request["id"],"ok":true,"result":payload}));
            }
        }
        let audits = store.list_audit().unwrap();
        let open = audits.iter().find(|a| a.action == "session.open").unwrap();
        assert_eq!(open.actor, "mcp");
        assert!(!open.params_json.contains("secret prompt"));
        assert!(open.params_json.contains("sha256"));
        assert!(!format!("{audits:?}").contains("secret answer"));
        let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        socket.write_all(b"{\"id\":8,\"op\":\"session\",\"action\":\"bad\",\"node\":\"node\"}\n").await.unwrap();
        let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["error"]["code"], "invalid");
        drop(client); server.shutdown().await;
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn operator_fs_stat() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        socket.write_all(b"{\"id\":1,\"op\":\"fs\",\"action\":\"stat\",\"node\":\"node\",\"path\":\"/tmp\"}\n").await.unwrap();
        let Event::Message(envelope) = client.next().await.unwrap() else { panic!("expected request") };
        assert_eq!(envelope.message.type_name(), "fs.stat");
        let stat = serde_json::json!({"kind":"file","size":3,"mtime_ms":42,"unix_mode":420,"readonly":false});
        client.send(&frame("stat-answer", "fs.stat.result", &envelope.id, stat.clone())).await.unwrap();
        let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), serde_json::json!({"id":1,"ok":true,"stat":stat}));
        drop(client); server.shutdown().await;
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn operator_refresh_and_stat_unsupported() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap(); wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        for (request, kind, response_kind, payload) in [
            (serde_json::json!({"id":1,"op":"inventory","node":"node","refresh":true}), "inventory.request", "inventory.report", serde_json::json!({"hostname":"new","os":"linux","os_version":"1","arch":"x","user":"u","cpu_cores":1,"ram_total_bytes":2,"disk_total_bytes":3,"ips":[],"tools":[]})),
            (serde_json::json!({"id":2,"op":"fs","action":"stat","node":"node","path":"/"}), "fs.stat", "error", serde_json::json!({"code":"unsupported","message":"old client","ref":null})),
        ] {
            let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
            socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), client.next()).await.unwrap().unwrap() else { panic!("expected request") };
            assert_eq!(envelope.message.type_name(), kind);
            client.send(&frame("reply", response_kind, &envelope.id, payload.clone())).await.unwrap();
            let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
            let response: serde_json::Value = serde_json::from_str(&line).unwrap();
            if kind == "inventory.request" {
                assert_eq!(response["inventory"], payload);
                assert!(response["updated_at"].as_i64().is_some());
                assert_eq!(serde_json::from_str::<serde_json::Value>(&store.get_node("node").unwrap().inventory_json.unwrap()).unwrap(), payload);
                assert_eq!(store.get_task(&envelope.id).unwrap().state, nova_core::storage::TaskState::Done);
            } else {
                assert_eq!(response, serde_json::json!({"id":2,"ok":false,"error":{"code":"unsupported","message":"old client"}}));
            }
        }
        drop(client); server.shutdown().await;
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn operator_refresh_timeout() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        server.set_inventory_timeout(Duration::from_millis(300));
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        socket.write_all(b"{\"id\":1,\"op\":\"inventory\",\"node\":\"node\",\"refresh\":true}\n").await.unwrap();
        let Event::Message(request) = client.next().await.unwrap() else { panic!("expected request") };
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), BufReader::new(socket).read_line(&mut line)).await.expect("refresh deadline").unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), serde_json::json!({"id":1,"ok":false,"error":{"code":"timeout","message":"no inventory report from node"}}));
        assert_eq!(store.get_task(&request.id).unwrap().state, Failed);
        assert!(!server.has_subscriber(&request.id));
        assert!(store.list_audit().unwrap().iter().any(|a| a.outcome == "failed" && a.params_json.contains(&request.id)));
        server.shutdown().await;
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn operator_child_refresh_and_shutdown() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let mut child = store.get_node("node").unwrap();
        child.id = "node/wsl".into(); child.parent_id = Some("node".into()); child.fingerprint = "child".into();
        store.insert_node(&child).unwrap();
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        for _ in 0..2 { client.next().await.unwrap(); }
        let payload = serde_json::json!({"hostname":"wsl","os":"linux","os_version":"1","arch":"x","user":"u","cpu_cores":1,"ram_total_bytes":2,"disk_total_bytes":3,"ips":[],"tools":[]});
        let report = |reference: Option<&str>| nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"report","node":"node/wsl","type":"inventory.report","ref":reference,"payload":payload}).to_string()).unwrap();
        client.send(&report(None)).await.unwrap();
        while store.get_node("node/wsl").unwrap().status != NodeStatus::Online { tokio::task::yield_now().await; }
        let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        socket.write_all(b"{\"id\":1,\"op\":\"inventory\",\"node\":\"node/wsl\",\"refresh\":true}\n").await.unwrap();
        let Event::Message(request) = client.next().await.unwrap() else { panic!("expected refresh") };
        client.send(&report(Some(&request.id))).await.unwrap();
        let mut reader = BufReader::new(socket); let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["inventory"], payload);
        assert_eq!(store.get_task(&request.id).unwrap().state, Done);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&store.get_node("node/wsl").unwrap().inventory_json.unwrap()).unwrap(), payload);
        reader.get_mut().write_all(b"{\"id\":2,\"op\":\"inventory\",\"node\":\"node/wsl\",\"refresh\":true}\n").await.unwrap();
        assert!(matches!(client.next().await.unwrap(), Event::Message(_)));
        tokio::time::timeout(Duration::from_secs(2), server.shutdown()).await.expect("shutdown during refresh");
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn operator_fs_list_and_read() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        for (request, expected_message, payload, expected) in [
            (serde_json::json!({"id":1,"op":"fs","action":"list","node":"node","path":"/tmp"}), "fs.list", serde_json::json!({"entries":[{"name":"x","kind":"file","size":3,"mtime_ms":42,"unix_mode":420}],"data":null,"seq":0,"last":true}), serde_json::json!({"id":1,"ok":true,"entries":[{"name":"first","kind":"file","size":1,"mtime":41},{"name":"x","kind":"file","size":3,"mtime":42}]})),
            (serde_json::json!({"id":2,"op":"fs","action":"read","node":"node","path":"/file","offset":7,"length":3}), "fs.read", serde_json::json!({"entries":null,"data":"AP8K","seq":0,"last":true}), serde_json::json!({"id":2,"ok":true,"data_base64":"AP8K"})),
        ] {
            let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
            socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let Event::Message(envelope) = client.next().await.unwrap() else { panic!("expected request") };
            assert_eq!(envelope.message.type_name(), expected_message);
            if expected_message == "fs.read" { assert_eq!(serde_json::to_value(&envelope.message).unwrap()["payload"], serde_json::json!({"path":"/file","offset":7,"length":3})); }
            if expected_message == "fs.read" {
                client.send(&frame("fs-part", "fs.result", &envelope.id, serde_json::json!({"entries":null,"data":"AA==","seq":0,"last":false}))).await.unwrap();
                client.send(&frame("fs-answer", "fs.result", &envelope.id, serde_json::json!({"entries":null,"data":"/wo=","seq":1,"last":true}))).await.unwrap();
            } else {
                client.send(&frame("fs-first", "fs.result", &envelope.id, serde_json::json!({"entries":[{"name":"first","kind":"file","size":1,"mtime_ms":41,"unix_mode":420}],"data":null,"seq":0,"last":false}))).await.unwrap();
                client.send(&frame("fs-answer", "fs.result", &envelope.id, payload)).await.unwrap();
            }
            let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), expected);
        }
        drop(client); server.shutdown().await;
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn operator_half_close_keeps_fs_and_exec_responses() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap(); wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        for (request, kind, payload, expected) in [
            (serde_json::json!({"id":1,"op":"fs","action":"list","node":"node","path":"/tmp"}), "fs.result", serde_json::json!({"entries":[],"data":null,"seq":0,"last":true}), serde_json::json!({"id":1,"ok":true,"entries":[]})),
            (serde_json::json!({"id":2,"op":"exec","node":"node","argv":["true"]}), "exec.result", serde_json::json!({"exit_code":0,"duration_ms":1,"truncated":false,"timed_out":false,"cancelled":false}), serde_json::json!({"id":2,"ok":true,"event":"exit","code":0,"timed_out":false,"cancelled":false})),
        ] {
            let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
            socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
            let Event::Message(envelope) = client.next().await.unwrap() else { panic!("expected request") };
            client.send(&frame("half-answer", kind, &envelope.id, payload)).await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            if kind == "exec.result" { reader.read_line(&mut line).await.unwrap(); assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["event"], "accepted"); line.clear(); }
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), expected);
        }
        drop(client); server.shutdown().await;
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn operator_fs_write_and_read() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let mut h = hello(); h.protocol_minor = 1;
        let (mut client, _) = dial.connect(&h, Some(1)).await.unwrap();
        gate.send(true).unwrap(); wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        let file = tmp.path().join("output");
        let path = file.to_str().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let handler = nova_client::Handler::new("node", tx);
        for (seq, data, last) in [(0, "aGVs", false), (1, "bG8=", true)] {
            let request = serde_json::json!({"id":1,"op":"fs","action":"write","node":"node","path":path,"transfer":"test-transfer","seq":seq,"data_base64":data,"last":last,"write_mode":"create"});
            let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
            socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let Event::Message(envelope) = client.next().await.unwrap() else { panic!("expected write") };
            assert_eq!(envelope.message.type_name(), "fs.write");
            handler.handle(envelope).await;
            client.send(&rx.recv().await.unwrap()).await.unwrap();
            let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        }
        let request = serde_json::json!({"id":2,"op":"fs","action":"read","node":"node","path":path,"offset":0,"length":5});
        let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        let Event::Message(envelope) = client.next().await.unwrap() else { panic!("expected read") };
        handler.handle(envelope).await; client.send(&rx.recv().await.unwrap()).await.unwrap();
        let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), serde_json::json!({"id":2,"ok":true,"data_base64":"aGVsbG8="}));
        drop(client); server.shutdown().await;
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn operator_fs_write_refuses_minor_zero() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap(); wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        for (id, transfer) in [(1, "minor-zero-1"), (2, "minor-zero-2")] {
            let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
            let request = serde_json::json!({"id":id,"op":"fs","action":"write","node":"node","path":"/file","transfer":transfer,"seq":0,"data_base64":"eA==","last":false,"write_mode":"create"});
            socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), serde_json::json!({"id":id,"ok":false,"error":{"code":"unsupported","message":"chunked writes require protocol minor 1"}}));
        }
        drop(client); server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn expired_queue_closes_subscriber() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, _dial, _gate, _) = gated_fixture().await;
        let (request, envelope) = dispatch_request("expiring", Some(1));
        let mut rx = server
            .dispatch(request, envelope)
            .await
            .unwrap()
            .subscriber
            .unwrap();
        assert_offline(&mut rx, "expiring", "task expired").await;
        assert_eq!(store.get_task("expiring").unwrap().state, Expired);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn disconnect_closes_interactive_but_keeps_queued_subscriber() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        wait_status(&store, NodeStatus::Online).await;
        let (request, envelope) = dispatch_request("interactive-close", None);
        let mut rx = server
            .dispatch(request, envelope)
            .await
            .unwrap()
            .subscriber
            .unwrap();
        loop {
            if let Event::Message(e) = client.next().await.unwrap() {
                if e.id == "interactive-close" {
                    break;
                }
            }
        }
        drop(client);
        assert_offline(&mut rx, "interactive-close", "node went offline").await;
        assert_eq!(store.get_task("interactive-close").unwrap().state, Running);
        let (request, envelope) = dispatch_request("still-queued", Some(60));
        let mut queued = server
            .dispatch(request, envelope)
            .await
            .unwrap()
            .subscriber
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(200), queued.recv())
                .await
                .is_err()
        );
        assert_eq!(store.get_task("still-queued").unwrap().state, Queued);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn slow_subscriber_receives_terminal() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        wait_status(&store, NodeStatus::Online).await;
        let (request, envelope) = dispatch_request("slow", None);
        let mut rx = server
            .dispatch(request, envelope)
            .await
            .unwrap()
            .subscriber
            .unwrap();
        for i in 0..100 {
            client
                .send(&frame(
                    &format!("chunk-{i}"),
                    "exec.stream",
                    "slow",
                    serde_json::json!({"stream":"stdout","chunk":"", "seq":i}),
                ))
                .await
                .unwrap();
        }
        client
            .send(&frame(
                "final",
                "exec.result",
                "slow",
                serde_json::json!({"exit_code":0,"duration_ms":1,"truncated":false}),
            ))
            .await
            .unwrap();
        while store.get_task("slow").unwrap().state == Running {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut terminal = false;
        while let Some(e) = rx.recv().await {
            terminal |= e.id == "final";
        }
        assert!(terminal);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn non_running_terminal_is_ignored() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (request, envelope) = dispatch_request("waiting", Some(60));
        let mut rx = server
            .dispatch(request, envelope)
            .await
            .unwrap()
            .subscriber
            .unwrap();
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        while store.get_task("waiting").unwrap().state != Running {
            tokio::task::yield_now().await;
        }
        store.requeue_task("waiting", now()).unwrap();
        client
            .send(&frame(
                "invalid",
                "exec.result",
                "waiting",
                serde_json::json!({"exit_code":0,"duration_ms":1,"truncated":false}),
            ))
            .await
            .unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err());
        assert_eq!(store.get_task("waiting").unwrap().state, Queued);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dispatch_backpressure_times_out_busy() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, _gate, _) = gated_fixture().await;
        let (_client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        for i in 0..63 {
            let (request, envelope) = dispatch_request(&format!("fill-{i}"), None);
            assert!(matches!(
                server.dispatch(request, envelope).await.unwrap().outcome,
                Dispatch::Deliver(_)
            ));
        }
        let (request, envelope) = dispatch_request("busy", Some(60));
        let result =
            tokio::time::timeout(Duration::from_secs(2), server.dispatch(request, envelope))
                .await
                .expect("dispatch must use the injected short deadline")
                .unwrap();
        assert!(matches!(
            result.outcome,
            Dispatch::Rejected {
                code: nova_proto::ErrorCode::Busy,
                ..
            }
        ));
        assert!(result.subscriber.is_none());
        assert_eq!(store.get_task("busy").unwrap().state, Failed);
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Online);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dispatch_backpressure_clears_and_delivers_result() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        for i in 0..63 {
            let (request, envelope) = dispatch_request(&format!("fill-{i}"), None);
            assert!(matches!(
                server.dispatch(request, envelope).await.unwrap().outcome,
                Dispatch::Deliver(_)
            ));
        }
        let (request, envelope) = dispatch_request("waiting", None);
        let release = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            gate.send(true).unwrap();
        };
        let (result, ()) = tokio::join!(server.dispatch(request, envelope), release);
        let result = result.unwrap();
        assert!(matches!(result.outcome, Dispatch::Deliver(_)));
        let mut subscriber = result.subscriber.unwrap();
        for _ in 0..66 {
            let Event::Message(e) = client.next().await.unwrap() else {
                panic!("expected request")
            };
            if e.id == "waiting" {
                client
                    .send(&frame(
                        "result",
                        "exec.result",
                        "waiting",
                        serde_json::json!({"exit_code":0,"duration_ms":1,"truncated":false}),
                    ))
                    .await
                    .unwrap();
                break;
            }
        }
        assert_eq!(subscriber.recv().await.unwrap().id, "result");
        assert!(subscriber.recv().await.is_none());
        assert_eq!(store.get_task("waiting").unwrap().state, Done);
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Online);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn probe_rollback() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (t, st, s, d, g, _) = gated_fixture().await;
        let mut receivers = Vec::new();
        for id in ["exec", "fs", "error"] {
            let (r, e) = dispatch_request(id, Some(60));
            receivers.push(s.dispatch(r, e).await.unwrap().subscriber.unwrap());
        }
        let (mut c, _) = d.connect(&hello(), Some(1)).await.unwrap();
        g.send(true).unwrap();
        for _ in 0..5 { c.next().await.unwrap(); }
        rusqlite::Connection::open(t.path().join("state/core.db")).unwrap().execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON audit_log WHEN NEW.action='task.result'
             BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;").unwrap();
        for ((id, kind, payload), mut rx) in [
            ("exec", "exec.result", serde_json::json!({"exit_code":0,"duration_ms":1,"truncated":false})),
            ("fs", "fs.result", serde_json::json!({"entries":null,"data":null,"seq":0,"last":true})),
            ("error", "error", serde_json::json!({"code":"denied","message":"no","ref":"error"})),
        ].into_iter().zip(receivers) {
            c.send(&frame("res", kind, id, payload)).await.unwrap();
            let e = rx.recv().await.expect("persistence error");
            assert_eq!(e.r#ref.as_deref(), Some(id));
            assert!(matches!(e.message, nova_proto::Message::Error(ref error) if error.code == nova_proto::ErrorCode::Internal && error.message.contains("audit unavailable")));
            assert!(rx.recv().await.is_none());
            let task = st.get_task(id).unwrap();
            assert_eq!(task.state, Running);
            assert_eq!(task.finished_at, None);
            assert_eq!(task.exit_code, None);
        }
        assert_eq!(st.list_audit().unwrap().iter().filter(|a| a.action == "task.result").count(), 0);
        s.shutdown().await;
    }).await.unwrap()
}

#[tokio::test]
async fn dispatch_subscribes_online_and_queued_results() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (request, envelope) = dispatch_request("rejected", None);
        let rejected = server.dispatch(request, envelope).await.unwrap();
        assert!(matches!(rejected.outcome, Dispatch::Rejected { code: nova_proto::ErrorCode::Offline, .. }));
        assert!(rejected.subscriber.is_none());
        assert!(store.get_task("rejected").is_err());
        let (request, envelope) = dispatch_request("queued", Some(60));
        let queued = server.dispatch(request, envelope).await.unwrap();
        assert!(matches!(queued.outcome, Dispatch::Queued(_)));
        let mut queued_rx = queued.subscriber.unwrap();
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        for id in ["task-1", "task-2", "queued"] {
            let Event::Message(e) = client.next().await.unwrap() else { panic!("expected request") };
            assert_eq!(e.id, id);
        }
        let send = |id: &str, kind: &str, reference: &str, payload: serde_json::Value| nova_proto::decode_frame(&serde_json::json!({"v":1,"id":id,"node":"node","type":kind,"ref":reference,"payload":payload}).to_string()).unwrap();
        let result = serde_json::json!({"exit_code":0,"signal":null,"duration_ms":1,"truncated":false});
        client.send(&send("queued-result", "exec.result", "queued", result.clone())).await.unwrap();
        assert_eq!(queued_rx.recv().await.unwrap().id, "queued-result");
        assert!(queued_rx.recv().await.is_none());
        assert_eq!(store.get_task("queued").unwrap().state, nova_core::storage::TaskState::Done);
        let (request, envelope) = dispatch_request("online", None);
        let dispatched = server.dispatch(request, envelope).await.unwrap();
        assert!(matches!(dispatched.outcome, Dispatch::Deliver(_)));
        let mut rx = dispatched.subscriber.unwrap();
        let Event::Message(e) = client.next().await.unwrap() else { panic!("expected request") };
        assert_eq!(e.id, "online");
        client.send(&send("chunk", "exec.stream", "online", serde_json::json!({"stream":"stdout","chunk":"", "seq":0}))).await.unwrap();
        client.send(&send("result", "exec.result", "online", result)).await.unwrap();
        assert_eq!(rx.recv().await.unwrap().id, "chunk");
        assert_eq!(rx.recv().await.unwrap().id, "result");
        assert!(rx.recv().await.is_none());
        assert_eq!(store.get_task("online").unwrap().state, nova_core::storage::TaskState::Done);
        drop(client);
        server.shutdown().await;
    }).await.unwrap();
}

fn attention_frame(node: &str, reference: Option<&str>) -> nova_proto::Envelope {
    nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"attention","node":node,"type":"attention.event","ref":reference,"payload":{"session":"s","kind":"needs_you","title":"t","cwd":"/tmp","since":42}}).to_string()).unwrap()
}

async fn attention_admission(child: bool, reference: bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        if child {
            let mut node = store.get_node("node").unwrap();
            node.id = "node/wsl".into(); node.parent_id = Some("node".into()); node.fingerprint = "child".into();
            store.insert_node(&node).unwrap();
        }
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        let mut subscriber = if reference {
            let (request, envelope) = dispatch_request("attention-task", None);
            let result = server.dispatch(request, envelope).await.unwrap();
            let _ = client.next().await.unwrap();
            result.subscriber
        } else { None };
        client.send(&attention_frame(if child { "node/wsl" } else { "node" }, reference.then_some("attention-task"))).await.unwrap();
        // A subsequent inventory is a processing barrier on the same connection.
        let inventory = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"barrier","node":"node","type":"inventory.report","ref":null,"payload":{"hostname":"h","os":"linux","os_version":"1","arch":"x","user":"u","cpu_cores":1,"ram_total_bytes":2,"disk_total_bytes":3,"ips":[],"tools":[]}}).to_string()).unwrap();
        client.send(&inventory).await.unwrap();
        while !store.list_audit().unwrap().iter().any(|a| a.action == "node.inventory") { tokio::task::yield_now().await; }
        assert!(!store.list_audit().unwrap().iter().any(|a| a.action == "child.refused"));
        let node = if child { "node/wsl" } else { "node" };
        let items = store.list_attention(true).unwrap();
        assert_eq!(items.len(), 1); assert_eq!(items[0].node, node); let item_id = items[0].id;
        let frame = |kind: &str, title: &str| nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"next","node":node,"type":"attention.event","payload":{"session":"s","kind":kind,"title":title,"cwd":"/tmp","since":43,"detail":"secret"}}).to_string()).unwrap();
        client.send(&frame("needs_you", "updated")).await.unwrap();
        client.send(&frame("cleared", "ignored")).await.unwrap();
        client.send(&frame("needs_you", "again")).await.unwrap();
        client.send(&frame("finished", "done")).await.unwrap();
        client.send(&inventory).await.unwrap();
        while store.list_audit().unwrap().iter().filter(|a| a.action == "node.inventory").count() < 2 { tokio::task::yield_now().await; }
        let all = store.list_attention(false).unwrap(); assert_eq!(all.len(), 3);
        let first = all.iter().find(|item| item.id == item_id).unwrap(); assert_eq!(first.title, "updated"); assert_eq!(first.resolution.as_deref(), Some("cleared"));
        assert_eq!(all.iter().filter(|item| item.kind == "needs_you" && item.resolution.as_deref() == Some("cleared")).count(), 2);
        assert_eq!(store.list_attention(true).unwrap()[0].kind, "finished");
        let audit = store.list_audit().unwrap(); assert_eq!(audit.iter().filter(|a| a.action == "attention.create").count(), 3); assert_eq!(audit.iter().filter(|a| a.action == "attention.resolve").count(), 2); assert!(!audit.iter().any(|a| a.params_json.contains("secret")));
        if let Some(rx) = &mut subscriber {
            assert!(tokio::time::timeout(Duration::from_millis(100), rx.recv()).await.is_err());
            assert_eq!(store.get_task("attention-task").unwrap().state, Running);
        }
        assert!(tokio::time::timeout(Duration::from_millis(100), client.next()).await.is_err());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn attention_failed_clears_needs_you() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap(); wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        client.send(&attention_frame("node", None)).await.unwrap();
        let failed = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"failure","node":"node","type":"attention.event","payload":{"session":"s","kind":"failed","title":"failed","cwd":"/tmp","since":43}}).to_string()).unwrap();
        client.send(&failed).await.unwrap();
        while !store.list_attention(true).unwrap().iter().any(|i| i.kind == "failed") { tokio::task::yield_now().await; }
        let all = store.list_attention(false).unwrap();
        let need = all.iter().find(|i| i.kind == "needs_you").unwrap();
        assert_eq!(need.resolution.as_deref(), Some("cleared")); assert!(need.resolved_at.is_some());
        assert_eq!(store.list_attention(true).unwrap().len(), 1);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn attention_repeat_updates_in_place_without_audit() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap(); wait_status(&store, NodeStatus::Online).await;
        for _ in 0..2 { client.next().await.unwrap(); }
        client.send(&attention_frame("node", None)).await.unwrap();
        while store.list_attention(true).unwrap().is_empty() { tokio::task::yield_now().await; }
        let first = store.list_attention(true).unwrap().remove(0);
        let audits_before = store.list_audit().unwrap().len();
        let updated = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"update","node":"node","type":"attention.event","payload":{"session":"s","kind":"needs_you","title":"new title","cwd":"/tmp","since":43,"detail":"new private detail","question_id":"new-question"}}).to_string()).unwrap();
        client.send(&updated).await.unwrap();
        while store.get_attention(first.id).unwrap().title != "new title" { tokio::task::yield_now().await; }
        let all = store.list_attention(true).unwrap(); assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, first.id); assert_eq!(all[0].title, "new title"); assert_eq!(all[0].detail.as_deref(), Some("new private detail")); assert_eq!(all[0].question_id.as_deref(), Some("new-question"));
        assert_eq!(store.list_audit().unwrap().len(), audits_before);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn attention_from_authorized_node() {
    attention_admission(false, false).await;
}
#[tokio::test]
async fn attention_from_child_node() {
    attention_admission(true, false).await;
}
#[tokio::test]
async fn attention_is_not_routed_to_task() {
    attention_admission(false, true).await;
}

#[cfg(unix)]
#[tokio::test]
async fn approve_announced_child_presence() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        for connected in [true, false] {
            let (tmp, store, server, dial, gate, _) = gated_fixture().await;
            let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
            gate.send(true).unwrap();
            wait_status(&store, NodeStatus::Online).await;
            let payload = serde_json::json!({"hostname":"wsl","os":"linux","os_version":"1","arch":"x","user":"u","cpu_cores":1,"ram_total_bytes":2,"disk_total_bytes":3,"ips":[],"tools":[]});
            let report = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"report","node":"node/wsl","type":"inventory.report","ref":null,"payload":payload}).to_string()).unwrap();
            client.send(&report).await.unwrap();
            while store.get_pending("node/wsl").is_err() { tokio::task::yield_now().await; }
            if !connected {
                drop(client);
                wait_status(&store, NodeStatus::Offline).await;
            }
            let socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
            let (read, mut write) = socket.into_split();
            let mut reader = BufReader::new(read);
            write.write_all(b"{\"id\":1,\"op\":\"node.approve\",\"node_id\":\"node/wsl\"}\n").await.unwrap();
            let mut line = String::new(); reader.read_line(&mut line).await.unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
            assert_eq!(store.get_node("node/wsl").unwrap().status, if connected { NodeStatus::Online } else { NodeStatus::Offline });
            if connected {
                write.write_all(b"{\"id\":2,\"op\":\"inventory\",\"node\":\"node/wsl\"}\n").await.unwrap();
                line.clear(); reader.read_line(&mut line).await.unwrap();
                assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["inventory"], payload);
            }
            server.shutdown().await;
        }
    }).await.unwrap();
}

#[tokio::test]
async fn corrupt_queued_child_is_audited() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let mut child = store.get_node("node").unwrap();
        child.id = "node/wsl".into(); child.parent_id = Some("node".into()); child.fingerprint = "child".into();
        store.insert_node(&child).unwrap();
        let (mut r, mut e) = dispatch_request("bad-child", Some(60));
        e.node = child.id.clone(); r.node_id = e.node.clone(); r.request_json = serde_json::to_string(&e).unwrap();
        assert!(matches!(server.dispatch(r, e).await.unwrap().outcome, Dispatch::Queued(_)));
        let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
        db.execute("UPDATE tasks SET request_json = '{' WHERE id = 'bad-child'", []).unwrap();
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        let report = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"report","node":"node/wsl","type":"inventory.report","ref":null,"payload":{"hostname":"wsl","os":"linux","os_version":"1","arch":"x","user":"u","cpu_cores":1,"ram_total_bytes":2,"disk_total_bytes":3,"ips":[],"tools":[]}}).to_string()).unwrap();
        client.send(&report).await.unwrap();
        while store.get_task("bad-child").unwrap().state != Failed { tokio::task::yield_now().await; }
        assert!(store.list_audit().unwrap().iter().any(|a| a.action == "task.undeliverable" && a.target_node.as_deref() == Some("node/wsl") && a.params_json.contains("malformed envelope")));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn replacement_with_never_reported_child() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let mut child = store.get_node("node").unwrap();
        child.id = "node/wsl".into();
        child.parent_id = Some("node".into());
        child.fingerprint = "child".into();
        store.insert_node(&child).unwrap();
        let (_first, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        let (mut second, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        let (r, e) = dispatch_request("replacement-check", None);
        assert!(matches!(
            server.dispatch(r, e).await.unwrap().outcome,
            Dispatch::Deliver(_)
        ));
        loop {
            if let Event::Message(e) = second.next().await.unwrap() {
                if e.id == "replacement-check" {
                    break;
                }
            }
        }
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Online);
        assert_eq!(store.get_node("node/wsl").unwrap().last_seen, None);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn revoke_child_closes_running_subscriber() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(10), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let mut child = store.get_node("node").unwrap();
        child.id = "node/wsl".into(); child.parent_id = Some("node".into()); child.fingerprint = "child".into();
        store.insert_node(&child).unwrap();
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        for _ in 0..2 { client.next().await.unwrap(); }
        let report = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"report","node":"node/wsl","type":"inventory.report","ref":null,"payload":{"hostname":"wsl","os":"linux","os_version":"1","arch":"x","user":"u","cpu_cores":1,"ram_total_bytes":2,"disk_total_bytes":3,"ips":[],"tools":[]}}).to_string()).unwrap();
        client.send(&report).await.unwrap();
        while store.get_node("node/wsl").unwrap().status != NodeStatus::Online { tokio::task::yield_now().await; }
        let (mut r, mut e) = dispatch_request("revoked-child", None);
        e.node = "node/wsl".into(); r.node_id = e.node.clone(); r.request_json = serde_json::to_string(&e).unwrap();
        let mut rx = server.dispatch(r, e).await.unwrap().subscriber.unwrap();
        assert!(matches!(client.next().await.unwrap(), Event::Message(_)));
        let socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        let (read, mut write) = socket.into_split();
        write.write_all(b"{\"id\":1,\"op\":\"node.revoke\",\"node_id\":\"node/wsl\"}\n").await.unwrap();
        let mut line = String::new(); BufReader::new(read).read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        assert_offline(&mut rx, "revoked-child", "node revoked").await;
        assert_eq!(store.get_task("revoked-child").unwrap().state, Failed);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn child_presence_is_reset_on_parent_replacement() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, _gate, handoff) = gated_fixture().await;
        let mut child = store.get_node("node").unwrap();
        child.id = "node/wsl".into();
        child.parent_id = Some("node".into());
        child.fingerprint = "child".into();
        store.insert_node(&child).unwrap();
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        let report = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"report","node":"node/wsl","type":"inventory.report","ref":null,"payload":{"hostname":"wsl","os":"linux","os_version":"1","arch":"x","user":"u","cpu_cores":1,"ram_total_bytes":2,"disk_total_bytes":3,"ips":[],"tools":[]}}).to_string()).unwrap();
        client.send(&report).await.unwrap();
        while store.get_node("node/wsl").unwrap().status != NodeStatus::Online { tokio::task::yield_now().await; }
        let (mut request, mut envelope) = dispatch_request("unwritten-child", Some(60));
        envelope.node = "node/wsl".into(); request.node_id = envelope.node.clone(); request.request_json = serde_json::to_string(&envelope).unwrap();
        assert!(matches!(server.dispatch(request, envelope).await.unwrap().outcome, Dispatch::Deliver(_)));
        let (_replacement, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        handoff.notified().await;
        assert_eq!(store.get_node("node/wsl").unwrap().status, NodeStatus::Offline);
        assert_eq!(store.get_task("unwritten-child").unwrap().state, Queued);
        drop(client);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn child_dispatch_and_queue() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let mut child = store.get_node("node").unwrap();
        child.id = "node/wsl".into();
        child.parent_id = Some("node".into());
        child.fingerprint = "child".into();
        store.insert_node(&child).unwrap();
        let request = |id: &str, ttl| {
            let (mut r, mut e) = dispatch_request(id, ttl);
            e.node = "node/wsl".into();
            r.node_id = e.node.clone();
            r.request_json = serde_json::to_string(&e).unwrap();
            (r, e)
        };
        let (r, e) = request("disconnected", None);
        assert!(matches!(server.dispatch(r, e).await.unwrap().outcome, Dispatch::Rejected { code: nova_proto::ErrorCode::Offline, .. }));
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        gate.send(true).unwrap();
        for _ in 0..2 { client.next().await.unwrap(); }
        let (r, e) = request("offline", None);
        assert!(matches!(server.dispatch(r, e).await.unwrap().outcome, Dispatch::Rejected { code: nova_proto::ErrorCode::Offline, .. }));
        let (r, e) = request("queued-child", Some(60));
        let mut queued = server.dispatch(r, e).await.unwrap();
        assert!(matches!(queued.outcome, Dispatch::Queued(_)));
        let inventory = serde_json::json!({"hostname":"wsl","os":"linux","os_version":"1","arch":"x86_64","user":"u","cpu_cores":1,"ram_total_bytes":2,"disk_total_bytes":3,"ips":[],"tools":[]});
        let report = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"inventory","node":"node/wsl","type":"inventory.report","ref":null,"payload":inventory}).to_string()).unwrap();
        client.send(&report).await.unwrap();
        let Event::Message(e) = client.next().await.unwrap() else { panic!("queued request") };
        assert_eq!((e.id.as_str(), e.node.as_str()), ("queued-child", "node/wsl"));
        let (r, e) = request("live-child", None);
        let mut live = server.dispatch(r, e).await.unwrap();
        assert!(matches!(live.outcome, Dispatch::Deliver(_)));
        let Event::Message(e) = client.next().await.unwrap() else { panic!("live request") };
        assert_eq!((e.id.as_str(), e.node.as_str()), ("live-child", "node/wsl"));
        for id in ["queued-child", "live-child"] {
            let result = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":format!("result-{id}"),"node":"node/wsl","type":"exec.result","ref":id,"payload":{"exit_code":0,"duration_ms":0,"truncated":false}}).to_string()).unwrap();
            client.send(&result).await.unwrap();
        }
        for (id, dispatch) in [("queued-child", &mut queued), ("live-child", &mut live)] {
            let rx = dispatch.subscriber.as_mut().unwrap();
            assert_eq!(rx.recv().await.unwrap().r#ref.as_deref(), Some(id));
            assert!(rx.recv().await.is_none());
            assert_eq!(store.get_task(id).unwrap().state, Done);
        }
        drop(client);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn approved_child_inbound_and_disconnect() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let mut child = store.get_node("node").unwrap();
        child.id = "node/wsl".into();
        child.parent_id = Some("node".into());
        child.fingerprint = "child".into();
        store.insert_node(&child).unwrap();
        let mut task = store.get_task("task-1").unwrap();
        task.id = "child-task".into();
        task.node_id = child.id.clone();
        task.state = Running;
        task.started_at = Some(now());
        store.insert_task(&task).unwrap();
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        wait_status(&store, NodeStatus::Online).await;
        let send = |id: &str, kind: &str, reference: Option<&str>, payload: serde_json::Value| {
            nova_proto::decode_frame(&serde_json::json!({"v":1,"id":id,"node":"node/wsl","type":kind,"ref":reference,"payload":payload}).to_string()).unwrap()
        };
        let inventory = serde_json::json!({"hostname":"wsl-host", "os":"linux", "os_version":"1", "arch":"x", "user":"u", "cpu_cores":1, "ram_total_bytes":2, "disk_total_bytes":3, "ips":[], "tools":[]});
        client.send(&send("inventory", "inventory.report", None, inventory.clone())).await.unwrap();
        while store.get_node("node/wsl").unwrap().status != NodeStatus::Online { tokio::time::sleep(Duration::from_millis(10)).await; }
        let child = store.get_node("node/wsl").unwrap();
        assert!(child.last_seen.is_some());
        assert_eq!(serde_json::from_str::<serde_json::Value>(&child.inventory_json.unwrap()).unwrap(), inventory);
        let result = serde_json::json!({"exit_code":0,"duration_ms":1,"truncated":false});
        client.send(&send("foreign", "exec.result", Some("task-1"), result.clone())).await.unwrap();
        client.send(&send("result", "exec.result", Some("child-task"), result)).await.unwrap();
        while store.get_task("child-task").unwrap().state == Running { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert_eq!(store.get_task("child-task").unwrap().state, Done);
        assert_eq!(store.get_task("task-1").unwrap().state, Running);
        assert!(store.list_audit().unwrap().iter().any(|a| a.action == "child.refused"));
        drop(client);
        while store.get_node("node/wsl").unwrap().status != NodeStatus::Offline { tokio::time::sleep(Duration::from_millis(10)).await; }
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn child_inventory_is_pending_and_other_messages_refused() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        let send = |id: &str, node: &str, kind: &str, reference: Option<&str>, payload: serde_json::Value| {
            nova_proto::decode_frame(&serde_json::json!({"v":1,"id":id,"node":node,"type":kind,"ref":reference,"payload":payload}).to_string()).unwrap()
        };
        let mut inventory = serde_json::json!({"hostname":"wsl-host", "os":"linux", "os_version":"1", "arch":"x", "user":"first", "cpu_cores":1, "ram_total_bytes":2, "disk_total_bytes":3, "ips":[], "tools":[]});
        client.send(&send("one", "node/wsl", "inventory.report", None, inventory.clone())).await.unwrap();
        while store.get_pending("node/wsl").is_err() { tokio::time::sleep(Duration::from_millis(10)).await; }
        let first = store.get_pending("node/wsl").unwrap();
        assert_eq!(first.parent_id.as_deref(), Some("node"));
        assert_eq!(first.fingerprint, "child:node/wsl");
        assert_eq!((&*first.name, &*first.os, &*first.user), ("wsl-host", "linux", "first"));
        inventory["user"] = "second".into();
        client.send(&send("two", "node/wsl", "inventory.report", None, inventory.clone())).await.unwrap();
        while store.get_pending("node/wsl").unwrap().user != "second" { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert_eq!(store.get_pending("node/wsl").unwrap().first_seen, first.first_seen);
        client.send(&send("nested", "node/wsl/nested", "inventory.report", None, inventory)).await.unwrap();
        client.send(&send("result", "node/wsl", "exec.result", Some("task-1"), serde_json::json!({"exit_code":0,"duration_ms":1,"truncated":false}))).await.unwrap();
        while store.list_audit().unwrap().iter().filter(|a| a.action == "child.refused").count() < 2 { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert!(store.get_pending("node/wsl/nested").is_err());
        assert_eq!(store.get_task("task-1").unwrap().state, Running);
        assert!(store.get_node("node").unwrap().inventory_json.is_none());
        assert_eq!(store.list_audit().unwrap().iter().filter(|a| a.action == "child.announce").count(), 1);
        drop(client);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn inbound_inventory_and_task_results() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let mut other = store.get_node("node").unwrap();
        other.id = "other".into();
        other.fingerprint = "other".into();
        store.insert_node(&other).unwrap();
        let mut foreign = store.get_task("task-1").unwrap();
        foreign.id = "foreign".into();
        foreign.node_id = "other".into();
        foreign.state = nova_core::storage::TaskState::Running;
        foreign.started_at = Some(now());
        store.insert_task(&foreign).unwrap();
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        let inventory = serde_json::json!({"hostname":"h", "os":"linux", "os_version":"1", "arch":"x", "user":"u", "cpu_cores":1, "ram_total_bytes":2, "disk_total_bytes":3, "ips":[], "tools":[]});
        let send = |id: &str, kind: &str, reference: Option<&str>, payload: serde_json::Value| {
            nova_proto::decode_frame(&serde_json::json!({"v":1,"id":id,"node":"node","type":kind,"ref":reference,"payload":payload}).to_string()).unwrap()
        };
        client.send(&send("inventory", "inventory.report", None, inventory.clone())).await.unwrap();
        let result = |exit| serde_json::json!({"exit_code":exit,"signal":null,"duration_ms":1,"truncated":false});
        client.send(&send("foreign-result", "exec.result", Some("foreign"), result(0))).await.unwrap();
        for (id, exit) in [("task-1", 0), ("task-2", 1)] {
            let Event::Message(request) = client.next().await.unwrap() else { panic!("expected request") };
            assert_eq!(request.id, id);
            client.send(&send(&format!("result-{id}"), "exec.result", Some(id), result(exit))).await.unwrap();
        }
        while store.get_task("task-2").unwrap().state == nova_core::storage::TaskState::Running {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(serde_json::from_str::<serde_json::Value>(&store.get_node("node").unwrap().inventory_json.unwrap()).unwrap(), inventory);
        assert_eq!(store.get_task("task-1").unwrap().state, nova_core::storage::TaskState::Done);
        assert_eq!(store.get_task("task-1").unwrap().exit_code, Some(0));
        assert_eq!(store.get_task("task-2").unwrap().state, nova_core::storage::TaskState::Failed);
        assert_eq!(store.get_task("task-2").unwrap().exit_code, Some(1));
        assert_eq!(store.get_task("foreign").unwrap().state, nova_core::storage::TaskState::Running);
        let audit = store.list_audit().unwrap();
        assert_eq!(audit.iter().filter(|a| a.action == "node.inventory").count(), 1);
        assert_eq!(audit.iter().filter(|a| a.action == "task.result").count(), 2);
        drop(client);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn inbound_final_fs_errors_and_ignored_chunks() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        for _ in 0..2 { assert!(matches!(client.next().await.unwrap(), Event::Message(_))); }
        let send = |id: &str, kind: &str, reference: &str, payload: serde_json::Value| {
            nova_proto::decode_frame(&serde_json::json!({"v":1,"id":id,"node":"node","type":kind,"ref":reference,"payload":payload}).to_string()).unwrap()
        };
        let fs = |last| serde_json::json!({"entries":null,"data":null,"seq":0,"last":last});
        client.send(&send("chunk", "fs.result", "task-1", fs(false))).await.unwrap();
        client.send(&send("stream", "exec.stream", "task-1", serde_json::json!({"stream":"stdout","chunk":"", "seq":0}))).await.unwrap();
        client.send(&send("unknown", "exec.result", "missing", serde_json::json!({"exit_code":0,"signal":null,"duration_ms":0,"truncated":false}))).await.unwrap();
        client.send(&send("final", "fs.result", "task-1", fs(true))).await.unwrap();
        client.send(&send("error", "error", "task-2", serde_json::json!({"code":"denied","message":"no","ref":"task-2"}))).await.unwrap();
        while store.get_task("task-2").unwrap().state == nova_core::storage::TaskState::Running { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert_eq!(store.get_task("task-1").unwrap().state, nova_core::storage::TaskState::Done);
        assert_eq!(store.get_task("task-2").unwrap().state, nova_core::storage::TaskState::Failed);
        let audit = store.list_audit().unwrap();
        let results: Vec<_> = audit.iter().filter(|a| a.action == "task.result").collect();
        assert_eq!(results.len(), 2);
        assert!(results.iter().any(|a| a.params_json.contains("denied")));
        drop(client);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn probe_failed_sub() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_t, st, s, d, _g, h) = gated_fixture().await;
        for i in 0..70 {
            let (r, _) = dispatch_request(&format!("q{i:02}"), Some(60));
            Runtime::new(&st).dispatch(r, now()).unwrap();
        }
        let (_a, _) = d.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&st, NodeStatus::Online).await;
        tokio::task::yield_now().await;
        let (r, e) = dispatch_request("interactive", None);
        let mut rx = s.dispatch(r, e).await.unwrap().subscriber.unwrap();
        let (b, _) = d.connect(&hello(), Some(1)).await.unwrap();
        drop(b);
        h.notified().await;
        wait_status(&st, NodeStatus::Offline).await;
        assert_eq!(st.get_task("interactive").unwrap().state, Failed);
        assert_offline(&mut rx, "interactive", "node went offline").await;
        s.shutdown().await;
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn probe_misbound() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (t, st, s, d, g, _) = gated_fixture().await;
        rusqlite::Connection::open(t.path().join("state/core.db")).unwrap().execute_batch(
            "UPDATE tasks SET request_json=(SELECT request_json FROM tasks WHERE id='task-2') WHERE id='task-1'",
        ).unwrap();
        let (mut c, _) = d.connect(&hello(), Some(1)).await.unwrap();
        g.send(true).unwrap();
        let Event::Message(e) = c.next().await.unwrap() else { panic!() };
        assert_eq!(e.id, "task-2");
        assert_eq!(st.get_task("task-1").unwrap().state, Failed);
        assert!(tokio::time::timeout(Duration::from_millis(200), c.next()).await.is_err());
        s.shutdown().await;
    }).await.unwrap()
}

#[tokio::test]
async fn corrupt_queued_request_fails_without_blocking_delivery() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _handoff) = gated_fixture().await;
        let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
        db.execute(
            "UPDATE tasks SET request_json = ?1 WHERE id = ?2",
            ["{", "task-1"],
        )
        .unwrap();
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        gate.send(true).unwrap();
        let Event::Message(envelope) = client.next().await.unwrap() else {
            panic!("expected queued request")
        };
        assert_eq!(envelope.id, "task-2");
        let audit = store
            .list_audit()
            .unwrap()
            .into_iter()
            .find(|a| a.action == "task.undeliverable")
            .unwrap();
        let params: serde_json::Value = serde_json::from_str(&audit.params_json).unwrap();
        assert_eq!(params["task"], "task-1");
        assert!(params["reason"]
            .as_str()
            .unwrap()
            .contains("malformed envelope"));
        assert_eq!(audit.outcome, "failed");
        assert_eq!(
            format!("{:?}", store.get_task("task-1").unwrap().state),
            "Failed"
        );
        assert_eq!(
            format!("{:?}", store.get_task("task-2").unwrap().state),
            "Running"
        );
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Online);
        drop(client);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn storage_failure_is_retryable_and_recovers() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, _gate, _handoff) = gated_fixture().await;
        let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
        db.execute_batch("ALTER TABLE certificates RENAME TO certificates_unavailable;")
            .unwrap();
        assert!(matches!(
            dial.connect(&hello(), Some(1)).await,
            Err(LinkError::NotEnrolled(_))
        ));
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Offline);
        db.execute_batch("ALTER TABLE certificates_unavailable RENAME TO certificates;")
            .unwrap();
        let (client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        drop(client);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn disconnect_requeues_unwritten_tasks() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, _gate, _handoff) = gated_fixture().await;
        let (client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        for id in ["task-1", "task-2"] {
            assert_eq!(
                format!("{:?}", store.get_task(id).unwrap().state),
                "Running"
            );
        }
        drop(client);
        wait_status(&store, NodeStatus::Offline).await;
        for id in ["task-1", "task-2"] {
            assert_eq!(format!("{:?}", store.get_task(id).unwrap().state), "Queued");
        }
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn replacement_hands_off_unwritten_tasks() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, handoff) = gated_fixture().await;
        let (client_a, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        let (mut client_b, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        handoff.notified().await;
        drop(client_a);
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Online);
        gate.send(true).unwrap();
        for id in ["task-1", "task-2"] {
            let Event::Message(envelope) = client_b.next().await.unwrap() else {
                panic!("expected queued request")
            };
            assert_eq!(envelope.id, id);
            assert_eq!(envelope.message.type_name(), "exec.request");
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(200), client_b.next())
                .await
                .is_err()
        );
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Online);
        for id in ["task-1", "task-2"] {
            assert_eq!(
                format!("{:?}", store.get_task(id).unwrap().state),
                "Running"
            );
        }
        drop(client_b);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn presence_and_certificate_refusals() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], now()).unwrap();
        let ca = Ca::load(&dir.join("ca")).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca
            .issue_client(&key.csr_der().unwrap(), "node", nova_pki::Role::Node, now())
            .unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store
            .insert_node(&Node {
                id: "node".into(),
                display_name: "node".into(),
                parent_id: None,
                os: "linux".into(),
                user: "u".into(),
                host: "h".into(),
                fingerprint: key.spki_fingerprint(),
                role: Role::Node,
                status: NodeStatus::Online,
                bound_at: now(),
                last_seen: None,
                client_version: None,
                inventory_json: None,
            })
            .unwrap();
        store
            .insert_certificate(&Certificate {
                serial: cert.serial.clone(),
                node_id: "node".into(),
                role: Role::Node,
                fingerprint: key.spki_fingerprint(),
                bundle_sent_at: Some(now()),
                not_before: cert.not_before,
                not_after: cert.not_after,
                revoked_at: None,
                revoke_reason: None,
            })
            .unwrap();
        let server = serve::start(Config {
            state_dir: dir,
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Offline);
        let request = serde_json::json!({"v": 1, "id": "task-1", "node": "node", "type": "exec.request", "ref": null, "payload": {"command": {"kind": "shell", "line": "echo queued"}, "env": {}, "stdin": false}});
        assert!(matches!(Runtime::new(&store).dispatch(DispatchRequest {
            task_id: "task-1".into(), node_id: "node".into(), kind: "exec.request".into(),
            request_json: request.to_string(), queue_ttl_secs: Some(60),
        }, now()).unwrap(), Dispatch::Queued(_)));
        let mut second = request.clone();
        second["id"] = "task-2".into();
        assert!(matches!(Runtime::new(&store).dispatch(DispatchRequest {
            task_id: "task-2".into(), node_id: "node".into(), kind: "exec.request".into(),
            request_json: second.to_string(), queue_ttl_secs: Some(60),
        }, now()).unwrap(), Dispatch::Queued(_)));
        let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let dial = Dialer::new(
            server.local_addr.to_string(),
            "127.0.0.1",
            Arc::new(tls),
            nova_link::Config::new("node"),
        );
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        let Event::Message(envelope) = client.next().await.unwrap() else { panic!("expected queued request") };
        assert_eq!(envelope.id, "task-1");
        assert_eq!(envelope.message.type_name(), "exec.request");
        let Event::Message(envelope) = client.next().await.unwrap() else { panic!("expected second queued request") };
        assert_eq!(envelope.id, "task-2");
        wait_status(&store, NodeStatus::Online).await;
        assert!(store
            .list_audit()
            .unwrap()
            .iter()
            .any(|a| a.action == "node.online"));
        drop(client);
        wait_status(&store, NodeStatus::Offline).await;
        assert!(store
            .list_audit()
            .unwrap()
            .iter()
            .any(|a| a.action == "node.offline"));
        store
            .revoke_certificate(&cert.serial, now(), "test")
            .unwrap();
        assert!(matches!(
            dial.connect(&hello(), Some(1)).await,
            Err(LinkError::Refused(_))
        ));
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Offline);
        let other_key = PkiKey::generate().unwrap();
        let other = ca
            .issue_client(
                &other_key.csr_der().unwrap(),
                "node",
                nova_pki::Role::Node,
                now(),
            )
            .unwrap();
        let tls =
            nova_pki::client_config(ca.cert_der(), vec![other.der.into()], &other_key).unwrap();
        let dial = Dialer::new(
            server.local_addr.to_string(),
            "127.0.0.1",
            Arc::new(tls),
            nova_link::Config::new("node"),
        );
        assert!(matches!(
            dial.connect(&hello(), Some(1)).await,
            Err(LinkError::NotEnrolled(_))
        ));
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Offline);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn operator_revoke_online_and_unknown() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, _gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        let serial = store.list_certificates("node").unwrap()[0].serial.clone();
        let socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        let (reader, mut writer) = socket.into_split();
        let mut lines = BufReader::new(reader).lines();
        let audits = store.list_audit().unwrap().len();
        writer.write_all(b"{\"id\":1,\"op\":\"node.revoke\",\"node_id\":\"missing\"}\n").await.unwrap();
        let response: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(response, serde_json::json!({"id":1,"ok":false,"error":{"code":"not_found","message":"unknown node missing"}}));
        assert_eq!(store.list_audit().unwrap().len(), audits);
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Online);
        assert_eq!(store.cert_status(&serial).unwrap(), nova_core::storage::CertStatus::Valid);
        writer.write_all(b"{\"id\":2,\"op\":\"node.revoke\",\"node_id\":\"node\"}\n").await.unwrap();
        let response: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(response, serde_json::json!({"id":2,"ok":true}));
        assert!(matches!(client.next().await, Err(_) | Ok(Event::Offline)));
        while store.get_task("task-1").unwrap().state == Running { tokio::task::yield_now().await; }
        assert_eq!(store.get_task("task-1").unwrap().state, Failed);
        assert_eq!(store.get_task("task-2").unwrap().state, Failed);
        assert!(!store.list_audit().unwrap().iter().any(|a| a.action == "task.requeued"));
        assert_eq!(store.get_node("node").unwrap().status, NodeStatus::Revoked);
        assert_eq!(store.cert_status(&serial).unwrap(), nova_core::storage::CertStatus::Revoked);
        assert!(store.list_audit().unwrap().iter().any(|a| a.action == "node.revoke" && a.target_node.as_deref() == Some("node") && a.outcome == "ok"));
        assert!(matches!(dial.connect(&hello(), Some(1)).await, Err(LinkError::Refused(_))));
        server.shutdown().await;
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn operator_exec_streams_result() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        gate.send(true).unwrap();
        for _ in 0..2 { assert!(matches!(client.next().await.unwrap(), Event::Message(_))); }
        let socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        let (reader, mut writer) = socket.into_split();
        let mut lines = BufReader::new(reader).lines();
        writer.write_all(b"{\"id\":42,\"op\":\"exec\",\"node\":\"node\",\"argv\":[\"sh\",\"-c\",\"echo out; echo err >&2; exit 3\"]}\n").await.unwrap();
        let accepted: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(accepted, serde_json::json!({"id":42,"event":"accepted"}));
        let Event::Message(request) = client.next().await.unwrap() else { panic!("expected exec") };
        let nova_proto::Message::ExecRequest(exec) = &request.message else { panic!("expected exec request") };
        let nova_proto::ExecCommand::Argv { program, args } = &exec.command else { panic!("expected argv") };
        let output = std::process::Command::new(program).args(args).output().unwrap();
        for (i, (kind, bytes)) in [("stdout", output.stdout), ("stderr", output.stderr)].into_iter().enumerate() {
            client.send(&frame(&format!("stream-{i}"), "exec.stream", &request.id, serde_json::json!({"stream":kind,"chunk":STANDARD.encode(bytes),"seq":i}))).await.unwrap();
        }
        client.send(&frame("result", "exec.result", &request.id, serde_json::json!({"exit_code":output.status.code(),"signal":null,"duration_ms":0,"truncated":false}))).await.unwrap();
        for expected in [serde_json::json!({"id":42,"event":"stdout","data":"out\n"}), serde_json::json!({"id":42,"event":"stderr","data":"err\n"}), serde_json::json!({"id":42,"ok":true,"event":"exit","code":3,"timed_out":false,"cancelled":false})] {
            let response: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(response, expected);
        }
        assert!(lines.next_line().await.unwrap().is_none());
        server.shutdown().await;
    }).await.unwrap();
}

fn add_child(store: &Store) {
    let mut child = store.get_node("node").unwrap();
    child.id = "node/wsl".into();
    child.parent_id = Some("node".into());
    child.fingerprint = "child".into();
    store.insert_node(&child).unwrap();
}

fn child_request(id: &str, ttl: Option<i64>) -> (DispatchRequest, nova_proto::Envelope) {
    let (mut request, mut envelope) = dispatch_request(id, ttl);
    envelope.node = "node/wsl".into();
    request.node_id = envelope.node.clone();
    request.request_json = serde_json::to_string(&envelope).unwrap();
    (request, envelope)
}

fn child_frame(
    id: &str,
    kind: &str,
    reference: Option<&str>,
    payload: serde_json::Value,
) -> nova_proto::Envelope {
    nova_proto::decode_frame(&serde_json::json!({"v":1,"id":id,"node":"node/wsl","type":kind,"ref":reference,"payload":payload}).to_string()).unwrap()
}

async fn child_online(client: &mut nova_link::Session, store: &Store) {
    client.send(&child_frame("child-inventory", "inventory.report", None, serde_json::json!({"hostname":"wsl","os":"linux","os_version":"1","arch":"x","user":"u","cpu_cores":1,"ram_total_bytes":2,"disk_total_bytes":3,"ips":[],"tools":[]}))).await.unwrap();
    while store.get_node("node/wsl").unwrap().status != NodeStatus::Online {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn child_busy_and_cancel_recover_under_child() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, _gate, _) = gated_fixture().await;
        add_child(&store);
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        child_online(&mut client, &store).await;
        fill(&server).await;
        let (r, e) = child_request("child-busy", Some(60));
        let result = tokio::time::timeout(Duration::from_secs(2), server.dispatch(r, e))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            result.outcome,
            Dispatch::Rejected {
                code: nova_proto::ErrorCode::Busy,
                ..
            }
        ));
        assert!(result.subscriber.is_none());
        assert_eq!(store.get_task("child-busy").unwrap().state, Failed);
        assert_eq!(
            store.get_node("node/wsl").unwrap().status,
            NodeStatus::Online
        );
        let (r, e) = child_request("child-cancel", Some(60));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), server.dispatch(r, e))
                .await
                .is_err()
        );
        assert_eq!(store.get_task("child-cancel").unwrap().state, Failed);
        assert!(!server.has_subscriber("child-cancel"));
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn child_revoked_and_unknown_parent_refused() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        add_child(&store);
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        gate.send(true).unwrap();
        for _ in 0..2 { client.next().await.unwrap(); }
        child_online(&mut client, &store).await;
        store.set_node_status("node/wsl", NodeStatus::Revoked).unwrap();
        let (r, e) = child_request("revoked-child", None);
        assert!(matches!(server.dispatch(r, e).await.unwrap().outcome, Dispatch::Rejected { code: nova_proto::ErrorCode::NotFound, .. }));
        assert!(store.get_task("revoked-child").is_err());
        // Construct an orphan that normal foreign-key checks prevent, to exercise fail-closed routing.
        let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
        db.execute_batch("PRAGMA foreign_keys=OFF; UPDATE nodes SET parent_id='missing', status='online' WHERE id='node/wsl';").unwrap();
        let (r, e) = child_request("orphan-child", None);
        assert!(matches!(server.dispatch(r, e).await.unwrap().outcome, Dispatch::Rejected { .. }));
        assert!(store.get_task("orphan-child").is_err());
        assert!(tokio::time::timeout(Duration::from_millis(200), client.next()).await.is_err());
        server.shutdown().await;
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn operator_exec_child_streams_result() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, dial, gate, _) = gated_fixture().await;
        add_child(&store);
        let (mut client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        gate.send(true).unwrap();
        for _ in 0..2 { client.next().await.unwrap(); }
        child_online(&mut client, &store).await;
        let socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        let (reader, mut writer) = socket.into_split();
        let mut lines = BufReader::new(reader).lines();
        writer.write_all(b"{\"id\":42,\"op\":\"exec\",\"node\":\"node/wsl\",\"argv\":[\"true\"]}\n").await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&lines.next_line().await.unwrap().unwrap()).unwrap(), serde_json::json!({"id":42,"event":"accepted"}));
        let Event::Message(request) = client.next().await.unwrap() else { panic!("expected exec") };
        assert_eq!(request.node, "node/wsl");
        assert_eq!(request.message.type_name(), "exec.request");
        client.send(&child_frame("chunk", "exec.stream", Some(&request.id), serde_json::json!({"stream":"stdout","chunk":"aGkK","seq":0}))).await.unwrap();
        client.send(&child_frame("result", "exec.result", Some(&request.id), serde_json::json!({"exit_code":3,"duration_ms":1,"truncated":false}))).await.unwrap();
        for expected in [serde_json::json!({"id":42,"event":"stdout","data":"hi\n"}), serde_json::json!({"id":42,"ok":true,"event":"exit","code":3,"timed_out":false,"cancelled":false})] {
            assert_eq!(serde_json::from_str::<serde_json::Value>(&lines.next_line().await.unwrap().unwrap()).unwrap(), expected);
        }
        assert!(lines.next_line().await.unwrap().is_none());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn replacement_delivers_child_after_online_report() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, dial, gate, handoff) = gated_fixture().await;
        add_child(&store);
        let (mut first, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        child_online(&mut first, &store).await;
        let (r, e) = child_request("replacement-child", Some(60));
        assert!(matches!(
            server.dispatch(r, e).await.unwrap().outcome,
            Dispatch::Deliver(_)
        ));
        let (mut replacement, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        handoff.notified().await;
        assert_eq!(store.get_task("replacement-child").unwrap().state, Queued);
        child_online(&mut replacement, &store).await;
        gate.send(true).unwrap();
        let mut found = false;
        for _ in 0..3 {
            let Event::Message(e) = replacement.next().await.unwrap() else {
                panic!("expected request")
            };
            if e.id == "replacement-child" {
                assert_eq!(e.node, "node/wsl");
                found = true;
            }
        }
        assert!(found);
        assert_eq!(store.get_task("replacement-child").unwrap().state, Running);
        server.shutdown().await;
    })
    .await
    .unwrap();
}

async fn fill(s: &serve::ServeHandle) {
    for i in 0..63 {
        let (r, e) = dispatch_request(&format!("b{i}"), None);
        assert!(matches!(
            s.dispatch(r, e).await.unwrap().outcome,
            Dispatch::Deliver(_)
        ));
    }
}

#[tokio::test]
async fn disconnect_reconnect_preserves_waiting_dispatch_subscriber() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_t, store, server, dial, gate, _) = gated_fixture().await;
        let (client, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&store, NodeStatus::Online).await;
        fill(&server).await;
        let (request, envelope) = dispatch_request("in-flight", None);
        let (dispatched, mut replacement) = {
        let future = server.dispatch(request, envelope);
        tokio::pin!(future);
        tokio::select! { biased; _ = &mut future => panic!("dispatch should wait"), _ = tokio::task::yield_now() => {} }
        drop(client);
        wait_status(&store, NodeStatus::Offline).await;
        let (replacement, _) = dial.connect(&hello(), Some(1)).await.unwrap();
        (future.await.unwrap(), replacement)
        };
        assert!(matches!(dispatched.outcome, Dispatch::Deliver(_)));
        let mut subscriber = dispatched.subscriber.unwrap();
        gate.send(true).unwrap();
        loop {
            let Event::Message(envelope) = replacement.next().await.unwrap() else { continue };
            if envelope.id == "in-flight" { break; }
        }
        replacement.send(&frame("actual-result", "exec.result", "in-flight", serde_json::json!({"exit_code":0,"duration_ms":1,"truncated":false}))).await.unwrap();
        assert_eq!(subscriber.recv().await.unwrap().id, "actual-result");
        assert!(subscriber.recv().await.is_none());
        assert_eq!(store.get_task("in-flight").unwrap().state, Done);
        drop(replacement);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn risk4_replace() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_t, st, s, d, g, _) = gated_fixture().await;
        let (_a, _) = d.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&st, NodeStatus::Online).await;
        fill(&s).await;
        let (r, e) = dispatch_request("race", Some(60));
        let (res, _b) = tokio::join!(biased; s.dispatch(r,e), async {
            let (b, _) = d.connect(&hello(), Some(1)).await.unwrap();
            g.send(true).unwrap();
            b
        });
        assert!(matches!(res.unwrap().outcome, Dispatch::Deliver(_)));
        s.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn risk4_cancel() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_t, st, s, d, _g, _) = gated_fixture().await;
        let (a, _) = d.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&st, NodeStatus::Online).await;
        fill(&s).await;
        let (r, e) = dispatch_request("cancel", Some(60));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), s.dispatch(r, e))
                .await
                .is_err()
        );
        assert_eq!(st.get_task("cancel").unwrap().state, Failed);
        assert!(!s.has_subscriber("cancel"));
        drop(a);
        wait_status(&st, NodeStatus::Offline).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_ne!(st.get_task("cancel").unwrap().state, Running);
        s.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn risk4_close() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_t, st, s, d, _g, _) = gated_fixture().await;
        let (a, _) = d.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&st, NodeStatus::Online).await;
        fill(&s).await;
        let (r, e) = dispatch_request("defer", Some(60));
        let (q, f) = dispatch_request("now", None);
        let (one, two, ()) =
            tokio::join!(biased; s.dispatch(r,e), s.dispatch(q,f), async { drop(a) });
        let (one, two) = (one.unwrap(), two.unwrap());
        assert!(matches!(one.outcome, Dispatch::Queued(_)));
        assert!(one.subscriber.is_some());
        assert!(matches!(
            two.outcome,
            Dispatch::Rejected {
                code: nova_proto::ErrorCode::Offline,
                ..
            }
        ));
        assert!(two.subscriber.is_none());
        assert_eq!(st.get_task("now").unwrap().state, Failed);
        s.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn risk4_duplicate() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_t, st, s, d, g, _) = gated_fixture().await;
        let (mut a, _) = d.connect(&hello(), Some(1)).await.unwrap();
        wait_status(&st, NodeStatus::Online).await;
        g.send(true).unwrap();
        let (r, e) = dispatch_request("dup", None);
        let mut rx = s.dispatch(r, e).await.unwrap().subscriber.unwrap();
        for i in 0..65 {
            a.send(&frame(
                &format!("c{i}"),
                "exec.stream",
                "dup",
                serde_json::json!({"stream":"stdout","chunk":"","seq":i}),
            ))
            .await
            .unwrap();
        }
        for id in ["first", "second"] {
            a.send(&frame(
                id,
                "error",
                "dup",
                serde_json::json!({"code":"denied","message":"no","ref":"dup"}),
            ))
            .await
            .unwrap();
        }
        while !rx.is_closed() {
            tokio::task::yield_now().await;
        }
        assert_eq!(rx.len(), 64);
        for _ in 0..63 {
            rx.recv().await.unwrap();
        }
        assert_eq!(rx.recv().await.unwrap().id, "first");
        assert!(rx.recv().await.is_none());
        assert_eq!(
            st.list_audit()
                .unwrap()
                .iter()
                .filter(|a| a.action == "task.result")
                .count(),
            1
        );
        s.shutdown().await;
    })
    .await
    .unwrap();
}
