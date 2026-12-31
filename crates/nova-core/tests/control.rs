use nova_core::{
    daemon::{
        init,
        serve::{self, Config},
    },
    storage::{Certificate, Node, NodeStatus, Role, Store},
};
use nova_link::{Dialer, Event};
use nova_pki::{Ca, PkiKey};
use nova_proto::{Capabilities, ControlAttentionList, Envelope, Hello, Message};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
#[path = "common/fake_bwrap.rs"]
mod fake_bwrap;

#[cfg(unix)]
#[tokio::test]
async fn operator_reports_sandbox_failure() {
    use std::{fs, os::unix::fs::PermissionsExt};
    const CHILD: &str = "NOVA_SANDBOX_STATUS_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "operator_reports_sandbox_failure", "--nocapture"]).env(CHILD, "1").output().unwrap();
        assert!(output.status.success(), "{} {}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    nova_core::brain::use_test_bwrap(tmp.path().join("missing-bwrap"));
    let env = nova_core::brain::BrainEnv::new(&dir);
    fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
    fs::write(env.launcher(), "#!/bin/sh\ntouch \"$HOME/launched\"\n").unwrap();
    fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let expected = "brain is not running: its sandbox (bubblewrap) is missing or failing; check the nova-core journal";
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let response = desktop_call(&dir.join("operator.sock"), serde_json::json!({"id":1,"op":"brain.ask","message":"hello"})).await;
            if response["error"]["message"] == expected { assert_eq!(response["error"]["code"], "unavailable"); break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(!env.root.join("launched").exists());
    server.shutdown().await;
}

fn node_desktop_request(id: &str, op: &str, args: serde_json::Value) -> Envelope {
    Envelope::new(id, "node-b", None, Message::NodeDesktopCall(nova_proto::NodeDesktopCall { call_id: id.into(), caller: "gentle-shell linux-1".into(), op: op.into(), args }))
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn late_desktop_is_announced_by_the_real_client() {
    use nova_client::desktop::{DesktopBackend, DesktopSessions, Fake, NoScreen};
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};

    tokio::time::timeout(Duration::from_secs(30), async {
        let (tmp, store, server, _control) = chat_fixture().await;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
        let key = Arc::new(PkiKey::generate().unwrap());
        let cert = ca.issue_client(&key.csr_der().unwrap(), "node", nova_pki::Role::Node, now).unwrap();
        store.insert_node(&Node {
            id: "node".into(), display_name: "node".into(), parent_id: None,
            os: "linux".into(), user: "u".into(), host: "h".into(),
            fingerprint: key.spki_fingerprint(), role: Role::Node, status: NodeStatus::Offline,
            bound_at: now, last_seen: None, client_version: None, inventory_json: None,
        }).unwrap();
        store.insert_certificate(&Certificate {
            serial: cert.serial.clone(), node_id: "node".into(), role: Role::Node,
            fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now),
            not_before: cert.not_before, not_after: cert.not_after,
            revoked_at: None, revoke_reason: None,
        }).unwrap();
        let credentials = nova_pair::BoundCredentials {
            node_id: "node".into(), role: "node".into(), ca_cert_der: ca.cert_der().to_vec(),
            ca_certs: vec![ca.cert_der().to_vec()],
            ca_certs_all: vec![ca.cert_der().to_vec()],
            core_addrs: vec![server.local_addr.to_string()], client_cert_chain: vec![cert.der], key,
        };
        let child_credentials = nova_pair::BoundCredentials {
            node_id: credentials.node_id.clone(), role: credentials.role.clone(),
            ca_cert_der: credentials.ca_cert_der.clone(), core_addrs: credentials.core_addrs.clone(),
            ca_certs: credentials.ca_certs.clone(),
            ca_certs_all: credentials.ca_certs_all.clone(),
            client_cert_chain: credentials.client_cert_chain.clone(), key: credentials.key.clone(),
        };
        let available = Arc::new(AtomicBool::new(false));
        let flag = available.clone();
        let fake = Fake::default();
        let backend = fake.clone();
        let desktop = DesktopSessions::with_factory(Box::new(NoScreen), Box::new(move || {
            if flag.load(Ordering::SeqCst) {
                Some(Box::new(backend.clone()) as Box<dyn DesktopBackend>)
            } else {
                None
            }
        }));
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve_with_desktop_for_test(
            credentials, nova_link::Config::new("node"), async { let _ = stopped.await; },
            desktop, Duration::from_millis(100), None,
        ));
        let path = tmp.path().join("state/operator.sock");
        while store.get_node("node").unwrap().status != NodeStatus::Online {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let open = || json!({"id":1,"op":"desktop","action":"open","node":"node"});
        let attention_before: Vec<_> = store.list_attention(true).unwrap().into_iter().map(|item| item.id).collect();
        let denied = desktop_call(&path, open()).await;
        assert_eq!(denied["error"]["code"], "no_screen");
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let socket = tokio::net::UnixStream::connect(&path).await.unwrap();
        let (reader, mut writer) = socket.into_split();
        let mut lines = BufReader::new(reader).lines();
        writer.write_all(b"{\"id\":42,\"op\":\"exec\",\"node\":\"node\",\"argv\":[\"sh\",\"-c\",\"printf started; sleep 2\"]}\n").await.unwrap();
        loop {
            let line: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if line["event"] == "stdout" { break; }
        }
        available.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(store.list_audit().unwrap().iter().filter(|e| e.action == "node.online").count(), 2);
        loop {
            let line: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if line["event"] == "exit" {
                assert_eq!(line["ok"], true);
                break;
            }
        }
        while store.list_audit().unwrap().iter().filter(|e| e.action == "node.online").count() < 3 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let attention_after: Vec<_> = store.list_attention(true).unwrap().into_iter().map(|item| item.id).collect();
        assert_eq!(attention_after, attention_before);
        let open_path = path.clone();
        let opened = tokio::spawn(async move { desktop_call(&open_path, open()).await });
        let request_id = loop {
            let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await;
            if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
        let result = opened.await.unwrap();
        assert_eq!(result["ok"], true, "{result}");
        let token = result["token"].as_str().unwrap().to_owned();
        fake.set_screen_missing(true);
        while store.list_audit().unwrap().iter().filter(|e| e.action == "node.online").count() < 4 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let list = desktop_call(&path, json!({"id":6,"op":"desktop","action":"list"})).await;
        assert!(list["sessions"].as_array().unwrap().is_empty(), "{list}");
        assert!(store.list_audit().unwrap().iter().any(|entry| {
            entry.action == "desktop.close"
                && serde_json::from_str::<serde_json::Value>(&entry.params_json)
                    .unwrap()["reason"] == "disconnected"
        }));
        let result = desktop_call(&path, json!({"id":4,"op":"desktop","action":"act","node":"node","token":token,"request":{"type":"desktop.type","payload":{"text":"hi"}}})).await;
        assert_eq!(result["ok"], false, "{result}");
        assert!(!fake.calls().contains(&"type:hi".to_owned()));
        let denied = desktop_call(&path, open()).await;
        assert_eq!(denied["error"]["code"], "no_screen");
        assert!(fake.calls().contains(&"release_all".to_owned()));
        fake.set_screen_missing(false);
        while store.list_audit().unwrap().iter().filter(|e| e.action == "node.online").count() < 5 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let old = desktop_call(&path, json!({"id":7,"op":"desktop","action":"act","node":"node","token":token,"request":{"type":"desktop.type","payload":{"text":"hi"}}})).await;
        assert_eq!(old["ok"], false, "{old}");
        assert!(!fake.calls().contains(&"type:hi".to_owned()));
        let open_path = path.clone();
        let reopened = tokio::spawn(async move { desktop_call(&open_path, open()).await });
        let request_id = loop {
            let list = desktop_call(&path, json!({"id":8,"op":"desktop","action":"list"})).await;
            if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(desktop_call(&path, json!({"id":9,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
        let reopened = reopened.await.unwrap();
        assert_eq!(reopened["ok"], true, "{reopened}");
        assert_eq!(desktop_call(&path, json!({"id":10,"op":"desktop","action":"close","node":"node","token":reopened["token"]})).await["ok"], true);
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
        while store.get_node("node").unwrap().status != NodeStatus::Offline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        store.insert_node(&Node {
            id: "node/wsl".into(), display_name: "child".into(), parent_id: Some("node".into()),
            os: "linux".into(), user: "u".into(), host: "h".into(), fingerprint: "child".into(),
            role: Role::Node, status: NodeStatus::Offline, bound_at: now,
            last_seen: None, client_version: None, inventory_json: None,
        }).unwrap();
        let inventory = nova_proto::InventoryReport {
            hostname: "host".into(), os: "linux".into(), os_version: "test".into(),
            arch: "test".into(), user: "u".into(), cpu_cores: 1, ram_total_bytes: 0,
            disk_total_bytes: 0, ips: vec![], tools: vec![],
        };
        let envelope = Envelope::new("inventory", "child", None, Message::InventoryReport(inventory));
        let line = nova_proto::encode_line(&envelope).unwrap();
        let child = nova_client::run::ChildConfig {
            name: "wsl".into(), program: "sh".into(),
            args: vec!["-c".into(), format!("printf '%s\\n' '{}'; exec cat >/dev/null", line.trim())],
        };
        let child_available = Arc::new(AtomicBool::new(false));
        let flag = child_available.clone();
        let child_fake = Fake::default();
        let desktop = DesktopSessions::with_factory(Box::new(NoScreen), Box::new(move || {
            if flag.load(Ordering::SeqCst) {
                Some(Box::new(child_fake.clone()) as Box<dyn DesktopBackend>)
            } else {
                None
            }
        }));
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve_with_desktop_for_test(
            child_credentials, nova_link::Config::new("node"), async { let _ = stopped.await; },
            desktop, Duration::from_millis(100), Some(child),
        ));
        while store.get_node("node/wsl").unwrap().status != NodeStatus::Online {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let online_count = store.list_audit().unwrap().iter().filter(|e| e.action == "node.online").count();
        child_available.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(store.list_audit().unwrap().iter().filter(|e| e.action == "node.online").count(), online_count);
        assert_eq!(desktop_call(&path, open()).await["error"]["code"], "no_screen");
        stop.send(()).unwrap();
        client.await.unwrap().unwrap();
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn node_desktop_nodes_are_read_only_and_filtered() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, _control) = chat_fixture().await;
        let mut caller = add_test_node(&tmp, &store, &server, "node-b", nova_proto::PROTOCOL_MINOR, false).await;
        let template = store.get_node("node-b").unwrap();
        for (id, status, inventory) in [
            ("win-desktop", NodeStatus::Offline, Some(json!({"os":"Windows","os_version":"11"}).to_string())),
            ("win-desktop/wsl", NodeStatus::Offline, None),
            ("revoked", NodeStatus::Revoked, None),
        ] {
            let mut node = template.clone();
            node.id = id.into(); node.status = status; node.inventory_json = inventory;
            if id.contains('/') { node.parent_id = Some("win-desktop".into()); }
            store.insert_node(&node).unwrap();
        }
        store.insert_pending(&nova_core::storage::PendingNode {
            id: "pending".into(), parent_id: None, name: "pending".into(), address: "pending".into(),
            pairing_endpoint: "pending".into(), inventory_json: None, os: "linux".into(), user: "agent".into(),
            fingerprint: "pending".into(), app: nova_core::storage::App::Client, role: None,
            source: nova_core::storage::PendingSource::Manual, first_seen: 1, expires_at: i64::MAX,
        }, 1).unwrap();
        let before = store.list_audit().unwrap().len();
        caller.send(&node_desktop_request("bad-nodes", "nodes", json!({"extra":true}))).await.unwrap();
        let invalid = loop { if let Event::Message(e) = caller.next().await.unwrap() {
            if let Message::NodeDesktopResult(r) = e.message { if r.call_id == "bad-nodes" { break r; } }
        }};
        assert_eq!(invalid.error.unwrap(), json!({"code":"invalid","message":"nodes requires empty arguments"}));
        caller.send(&node_desktop_request("nodes", "nodes", json!({}))).await.unwrap();
        let reply = loop { if let Event::Message(e) = caller.next().await.unwrap() {
            if let Message::NodeDesktopResult(r) = e.message { if r.call_id == "nodes" { break r; } }
            else { panic!("expected node desktop result"); }
        }};
        assert!(reply.ok);
        assert_eq!(reply.result.unwrap(), json!({"nodes":[
            {"id":"node-b","os":null,"online":true},
            {"id":"win-desktop","os":"Windows 11","online":false},
            {"id":"win-desktop/wsl","os":null,"online":false}
        ]}));
        assert_eq!(store.list_audit().unwrap().len(), before);
        let list = desktop_call(&tmp.path().join("state/operator.sock"), json!({"id":1,"op":"desktop","action":"list"})).await;
        assert!(list["pending"].as_array().unwrap().is_empty());
        assert!(list["sessions"].as_array().unwrap().is_empty());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn node_desktop_open_act_and_transport_rejects_answer() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut control, mut target) = session_fixture_screen().await;
        let mut caller = add_test_node(&tmp, &store, &server, "node-b", nova_proto::PROTOCOL_MINOR, false).await;
        caller.send(&node_desktop_request("open", "open", json!({"node":"node","controller":"gentle-shell linux-1 — check\ntest","actor":"operator","action":"answer"}))).await.unwrap();
        let request = loop { if let Event::Message(e) = control.next().await.unwrap() { if let Message::ControlDesktopRequest(r) = e.message { break r; } } };
        assert_eq!(request.controller, "node:node-b — gentle-shell linux-1 — checktest");
        caller.send(&node_desktop_request("bad", "answer", json!({"request_id":request.request_id,"accept":true}))).await.unwrap();
        let rejection = loop { if let Event::Message(e) = caller.next().await.unwrap() { if e.r#ref.as_deref() == Some("bad") { break e; } } };
        assert!(matches!(rejection.message, Message::Error(ref e) if e.code == nova_proto::ErrorCode::Invalid));
        let pending = desktop_call(&tmp.path().join("state/operator.sock"), json!({"id":1,"op":"desktop","action":"list"})).await;
        assert_eq!(pending["pending"][0]["request_id"], request.request_id);
        assert!(pending["sessions"].as_array().unwrap().is_empty());
        control.send(&Envelope::new("answer", "control", None, Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer { request_id:request.request_id, accept:true }))).await.unwrap();
        let opened = loop { if let Event::Message(e) = target.next().await.unwrap() { if let Message::DesktopOpen(ref open) = e.message { break (e.id.clone(), open.session.clone()); } } };
        target.send(&Envelope::new("open-ok", "node", Some(opened.0), Message::DesktopResult(nova_proto::DesktopResult { session:opened.1.clone(), ok:true }))).await.unwrap();
        let result = loop { if let Event::Message(e) = caller.next().await.unwrap() { if let Message::NodeDesktopResult(r) = e.message { if r.call_id == "open" { break r; } } } };
        assert!(result.ok);
        let token = result.result.unwrap()["token"].as_str().unwrap().to_owned();
        caller.send(&node_desktop_request("act", "act", json!({"node":"node","token":token,"request":{"type":"desktop.type","payload":{"text":"hi"}}}))).await.unwrap();
        let action = loop { if let Event::Message(e) = target.next().await.unwrap() { if matches!(e.message, Message::DesktopType(_)) { break e; } } };
        assert!(matches!(&action.message, Message::DesktopType(v) if v.text == "hi" && v.session == opened.1));
        target.send(&Envelope::new("act-ok", "node", Some(action.id), Message::DesktopResult(nova_proto::DesktopResult { session:opened.1, ok:true }))).await.unwrap();
        let result = loop { if let Event::Message(e) = caller.next().await.unwrap() { if let Message::NodeDesktopResult(r) = e.message { if r.call_id == "act" { break r; } } } };
        assert!(result.ok); assert_eq!(result.result.unwrap()["ok"], true);
        for action in ["desktop.request", "desktop.open", "desktop.act"] { assert!(store.list_audit().unwrap().iter().any(|e| e.action == action && e.actor == "node:node-b")); }
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn node_desktop_concurrency_is_bounded() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut control, _target) = session_fixture_screen().await;
        let mut caller = add_test_node(&tmp, &store, &server, "node-b", nova_proto::PROTOCOL_MINOR, false).await;
        caller.send(&node_desktop_request("open", "open", json!({"node":"node"}))).await.unwrap();
        let request = loop { if let Event::Message(e) = control.next().await.unwrap() { if let Message::ControlDesktopRequest(r) = e.message { break r; } } };
        let path = tmp.path().join("state/operator.sock");
        let queued = desktop_call(&path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await;
        let ticket = queued["ticket"].as_str().unwrap();
        for id in ["w1", "w2", "w3"] { caller.send(&node_desktop_request(id, "wait", json!({"ticket":ticket}))).await.unwrap(); }
        caller.send(&node_desktop_request("extra", "wait", json!({"ticket":ticket}))).await.unwrap();
        let result = loop { if let Event::Message(e) = caller.next().await.unwrap() { if let Message::NodeDesktopResult(r) = e.message { break r; } } };
        assert_eq!(result.call_id, "extra"); assert!(!result.ok); assert_eq!(result.error.unwrap()["code"], "busy");
        assert_eq!(desktop_call(&path, json!({"id":2,"op":"desktop","action":"answer","request_id":request.request_id,"accept":false})).await["ok"], true);
        let result = loop { if let Event::Message(e) = caller.next().await.unwrap() { if let Message::NodeDesktopResult(r) = e.message { if r.call_id == "open" { break r; } } } };
        assert_eq!(result.error.unwrap()["code"], "denied");
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn desktop_queue_promotes_and_wait_reports_denial() {
    use serde_json::json;
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    server.set_desktop_terminal_ttl_for_test(Duration::from_millis(300));
    let path = tmp.path().join("state/operator.sock");
    let first_path = path.clone();
    let first = tokio::spawn(async move { desktop_call(&first_path, json!({"id":1,"op":"desktop","action":"open","node":"node","controller":"first"})).await });
    let request_id = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; } };
    let queued = tokio::time::timeout(Duration::from_secs(3), desktop_call(&path, json!({"id":2,"op":"desktop","action":"open","node":"node","controller":"second"}))).await.unwrap();
    assert_eq!(queued["ok"], true);
    assert_eq!(queued["queued"], true);
    assert_eq!(queued["position"], 1);
    let ticket = queued["ticket"].as_str().unwrap().to_owned();
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":false})).await["ok"], true);
    assert_eq!(first.await.unwrap()["error"]["code"], "denied");
    let promoted = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if let Message::ControlDesktopRequest(r) = e.message { break r; } };
    let promoted_id = promoted.request_id;
    assert_eq!(promoted.controller, "second");
    assert!(store.list_attention(true).unwrap().iter().any(|item| item.session == format!("nova.desktop:{promoted_id}") && item.resolved_at.is_none()));
    assert_eq!(desktop_call(&path, json!({"id":4,"op":"desktop","action":"answer","request_id":promoted_id,"accept":false})).await["ok"], true);
    let result = desktop_call(&path, json!({"id":5,"op":"desktop","action":"wait","ticket":ticket})).await;
    assert_eq!(result["error"]["code"], "denied");
    assert_eq!(desktop_call(&path, json!({"id":5,"op":"desktop","action":"wait","ticket":ticket})).await, result);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(desktop_call(&path, json!({"id":5,"op":"desktop","action":"wait","ticket":ticket})).await["error"]["code"], "no_request");
    for action in ["desktop.enqueue", "desktop.promote"] { assert!(store.list_audit().unwrap().iter().any(|row| row.action == action)); }
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_denial_promotes_queued_open() {
    use serde_json::json;
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let first_path = path.clone();
    let first = tokio::spawn(async move { desktop_call(&first_path, json!({"id":1,"op":"desktop","action":"open","node":"node","controller":"first"})).await });
    let request_id = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; } };
    let queued = desktop_call(&path, json!({"id":2,"op":"desktop","action":"open","node":"node","controller":"second"})).await;
    assert!(queued["ticket"].is_string());
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":false})).await["ok"], true);
    assert_eq!(first.await.unwrap()["error"]["code"], "denied");
    let list = desktop_call(&path, json!({"id":4,"op":"desktop","action":"list"})).await;
    let promoted_id = list["pending"][0]["request_id"].as_u64().unwrap();
    assert!(store.list_attention(true).unwrap().iter().any(|item| item.session == format!("nova.desktop:{promoted_id}") && item.resolved_at.is_none()));
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_dequeue_and_stop_cancel_waiters() {
    use serde_json::json;
    for action in ["dequeue", "stop"] {
        let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
        let path = tmp.path().join("state/operator.sock");
        let first_path = path.clone();
        let first = tokio::spawn(async move { desktop_call(&first_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
        loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if matches!(e.message, Message::ControlDesktopRequest(_)) { break; } }
        let ticket = desktop_call(&path, json!({"id":2,"op":"desktop","action":"open","node":"node"})).await["ticket"].as_str().unwrap().to_owned();
        let wait_path = path.clone();
        let wait_ticket = ticket.clone();
        let wait = tokio::spawn(async move { desktop_call(&wait_path, json!({"id":3,"op":"desktop","action":"wait","ticket":wait_ticket})).await });
        let request = if action == "dequeue" { json!({"id":4,"op":"desktop","action":"dequeue","ticket":ticket}) } else { json!({"id":4,"op":"desktop","action":"stop","node":"node"}) };
        assert_eq!(desktop_call(&path, request).await, json!({"id":4,"ok":true}));
        assert_eq!(tokio::time::timeout(Duration::from_secs(3), wait).await.unwrap().unwrap(), json!({"id":3,"ok":false,"error":{"code":"cancelled","message":"desktop request cancelled"}}));
        assert!(desktop_call(&path, json!({"id":5,"op":"desktop","action":"list"})).await["queue"].as_array().unwrap().is_empty());
        if action == "dequeue" { assert!(store.list_audit().unwrap().iter().any(|row| row.action == "desktop.dequeue")); }
        server.shutdown().await;
        first.abort();
    }
}

#[tokio::test]
async fn control_dequeue_cancels_waiter_and_broadcasts_snapshot() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(15), async {
        let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
        let path = tmp.path().join("state/operator.sock");
        let first_path = path.clone();
        let first = tokio::spawn(async move { desktop_call(&first_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
        loop { if let Event::Message(e) = control.next().await.unwrap() { if matches!(e.message, Message::ControlDesktopRequest(_)) { break; } } }
        let queued = desktop_call(&path, json!({"id":2,"op":"desktop","action":"open","node":"node","controller":"second"})).await;
        let ticket = queued["ticket"].as_str().unwrap().to_owned();
        let snapshot = loop { if let Event::Message(e) = control.next().await.unwrap() { if let Message::ControlDesktopChanged(s) = e.message { if !s.queue.is_empty() { break s; } } } };
        assert_eq!(snapshot.queue[0].controller, "second");
        assert_eq!(snapshot.queue[0].node, "node");
        assert_eq!(snapshot.queue[0].position, 1);
        assert_ne!(snapshot.queue[0].queue_id.to_string(), ticket);
        control.send(&Envelope::new("dequeue", "control", None, Message::ControlDesktopDequeue(nova_proto::ControlDesktopDequeue { queue_id: snapshot.queue[0].queue_id }))).await.unwrap();
        let reply = loop { if let Event::Message(e) = control.next().await.unwrap() { if e.r#ref.as_deref() == Some("dequeue") { break e; } } };
        assert!(matches!(reply.message, Message::ControlDesktopChanged(ref s) if s.queue.is_empty()));
        let wait = desktop_call(&path, json!({"id":3,"op":"desktop","action":"wait","ticket":ticket})).await;
        assert_eq!(wait["error"]["code"], "cancelled");
        assert!(store.list_audit().unwrap().iter().any(|row| row.action == "desktop.dequeue" && row.actor == "control:control"));
        server.shutdown().await;
        first.abort();
    }).await.unwrap();
}

#[tokio::test]
async fn desktop_wait_reports_promoted_open_failure() {
    use serde_json::json;
    let (tmp, _store, server, mut control, mut node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let first_path = path.clone();
    let first = tokio::spawn(async move { desktop_call(&first_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
    let first_id = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; } };
    let ticket = desktop_call(&path, json!({"id":2,"op":"desktop","action":"open","node":"node"})).await["ticket"].as_str().unwrap().to_owned();
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":first_id,"accept":false})).await["ok"], true);
    assert_eq!(first.await.unwrap()["error"]["code"], "denied");
    let promoted_id = desktop_call(&path, json!({"id":8,"op":"desktop","action":"list"})).await["pending"][0]["request_id"].as_u64().unwrap();
    assert_eq!(desktop_call(&path, json!({"id":4,"op":"desktop","action":"answer","request_id":promoted_id,"accept":true})).await["ok"], true);
    let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
    let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
    node.send(&Envelope::new("bad-open", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session, ok: false }))).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), desktop_call(&path, json!({"id":5,"op":"desktop","action":"wait","ticket":ticket}))).await.unwrap();
    assert_eq!(result, json!({"id":5,"ok":false,"error":{"code":"internal","message":"invalid desktop open result"}}));
    server.shutdown().await;
}

async fn desktop_grant_expiry_case(collect: bool) {
    use serde_json::json;
    let (tmp, _store, server, mut control, mut node) = session_fixture_screen().await;
    server.set_desktop_grant_timeout_for_test(Duration::from_millis(300));
    let path = tmp.path().join("state/operator.sock");
    let first_path = path.clone();
    let first = tokio::spawn(async move { desktop_call(&first_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
    let first_id = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; } };
    let ticket = desktop_call(&path, json!({"id":2,"op":"desktop","action":"open","node":"node"})).await["ticket"].as_str().unwrap().to_owned();
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":first_id,"accept":false})).await["ok"], true);
    assert_eq!(first.await.unwrap()["error"]["code"], "denied");
    let promoted_id = desktop_call(&path, json!({"id":8,"op":"desktop","action":"list"})).await["pending"][0]["request_id"].as_u64().unwrap();
    assert_eq!(desktop_call(&path, json!({"id":4,"op":"desktop","action":"answer","request_id":promoted_id,"accept":true})).await["ok"], true);
    let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected open") };
    let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
    node.send(&Envelope::new("open-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session.clone(), ok: true }))).await.unwrap();
    if collect {
        let response = tokio::time::timeout(Duration::from_secs(3), desktop_call(&path, json!({"id":5,"op":"desktop","action":"wait","ticket":ticket}))).await.unwrap();
        assert_eq!(response["ok"], true);
        assert!(!response["token"].as_str().unwrap().is_empty());
        let token = response["token"].as_str().unwrap();
        let mut wrong = ticket.clone(); wrong.replace_range(0..1, if &wrong[0..1] == "0" { "1" } else { "0" });
        assert_eq!(desktop_call(&path, json!({"id":10,"op":"desktop","action":"wait","ticket":wrong})).await["error"]["code"], "no_request");
        assert_eq!(desktop_call(&path, json!({"id":6,"op":"desktop","action":"wait","ticket":ticket})).await["token"], token);
        assert!(tokio::time::timeout(Duration::from_millis(600), node.next()).await.is_err(), "collected session was closed before first action");
        assert_eq!(desktop_call(&path, json!({"id":11,"op":"desktop","action":"wait","ticket":ticket})).await["token"], token);
        let act_path = path.clone(); let token = token.to_owned();
        let act = tokio::spawn(async move { desktop_call(&act_path, json!({"id":9,"op":"desktop","action":"act","node":"node","token":token,"request":{"type":"desktop.type","payload":{"text":"hi"}}})).await });
        let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected action") };
        node.send(&Envelope::new("act-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session.clone(), ok: true }))).await.unwrap();
        assert_eq!(act.await.unwrap()["ok"], true);
        assert_eq!(desktop_call(&path, json!({"id":7,"op":"desktop","action":"wait","ticket":ticket})).await["error"]["code"], "no_request");
        assert!(tokio::time::timeout(Duration::from_millis(600), node.next()).await.is_err(), "collected session was closed");
    } else {
        let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected close") };
        let Message::DesktopClose(close) = envelope.message else { panic!("expected close") };
        assert_eq!(close.session, open.session);
        assert_eq!(close.reason, nova_proto::DesktopCloseReason::Done);
        node.send(&Envelope::new("close-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: close.session, ok: true }))).await.unwrap();
        assert_eq!(desktop_call(&path, json!({"id":5,"op":"desktop","action":"wait","ticket":ticket})).await["error"]["code"], "no_request");
        assert!(desktop_call(&path, json!({"id":6,"op":"desktop","action":"list"})).await["sessions"].as_array().unwrap().is_empty());
    }
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_uncollected_grant_expires() { desktop_grant_expiry_case(false).await; }

#[tokio::test]
async fn desktop_collected_grant_survives_expiry() { desktop_grant_expiry_case(true).await; }

#[tokio::test]
async fn desktop_wait_reports_position_at_deadline() {
    use serde_json::json;
    let (tmp, _store, server, mut control, _node) = session_fixture_screen().await;
    server.set_desktop_pending_for_test(Duration::from_secs(130));
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let path = tmp.path().join("state/operator.sock"); let mut first = tokio::net::UnixStream::connect(&path).await.unwrap();
    first.write_all(b"{\"id\":1,\"op\":\"desktop\",\"action\":\"open\",\"node\":\"node\"}\n").await.unwrap();
    loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if matches!(e.message, Message::ControlDesktopRequest(_)) { break; } }
    let queued = desktop_call(&path, json!({"id":2,"op":"desktop","action":"open","node":"node"})).await;
    let mut socket = tokio::net::UnixStream::connect(&path).await.unwrap();
    socket.write_all(format!("{}\n", json!({"id":3,"op":"desktop","action":"wait","ticket":queued["ticket"]})).as_bytes()).await.unwrap();
    let mut line = String::new(); tokio::time::timeout(Duration::from_secs(120), BufReader::new(socket).read_line(&mut line)).await.unwrap().unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), json!({"id":3,"ok":true,"queued":true,"position":1}));
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_pending_queue_survives_node_disconnect() {
    use serde_json::json;
    let (tmp, store, server, mut control, node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let first_path = path.clone();
    let first = tokio::spawn(async move {
        desktop_call(&first_path, json!({"id":1,"op":"desktop","action":"open",
            "node":"node"})).await
    });
    let request_id = loop {
        if let Event::Message(e) = control.next().await.unwrap() {
            if let Message::ControlDesktopRequest(request) = e.message {
                break request.request_id;
            }
        }
    };
    let queued = desktop_call(&path, json!({"id":2,"op":"desktop","action":"open",
        "node":"node"})).await;
    assert_eq!(queued["position"], 1);
    let before = desktop_call(&path, json!({"id":3,"op":"desktop","action":"list"})).await;
    drop(node);
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.get_node("node").unwrap().status != NodeStatus::Offline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let after = desktop_call(&path, json!({"id":3,"op":"desktop","action":"list"})).await;
    assert_eq!(after["pending"], before["pending"]);
    assert_eq!(after["queue"], before["queue"]);
    assert_eq!(after["pending"][0]["request_id"], request_id);
    assert!(!first.is_finished());
    first.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_second_open_is_queued() {
    use serde_json::json;
    let (tmp, _store, server, mut control, _node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let first_path = path.clone();
    let first = tokio::spawn(async move { desktop_call(&first_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
    loop {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue };
        if matches!(e.message, Message::ControlDesktopRequest(_)) { break; }
    }
    let queued = tokio::time::timeout(Duration::from_secs(3), desktop_call(&path, json!({"id":2,"op":"desktop","action":"open","node":"node"}))).await.unwrap();
    let ticket = queued["ticket"].as_str().unwrap().to_owned();
    assert_eq!(ticket.len(), 32); assert!(ticket.bytes().all(|b| b.is_ascii_hexdigit()));
    let list = desktop_call(&path, json!({"id":3,"op":"desktop","action":"list"})).await;
    assert!(list["queue"][0].get("ticket").is_none()); assert!(!list.to_string().contains(&ticket));
    assert_eq!(desktop_call(&path, json!({"id":4,"op":"desktop","action":"wait","ticket":"00000000000000000000000000000000"})).await["error"]["code"], "no_request");
    assert_eq!(queued, json!({"id":2,"ok":true,"queued":true,"ticket":ticket,"position":1}));
    server.shutdown().await;
    first.abort();
}

#[tokio::test]
async fn desktop_request_makes_a_notice() {
    use tokio::io::AsyncWriteExt;
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let mut operator = tokio::net::UnixStream::connect(&path).await.unwrap();
    let request = serde_json::json!({"id": 1, "op": "desktop", "action": "open", "node": "node",
        "controller": "tester"});
    operator.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let request_id = loop {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next())
            .await.unwrap().unwrap() else { continue };
        if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; }
    };
    let session = format!("nova.desktop:{request_id}");
    let rows: Vec<_> = store.list_attention(true).unwrap().into_iter()
        .filter(|item| item.session == session).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "needs_you");
    assert!(rows[0].detail.as_deref().unwrap_or(&rows[0].title)
        .contains("tester pide control remoto de node"));
    assert_eq!(desktop_call(&path, serde_json::json!({"id":2,"op":"desktop",
        "action":"answer","request_id":request_id,"accept":false})).await["ok"], true);
    assert!(store.get_attention(rows[0].id).unwrap().resolved_at.is_some());
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_startup_preserves_resolved_and_survives_cleanup_failure() {
    use serde_json::json;
    let (tmp, store, server, _control, _node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async { loop {
        let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await;
        if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }}).await.unwrap();
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":false})).await["ok"], true);
    assert_eq!(opened.await.unwrap()["error"]["code"], "denied");
    let resolved = store.list_attention(false).unwrap().into_iter().find(|item| item.session == format!("nova.desktop:{request_id}")).unwrap();
    assert!(resolved.resolved_at.is_some());
    server.shutdown().await;
    let before = store.list_audit().unwrap().iter().filter(|row| row.action == "attention.resolve").count();
    let clean_restart = serve::start(Config { state_dir: tmp.path().join("state"), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    assert_eq!(serde_json::to_value(store.get_attention(resolved.id).unwrap()).unwrap(), serde_json::to_value(&resolved).unwrap());
    assert_eq!(store.list_audit().unwrap().iter().filter(|row| row.action == "attention.resolve").count(), before);
    clean_restart.shutdown().await;
    let mut stale = resolved.clone(); stale.session = "nova.desktop:9999".into(); stale.resolved_at = None; stale.resolution = None;
    let (stale, _) = store.upsert_attention(&stale).unwrap();
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    db.execute_batch("CREATE TRIGGER reject_stale_cleanup BEFORE UPDATE ON attention WHEN NEW.resolved_at IS NOT NULL AND OLD.resolved_at IS NULL BEGIN SELECT RAISE(ABORT,'cleanup unavailable'); END;").unwrap();
    let restarted = serve::start(Config { state_dir: tmp.path().join("state"), listen: "127.0.0.1:0".parse().unwrap() }).await.expect("cleanup failure must not abort startup");
    assert_eq!(serde_json::to_value(store.get_attention(resolved.id).unwrap()).unwrap(), serde_json::to_value(resolved).unwrap());
    assert!(store.get_attention(stale.id).unwrap().resolved_at.is_none());
    assert_eq!(store.list_audit().unwrap().iter().filter(|row| row.action == "attention.resolve").count(), before);
    restarted.shutdown().await;
}

#[tokio::test]
async fn desktop_stale_attention_is_resolved_on_restart() {
    use serde_json::json;
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    use tokio::io::AsyncWriteExt;
    let mut socket = tokio::net::UnixStream::connect(&path).await.unwrap();
    socket.write_all(format!("{}\n", json!({"id":1,"op":"desktop","action":"open","node":"node","controller":"tester"})).as_bytes()).await.unwrap();
    loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if matches!(e.message, Message::ControlDesktopRequest(_)) { break; } }
    let pending = store.list_attention(true).unwrap().into_iter().find(|item| item.detail.as_deref() == Some("tester pide control remoto de node")).unwrap();
    server.shutdown().await;
    // Re-create the pending row left by an abrupt process loss, after the graceful shutdown removed it.
    let (stale, _) = store.upsert_attention(&pending).unwrap();
    let mut legacy = pending.clone(); legacy.session = "nova.desktop:999".into(); legacy.cwd.clear(); legacy.question_id = None; legacy.options = None;
    let (legacy, _) = store.upsert_attention(&legacy).unwrap();
    let mut unrelated = pending.clone(); unrelated.session = "nova.desktop:unrelated".into(); unrelated.cwd = "/real/session".into();
    let (unrelated, _) = store.upsert_attention(&unrelated).unwrap();
    let restarted = serve::start(Config { state_dir: tmp.path().join("state"), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    assert!(store.get_attention(stale.id).unwrap().resolved_at.is_some());
    assert!(store.get_attention(legacy.id).unwrap().resolved_at.is_some());
    assert!(store.get_attention(unrelated.id).unwrap().resolved_at.is_none());
    restarted.shutdown().await;
}

async fn trusted_brain_turn(server: &serve::ServeHandle, dir: &std::path::Path) -> (tokio::task::JoinHandle<()>, tokio::io::ReadHalf<tokio::io::DuplexStream>, tokio::io::WriteHalf<tokio::io::DuplexStream>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (stream, peer) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let socket = dir.join("operator.sock");
    let task = tokio::spawn(async move {
        let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        stream.write_all(b"{\"id\":1,\"op\":\"brain.ask\",\"message\":\"fixture\"}\n").await.unwrap();
        let mut line = String::new(); let _ = tokio::io::BufReader::new(stream).read_line(&mut line).await;
    });
    let (reader, writer) = tokio::io::split(peer);
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = String::new(); reader.read_line(&mut line).await.unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["type"], "prompt");
    (task, reader.into_inner(), writer)
}

#[tokio::test]
async fn brain_desktop_actor_and_label_cannot_impersonate_controller() {
    use serde_json::json;
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    let _trusted = trusted_brain_turn(&server, &tmp.path().join("state")).await;
    let path = tmp.path().join("state/brain/ipc/operator.sock");
    let open = tokio::spawn(async move {
        desktop_call(&path, json!({"id":1,"op":"desktop","action":"open","node":"node", "actor":"operator", "actor_kind":"control", "caller":"control", "controller_label":"control", "controller":"control"})).await
    });
    let request = loop {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue };
        if let Message::ControlDesktopRequest(request) = e.message { break request; }
    };
    assert_eq!(request.controller, "nova — control");
    let item = store.list_attention(true).unwrap().into_iter().find(|item| item.detail.as_deref() == Some("nova — control pide control remoto de node")).unwrap();
    let audit = store.list_audit().unwrap();
    let entry = audit.iter().find(|entry| entry.action == "desktop.request").unwrap();
    assert_eq!(entry.actor, "mcp");
    control.send(&Envelope::new("deny-spoof", "control", None, Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None, attention_id: item.id, value: "deny".into() }))).await.unwrap();
    let reply = loop {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue };
        if e.r#ref.as_deref() == Some("deny-spoof") { break e; }
    };
    assert!(matches!(reply.message, Message::ControlAttentionAnswerResult(ref result) if result.ok));
    assert_eq!(open.await.unwrap()["error"]["code"], "denied");
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_pending_attention_is_resolved_on_denial_stop_and_timeout() {
    use serde_json::json;
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    server.set_desktop_pending_for_test(Duration::from_millis(400));
    for action in ["deny", "stop", "timeout"] {
        let open_path = path.clone();
        let open = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node","controller":"tester"})).await });
        let request_id = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; } };
        let items = store.list_attention(true).unwrap();
        let item = items.iter().find(|item| item.detail.as_deref() == Some("tester pide control remoto de node")).expect("pending desktop attention");
        assert_eq!(item.node, "node"); assert_eq!(item.kind, "needs_you"); assert_eq!(item.question_id.as_deref(), Some("nova.desktop.request.v1"));
        let attention_id = item.id;
        if action == "deny" {
            control.send(&Envelope::new("attention-answer", "control", None, Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None, attention_id, value: "deny".into() }))).await.unwrap();
            let reply = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if e.r#ref.as_deref() == Some("attention-answer") { break e; } };
            assert!(matches!(reply.message, Message::ControlAttentionAnswerResult(ref r) if r.ok));
        } else if action == "stop" { assert_eq!(desktop_call(&path, json!({"id":2,"op":"desktop","action":"stop"})).await["ok"], true); }
        let result = open.await.unwrap();
        if action == "deny" { assert_eq!(result["error"]["code"], "denied"); assert!(!desktop_call(&path, json!({"id":3,"op":"desktop","action":"list"})).await["pending"].as_array().unwrap().iter().any(|item| item["request_id"] == request_id)); }
        assert!(store.get_attention(attention_id).unwrap().resolved_at.is_some(), "{action}");
    }
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn pending_email_brain_action_approval() {
    use nova_core::{brain::BrainEnv, daemon::email_ops::{self, NetworkFactory}};
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, BufReader};
    const CHILD: &str = "NOVA_PENDING_EMAIL_CONTROL_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let executable = tmp.path().join("control-test");
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        std::fs::write(tmp.path().join("nova"), "test executable placeholder").unwrap();
        let output = std::process::Command::new(executable)
            .args(["--exact", "pending_email_brain_action_approval", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr));
        return;
    }
    let (tmp, store, server, mut control) = chat_fixture_prepared(
        Duration::from_secs(60), nova_proto::PROTOCOL_MINOR, |dir| {
            let env = BrainEnv::new(dir);
            std::fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
            std::fs::write(env.launcher(), "#!/bin/sh\nwhile IFS= read -r line; do :; done\n").unwrap();
            std::fs::set_permissions(env.launcher(), std::fs::Permissions::from_mode(0o755)).unwrap();
            let runtime = env.root.join(".gentle-shell/runtime/engram-test");
            std::fs::create_dir_all(&runtime).unwrap();
            std::fs::write(runtime.join("engram"), "").unwrap();
        },
    ).await;
    let dir = tmp.path().join("state");
    let config = BrainEnv::new(&dir).root.join(".gentle-shell/agent/mcp.json");
    let token = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(bytes) = std::fs::read(&config) {
                let config: Value = serde_json::from_slice(&bytes).unwrap();
                if let Some(token) = config["mcpServers"]["nova"]["env"]["NOVA_BRAIN_TOKEN"].as_str() {
                    break token.to_owned();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let account = email_ops::request(&store, &dir, &NetworkFactory, &json!({
        "action":"accounts_create", "name":"Mail", "address":"a@b",
        "imap_host":"127.0.0.1", "imap_port":1, "imap_tls":"tls",
        "smtp_host":"127.0.0.1", "smtp_port":1, "smtp_tls":"tls",
        "username":"a", "password":"secret", "can_send":false
    }), "control:test", 1).await;
    assert_eq!(account["ok"], true, "{account}");
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "envía correo", None).await;
    let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    store.set_setting("approvals.device.control", "0").unwrap();
    let mut approver = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control-b", "1").unwrap();
    let socket = dir.join("brain/ipc/operator.sock");
    let mut request = json!({"id":1,"op":"email","action":"send_request",
        "brain_token":token,"account_id":account["account"]["id"],
        "to":["ana@example.com"],"subject":"Hola","body":"Texto"});
    let mut wrong = request.clone();
    wrong["brain_token"] = json!("wrong");
    assert_eq!(desktop_call(&socket, wrong).await["error"]["code"], "forbidden");
    assert!(store.list_pending_actions().unwrap().is_empty());
    request["hidden"] = json!("surprise");
    assert_eq!(desktop_call(&socket, request.clone()).await["ok"], false);
    assert!(store.list_pending_actions().unwrap().is_empty());
    request.as_object_mut().unwrap().remove("hidden");
    let reply = desktop_call(&socket, request.clone()).await;
    assert_eq!(reply, json!({"id":1,"ok":true,"pending_approval":true,
        "message":"Pendiente de tu aprobación en el móvil o en el PC. Todavía no se ha hecho."}));
    let rows = store.list_pending_actions().unwrap();
    assert_eq!(rows.len(), 1);
    let id = rows[0].attention_id;
    let detail = store.get_attention(id).unwrap().detail.unwrap();
    for text in ["Pedido desde", "«envía correo»", "ana@example.com", "Texto"] {
        assert!(detail.contains(text), "{detail}");
    }
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    let count = || db.query_row("SELECT count(*) FROM email_outbox", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count(), 0);
    for (peer, actor, reference, value, accepted) in [
        (&mut control, "control", "terminal-email", "Permitir", false),
        (&mut approver, "control-b", "approve-email", "Permitir", true),
    ] {
        peer.send(&Envelope::new(reference, actor, None,
            Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
                attention_id:id, value:value.into(),
            }))).await.unwrap();
        loop {
            let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), peer.next()).await.unwrap().unwrap() else { continue };
            if reply.r#ref.as_deref() == Some(reference) {
                assert_eq!(matches!(reply.message, Message::ControlAttentionAnswerResult(_)), accepted);
                break;
            }
        }
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.pending_action(id).unwrap().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(store.list_attention(true).unwrap().iter().any(|a| a.title.starts_with("No se pudo:")));
    assert_eq!(count(), 0);
    assert_eq!(desktop_call(&socket, request.clone()).await["pending_approval"], true);
    let rejected = store.list_pending_actions().unwrap()[0].attention_id;
    approver.send(&Envelope::new("reject-email", "control-b", None,
        Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
            attention_id:rejected, value:"Rechazar".into(),
        }))).await.unwrap();
    loop {
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), approver.next()).await.unwrap().unwrap() else { continue };
        if reply.r#ref.as_deref() == Some("reject-email") {
            assert!(matches!(reply.message, Message::ControlAttentionAnswerResult(_)));
            break;
        }
    }
    assert_eq!(store.get_attention(rejected).unwrap().resolution.as_deref(), Some("rejected"));
    assert!(store.list_pending_actions().unwrap().is_empty());
    assert_eq!(count(), 0);
    let _trusted = trusted_brain_turn(&server, &dir).await;
    assert_eq!(desktop_call(&socket, request).await["pending_approval"], Value::Null);
    assert!(store.list_pending_actions().unwrap().is_empty());
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn pending_action_control_approval_executes_original_once() {
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (tmp, store, server, mut control) = chat_fixture().await;
    let mut other = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control-b", "1").unwrap();
    let dir = tmp.path().join("state");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let vault = nova_core::secret_store::SecretStore::new(&store, &dir);
    vault.create("TOKEN", "private-value", vec![nova_core::secret_store::Destination::parse(&origin).unwrap()], "test", 1).unwrap();
    let body = "{\"entity_id\":\"automation.limit\"}";
    let request = json!({"id":1,"op":"http.request","method":"POST","url":format!("{origin}/api/services/automation/turn_off"),"headers":{"Authorization":"Bearer ${secret:TOKEN}"},"body":body});
    assert_eq!(desktop_call(&dir.join("brain/ipc/operator.sock"), request).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    let first = Envelope::new("allow-one", "control", None, Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None, attention_id:id, value:"Permitir".into() }));
    let second = Envelope::new("allow-two", "control-b", None, Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None, attention_id:id, value:"Permitir".into() }));
    let (first, second) = tokio::join!(control.send(&first), other.send(&second));
    first.unwrap();
    second.unwrap();
    let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    let mut received = Vec::new();
    let mut bytes = [0; 4096];
    while !received.ends_with(body.as_bytes()) {
        let n = peer.read(&mut bytes).await.unwrap();
        assert_ne!(n, 0);
        received.extend_from_slice(&bytes[..n]);
    }
    let received = String::from_utf8(received).unwrap().to_lowercase();
    assert!(received.starts_with("post /api/services/automation/turn_off http/1.1"));
    assert!(received.contains("authorization: bearer private-value"));
    peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    for (client, reference) in [(&mut control, "allow-one"), (&mut other, "allow-two")] {
        loop {
            let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), client.next()).await.unwrap().unwrap() else { continue };
            if reply.r#ref.as_deref() == Some(reference) { assert!(!format!("{reply:?}").contains("private-value")); break; }
        }
    }
    assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err());
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_pending_actions().unwrap().is_empty() { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(store.get_attention(id).unwrap().resolution.as_deref(), Some("allowed"));
    assert_eq!(store.list_audit().unwrap().iter().filter(|row| row.action == "action.executed").count(), 1);
    assert!(store.list_attention(true).unwrap().iter().any(|item| item.kind == "notice" && item.title.starts_with("Hecho:")));
    assert!(!std::fs::read(dir.join("core.db")).unwrap().windows(b"private-value".len()).any(|bytes| bytes == b"private-value"));
    assert!(!format!("{:?}", store.list_attention(false).unwrap()).contains("private-value"));
    assert!(!format!("{:?}", store.list_audit().unwrap()).contains("private-value"));
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn pending_action_refusal_expiry_revoke_and_server_error() {
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn answer(control: &mut nova_link::Session, id: i64, reference: &str, value: &str) -> Envelope {
        control.send(&Envelope::new(reference, "control", None, Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None, attention_id:id, value:value.into() }))).await.unwrap();
        loop {
            let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue };
            if reply.r#ref.as_deref() == Some(reference) { return reply; }
        }
    }
    let (tmp, store, server, mut control) = chat_fixture().await;
    let dir = tmp.path().join("state");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let dest = nova_core::secret_store::Destination::parse(&origin).unwrap();
    let vault = nova_core::secret_store::SecretStore::new(&store, &dir);
    vault.create("TOKEN", "private-value", vec![dest.clone()], "test", 1).unwrap();
    let make = |entity: &str| json!({"id":1,"op":"http.request","method":"POST","url":format!("{origin}/api/services/automation/turn_off"),"headers":{"Authorization":"${secret:TOKEN}"},"body":format!("{{\"entity_id\":\"automation.{entity}\"}}")});
    let socket = dir.join("brain/ipc/operator.sock");
    assert_eq!(desktop_call(&socket, make("deny")).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    store.set_setting("approvals.device.control", "0").unwrap();
    assert!(matches!(answer(&mut control,id,"terminal","Permitir").await.message, Message::Error(_)));
    assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    assert_eq!(desktop_call(&socket, json!({"id":2,"op":"attention","action":"dismiss","attention_id":id})).await["error"]["code"], "forbidden");
    store.set_setting("approvals.device.control", "1").unwrap();
    assert!(matches!(answer(&mut control,id,"deny","Rechazar").await.message, Message::ControlAttentionAnswerResult(_)));
    assert_eq!(store.get_attention(id).unwrap().resolution.as_deref(), Some("rejected"));
    assert!(store.list_pending_actions().unwrap().is_empty());
    assert_eq!(desktop_call(&socket, make("dismiss")).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    control.send(&Envelope::new("dismiss-action", "control", None, Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve { attention_id:id, note:None, dismiss:Some(true) }))).await.unwrap();
    loop { let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if reply.r#ref.as_deref()==Some("dismiss-action") { assert!(matches!(reply.message,Message::ControlAttentionResolveResult(_))); break; } }
    assert_eq!(store.get_attention(id).unwrap().resolution.as_deref(), Some("rejected"));
    assert!(store.list_pending_actions().unwrap().is_empty());
    assert_eq!(desktop_call(&socket, make("resolve")).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    assert_eq!(desktop_call(&dir.join("operator.sock"), json!({"id":3,"op":"attention","action":"resolve","attention_id":id})).await["ok"], true);
    assert_eq!(store.get_attention(id).unwrap().resolution.as_deref(), Some("rejected"));
    assert!(store.list_pending_actions().unwrap().is_empty());
    assert_eq!(desktop_call(&socket, make("expired")).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    rusqlite::Connection::open(dir.join("core.db")).unwrap().execute("UPDATE pending_actions SET expires_at=1 WHERE attention_id=?1", [id]).unwrap();
    assert!(matches!(answer(&mut control,id,"expired","Permitir").await.message, Message::Error(_)));
    assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    assert_eq!(desktop_call(&socket, make("revoked")).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap().iter().find(|row| row.attention_id != id).unwrap().attention_id;
    vault.update("TOKEN", None, Some(vec![]), "test", 2).unwrap();
    assert!(matches!(answer(&mut control,id,"revoked","Permitir").await.message, Message::ControlAttentionAnswerResult(_)));
    tokio::time::timeout(Duration::from_secs(3), async { while store.pending_action(id).unwrap().is_some() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    assert!(store.list_attention(true).unwrap().iter().any(|item| item.kind=="notice" && item.title.starts_with("No se pudo:")));
    assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err());
    vault.update("TOKEN", None, Some(vec![dest]), "test", 3).unwrap();
    assert_eq!(desktop_call(&socket, make("server_error")).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap().iter().find(|row| row.state=="pending" && row.expires_at>1).unwrap().attention_id;
    assert!(matches!(answer(&mut control,id,"server-error","Permitir").await.message, Message::ControlAttentionAnswerResult(_)));
    let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    let mut bytes=[0;4096]; peer.read(&mut bytes).await.unwrap();
    peer.write_all(b"HTTP/1.1 500 Error\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async { while store.pending_action(id).unwrap().is_some() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    assert!(store.list_attention(true).unwrap().iter().filter(|item| item.kind=="notice" && item.title.starts_with("No se pudo:")).count() >= 2);
    assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err());
    assert_eq!(desktop_call(&socket, make("unknown")).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap().iter().find(|row| row.state=="pending" && row.expires_at>1).unwrap().attention_id;
    assert!(matches!(answer(&mut control,id,"unknown","Permitir").await.message, Message::ControlAttentionAnswerResult(_)));
    let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    let mut received = Vec::new();
    while !received.ends_with(b"automation.unknown\"}") { let n = peer.read(&mut bytes).await.unwrap(); assert_ne!(n, 0); received.extend_from_slice(&bytes[..n]); }
    drop(peer);
    tokio::time::timeout(Duration::from_secs(3), async { while store.pending_action(id).unwrap().is_some() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    let notice = store.list_attention(true).unwrap().into_iter().find(|item| item.session == format!("nova.action.outcome.{id}")).unwrap();
    assert!(notice.title.starts_with("No se sabe si se completó: "), "{}", notice.title);
    assert_eq!(notice.detail.as_deref(), Some("Comprueba su estado antes de pedirlo otra vez."));
    assert!(store.list_audit().unwrap().iter().any(|row| row.action == "action.unknown" && row.outcome == "unknown" && row.params_json.contains(&format!("\"attention_id\":{id}"))));
    assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err());
    drop(listener);
    assert_eq!(desktop_call(&socket, make("refused")).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap().iter().find(|row| row.state=="pending" && row.expires_at>1).unwrap().attention_id;
    assert!(matches!(answer(&mut control,id,"refused","Permitir").await.message, Message::ControlAttentionAnswerResult(_)));
    tokio::time::timeout(Duration::from_secs(3), async { while store.pending_action(id).unwrap().is_some() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    assert!(store.list_attention(true).unwrap().iter().any(|item| item.session == format!("nova.action.outcome.{id}") && item.title.starts_with("No se pudo:")));
    server.shutdown().await;
}

#[tokio::test]
async fn node_cannot_approve_secret_proposal() {
    let (tmp,store,server,_control,mut node)=session_fixture().await; let dir=tmp.path().join("state");
    let _trusted = trusted_brain_turn(&server, &dir).await;
    let vault=nova_core::secret_store::SecretStore::new(&store,&dir); vault.create("TOKEN","private-value",vec![],"test",1).unwrap();
    let proposal=desktop_call(&dir.join("brain/ipc/operator.sock"),serde_json::json!({"id":1,"op":"secret.propose","kind":"destination","secret":"TOKEN","destination":"https://example.com","purpose":"Acceso"})).await;
    let id=proposal["attention_id"].as_i64().unwrap();
    node.send(&Envelope::new("deny-node","node",None,Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer{ following: vec![], values: None,attention_id:id,value:"Permitir".into()}))).await.unwrap();
    let Event::Message(reply)=tokio::time::timeout(Duration::from_secs(3),node.next()).await.unwrap().unwrap() else {panic!("expected refusal")};
    assert!(matches!(reply.message,Message::Error(_)),"{reply:?}"); assert!(store.get_attention(id).unwrap().resolved_at.is_none()); assert!(vault.get("TOKEN").unwrap().destinations.is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn secret_proposal_control_creates_exact_remote_server() {
    let (tmp,store,server,mut control)=chat_fixture().await; let dir=tmp.path().join("state");
    let _trusted = trusted_brain_turn(&server, &dir).await;
    let vault=nova_core::secret_store::SecretStore::new(&store,&dir);
    vault.create("TOKEN","private-value",vec![nova_core::secret_store::Destination::parse("https://old.example").unwrap()],"control:test",1).unwrap();
    let proposal=desktop_call(&dir.join("brain/ipc/operator.sock"),serde_json::json!({"id":1,"op":"secret.propose","kind":"mcp","name":"home","url":"https://example.com/mcp","headers":{"Authorization":"Bearer ${secret:TOKEN}"},"purpose":"Acceso"})).await;
    let id=proposal["attention_id"].as_i64().unwrap();
    control.send(&Envelope::new("approve-mcp","control",None,Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer{ following: vec![], values: None,attention_id:id,value:"Permitir".into()}))).await.unwrap();
    let reply=loop {let Event::Message(e)=tokio::time::timeout(Duration::from_secs(3),control.next()).await.unwrap().unwrap() else {continue}; if e.r#ref.as_deref()==Some("approve-mcp") {break e;}};
    assert!(matches!(reply.message,Message::ControlAttentionAnswerResult(ref r) if r.ok),"{reply:?}");
    let mcp=nova_core::storage::McpStore::new(&store,&dir); let servers=mcp.list().unwrap(); assert_eq!(servers.len(),1); assert_eq!(servers[0].name,"home"); assert_eq!(servers[0].url.as_deref(),Some("https://example.com/mcp")); assert!(servers[0].enabled);
    assert_eq!(mcp.resolved(&servers[0].id).unwrap().headers["Authorization"],"Bearer private-value");
    assert_eq!(vault.get("TOKEN").unwrap().destinations,vec![nova_core::secret_store::Destination::parse("https://example.com").unwrap(),nova_core::secret_store::Destination::parse("https://old.example").unwrap()]);
    assert!(!format!("{:?}",store.list_audit().unwrap()).contains("private-value"));
    server.shutdown().await;
}

#[tokio::test]
async fn secret_proposal_control_stale_pushes_and_edit() {
    use nova_proto::*; use serde_json::json;
    let (tmp,store,server,mut a,_node)=session_fixture().await; let mut b=second_control(&tmp,&store,&server).await; let dir=tmp.path().join("state");
    let _trusted = trusted_brain_turn(&server, &dir).await;
    let vault=nova_core::secret_store::SecretStore::new(&store,&dir); vault.create("TOKEN","private-value",vec![],"test",1).unwrap();
    a.send(&Envelope::new("bad-name","control",None,Message::ControlMcpUpsert(ControlMcpUpsert{server:json!({"name":"bad name","kind":"remote","url":"https://example.com"})}))).await.unwrap();
    loop {if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(8),a.next()).await.unwrap().unwrap() {if e.r#ref.as_deref()==Some("bad-name") {assert!(matches!(e.message,Message::ControlMcpResult(ref r) if !r.ok));break;}}}
    let proposal=|name:&str|json!({"id":1,"op":"secret.propose","kind":"mcp","name":name,"url":"https://example.com/mcp","headers":{"Authorization":"${secret:TOKEN}"},"purpose":"Acceso"});
    assert_eq!(desktop_call(&dir.join("brain/ipc/operator.sock"),proposal("bad name")).await["ok"],false);
    let stale=desktop_call(&dir.join("brain/ipc/operator.sock"),proposal("old")).await["attention_id"].as_i64().unwrap();
    vault.update("TOKEN",None,Some(vec![nova_core::secret_store::Destination::parse("https://other.example").unwrap()]),"test",2).unwrap();
    a.send(&Envelope::new("stale","control",None,Message::ControlAttentionAnswer(ControlAttentionAnswer{ following: vec![], values: None,attention_id:stale,value:"Permitir".into()}))).await.unwrap();
    loop {if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(8),a.next()).await.unwrap().unwrap() {if e.r#ref.as_deref()==Some("stale") {assert!(matches!(e.message,Message::Error(ref x) if x.message=="La propuesta ya no es válida porque algo ha cambiado. Pide a Nova que la repita."));break;}}}
    assert_eq!(store.get_attention(stale).unwrap().resolution.as_deref(),Some("stale"));
    let id=desktop_call(&dir.join("brain/ipc/operator.sock"),proposal("good-name")).await["attention_id"].as_i64().unwrap();
    a.send(&Envelope::new("allow","control",None,Message::ControlAttentionAnswer(ControlAttentionAnswer{ following: vec![], values: None,attention_id:id,value:"Permitir".into()}))).await.unwrap();
    loop {if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(8),a.next()).await.unwrap().unwrap() {if e.r#ref.as_deref()==Some("allow") {assert!(matches!(e.message,Message::ControlAttentionAnswerResult(ref r) if r.ok));break;}}}
    let (mut attention,mut secret,mut mcp)=(false,false,false);
    while !(attention && secret && mcp) {if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(8),b.next()).await.unwrap().unwrap() {match e.message {Message::ControlAttentionChanged(c) if c.resolved_ids.contains(&id)=>attention=true,Message::ControlSecretChanged(c) if c.secrets.iter().any(|s|s.name=="TOKEN" && s.used_by.contains(&"good-name".to_string()))=>secret=true,Message::ControlMcpChanged(c) if c.servers.iter().any(|s|s.name=="good-name")=>mcp=true,_=>{}}}}
    let server_id=nova_core::storage::McpStore::new(&store,&dir).list().unwrap()[0].id.clone();
    a.send(&Envelope::new("edit","control",None,Message::ControlMcpUpsert(ControlMcpUpsert{server:json!({"id":server_id,"description":"edited"})}))).await.unwrap();
    loop {if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(8),a.next()).await.unwrap().unwrap() {if e.r#ref.as_deref()==Some("edit") {assert!(matches!(e.message,Message::ControlMcpResult(ref r) if r.ok && r.server.as_ref().is_some_and(|s|s.description=="edited")));break;}}}
    server.shutdown().await;
}

#[tokio::test]
async fn old_control_is_told_to_update_for_secret_proposal() {
    let (tmp,store,server,mut control)=chat_fixture_with_minor(Duration::from_secs(3600),12).await; let dir=tmp.path().join("state");
    let _trusted = trusted_brain_turn(&server, &dir).await;
    let vault=nova_core::secret_store::SecretStore::new(&store,&dir); vault.create("TOKEN","private-value",vec![],"test",1).unwrap();
    let proposal=desktop_call(&dir.join("brain/ipc/operator.sock"),serde_json::json!({"id":1,"op":"secret.propose","kind":"destination","secret":"TOKEN","destination":"https://example.com","purpose":"Acceso"})).await;
    let id=proposal["attention_id"].as_i64().unwrap();
    control.send(&Envelope::new("old-answer","control",None,Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer{ following: vec![], values: None,attention_id:id,value:"Permitir".into()}))).await.unwrap();
    let reply=loop {let Event::Message(e)=tokio::time::timeout(Duration::from_secs(3),control.next()).await.unwrap().unwrap() else {continue}; if e.r#ref.as_deref()==Some("old-answer") {break e;}};
    assert!(matches!(reply.message,Message::Error(ref e) if e.message=="Actualiza Control para responder a esta propuesta"),"{reply:?}");
    assert!(store.get_attention(id).unwrap().resolved_at.is_none()); assert!(vault.get("TOKEN").unwrap().destinations.is_empty()); server.shutdown().await;
}

#[tokio::test]
async fn approvals_secret_answer_denied_device_stays_pending() {
    let (tmp, store, server, mut control) = chat_fixture().await;
    store.set_setting("approvals.device.control", "0").unwrap();
    let dir = tmp.path().join("state");
    let _trusted = trusted_brain_turn(&server, &dir).await;
    let vault = nova_core::secret_store::SecretStore::new(&store, &dir);
    vault.create("TOKEN", "private-value", vec![], "control:test", 1).unwrap();
    let proposal = desktop_call(&dir.join("brain/ipc/operator.sock"), serde_json::json!({"id":1,"op":"secret.propose","kind":"destination","secret":"TOKEN","destination":"https://example.com","purpose":"Acceso"})).await;
    let id = proposal["attention_id"].as_i64().unwrap();
    control.send(&Envelope::new("answer-denied", "control", None, Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None, attention_id:id, value:"Permitir".into() }))).await.unwrap();
    let reply = loop { let Event::Message(e)=tokio::time::timeout(Duration::from_secs(3),control.next()).await.unwrap().unwrap() else {continue}; if e.r#ref.as_deref()==Some("answer-denied") {break e;} };
    assert!(matches!(reply.message,Message::Error(ref error) if error.message=="Apruébalo en el móvil o en el PC"), "{reply:?}");
    assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    assert!(vault.get("TOKEN").unwrap().destinations.is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn skill_management_get_and_set() {
    use nova_proto::*;
    let (tmp, store, server, mut control) = chat_fixture().await;
    let dir = tmp.path().join("state");
    std::fs::create_dir_all(dir.join("brain/skills/weather")).unwrap();
    std::fs::write(dir.join("brain/skills/weather/SKILL.md"), "---\nname: \"weather\"\ndescription: \"Weather help\"\nmetadata:\n  author: nova\n---\n\nCheck the forecast.\n").unwrap();
    for (id, message) in [
        ("all", Message::ControlSkillsGet(ControlSkillsGet { name: None })),
        ("one", Message::ControlSkillsGet(ControlSkillsGet { name: Some("weather".into()) })),
        ("set", Message::ControlSkillSet(ControlSkillSet { name: "weather".into(), enabled: false })),
    ] {
        control.send(&Envelope::new(id, "control", None, message)).await.unwrap();
        let reply = loop { if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() { if e.r#ref.as_deref() == Some(id) { break e; } } };
        let Message::ControlSkillsResult(result) = reply.message else { panic!("{reply:?}") };
        assert_eq!(result.skills.len(), 1);
        assert_eq!(result.skills[0].instructions.as_deref(), if id == "one" { Some("Check the forecast.") } else { None });
        assert_eq!(result.skills[0].enabled, id != "set");
    }
    assert!(store.list_audit().unwrap().iter().any(|e| e.action == "skill.disabled"));
    server.shutdown().await;
}

fn skill_seed(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("brain/skills/weather/SKILL.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "---\nname: \"weather\"\ndescription: \"Weather help\"\nmetadata:\n  author: nova\n---\n\nCheck the forecast.\n").unwrap();
    path
}

#[tokio::test]
async fn skill_delete_and_invalid_requests() {
    use nova_proto::*;
    let (tmp, store, server, mut client) = chat_fixture().await;
    let file = skill_seed(&tmp.path().join("state"));
    let original = std::fs::read(&file).unwrap();
    let audit_before = store.list_audit().unwrap().len();
    for (id, message, code) in [
        ("missing-set", Message::ControlSkillSet(ControlSkillSet { name: "missing".into(), enabled: false }), ErrorCode::NotFound),
        ("missing-delete", Message::ControlSkillDelete(ControlSkillDelete { name: "missing".into() }), ErrorCode::NotFound),
        ("invalid-set", Message::ControlSkillSet(ControlSkillSet { name: "bad/name".into(), enabled: false }), ErrorCode::Invalid),
        ("invalid-delete", Message::ControlSkillDelete(ControlSkillDelete { name: "bad/name".into() }), ErrorCode::Invalid),
    ] {
        client.send(&Envelope::new(id, "control", None, message)).await.unwrap();
        let reply = voice_reply(&mut client, id).await;
        assert!(matches!(reply.message, Message::Error(ref e) if e.code == code), "{reply:?}");
        assert_eq!(std::fs::read(&file).unwrap(), original);
        assert_eq!(store.list_audit().unwrap().len(), audit_before);
    }
    client.send(&Envelope::new("missing-get", "control", None, Message::ControlSkillsGet(ControlSkillsGet { name: Some("missing".into()) }))).await.unwrap();
    assert!(matches!(voice_reply(&mut client, "missing-get").await.message, Message::ControlSkillsResult(r) if r.skills.is_empty()));
    client.send(&Envelope::new("delete", "control", None, Message::ControlSkillDelete(ControlSkillDelete { name: "weather".into() }))).await.unwrap();
    assert!(matches!(voice_reply(&mut client, "delete").await.message, Message::ControlSkillsResult(r) if r.skills.is_empty()));
    assert!(!file.exists());
    let audit = store.list_audit().unwrap();
    let entry = audit.iter().find(|e| e.action == "skill.deleted").unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&entry.params_json).unwrap(), serde_json::json!({"name":"weather"}));
    server.shutdown().await;
}

#[tokio::test]
async fn skill_non_approver_reads_but_cannot_change() {
    use nova_proto::*;
    let (tmp, store, server, mut client) = chat_fixture().await;
    let file = skill_seed(&tmp.path().join("state"));
    let original = std::fs::read(&file).unwrap();
    store.set_setting("approvals.device.control", "0").unwrap();
    let audit_before = store.list_audit().unwrap().len();
    client.send(&Envelope::new("read", "control", None, Message::ControlSkillsGet(ControlSkillsGet { name: Some("weather".into()) }))).await.unwrap();
    assert!(matches!(voice_reply(&mut client, "read").await.message, Message::ControlSkillsResult(r) if r.skills.len() == 1 && r.skills[0].instructions.as_deref() == Some("Check the forecast.")));
    for (id, message) in [
        ("set", Message::ControlSkillSet(ControlSkillSet { name: "weather".into(), enabled: false })),
        ("delete", Message::ControlSkillDelete(ControlSkillDelete { name: "weather".into() })),
    ] {
        client.send(&Envelope::new(id, "control", None, message)).await.unwrap();
        let reply = voice_reply(&mut client, id).await;
        assert!(matches!(reply.message, Message::Error(ref e) if e.code == ErrorCode::Unknown && e.message == "Apruébalo en el móvil o en el PC"), "{reply:?}");
        assert_eq!(std::fs::read(&file).unwrap(), original);
        assert!(!tmp.path().join("state/brain/skills-disabled/weather/SKILL.md").exists());
        assert_eq!(store.list_audit().unwrap().len(), audit_before);
    }
    server.shutdown().await;
}

#[tokio::test]
async fn skill_version_broadcast_noop_and_restart() {
    use nova_proto::*;
    let (tmp, store, server, mut client) = chat_fixture().await;
    let mut modern = second_control_with_minor(&tmp, &store, &server, 21).await;
    let mut old = named_control_with_minor(&tmp, &store, &server, "skill-old", 20).await;
    let file = skill_seed(&tmp.path().join("state"));
    let restart = server.brain_restart_observer_for_test();
    for (id, message) in [
        ("old-get", Message::ControlSkillsGet(ControlSkillsGet { name: None })),
        ("old-set", Message::ControlSkillSet(ControlSkillSet { name: "weather".into(), enabled: false })),
        ("old-delete", Message::ControlSkillDelete(ControlSkillDelete { name: "weather".into() })),
    ] {
        old.send(&Envelope::new(id, "skill-old", None, message)).await.unwrap();
        assert!(matches!(voice_reply(&mut old, id).await.message, Message::Error(e) if e.code == ErrorCode::Unsupported));
    }
    let before = store.list_audit().unwrap().len();
    client.send(&Envelope::new("noop", "control", None, Message::ControlSkillSet(ControlSkillSet { name: "weather".into(), enabled: true }))).await.unwrap();
    assert!(matches!(voice_reply(&mut client, "noop").await.message, Message::ControlSkillsResult(r) if r.skills.len() == 1 && r.skills[0].enabled));
    assert_eq!(store.list_audit().unwrap().len(), before);
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    assert!(tokio::time::timeout(Duration::from_millis(200), async { loop { if let Event::Message(e) = next_reply(&mut modern).await { if matches!(e.message, Message::ControlSkillsResult(_)) { break; } } } }).await.is_err());
    client.send(&Envelope::new("disable", "control", None, Message::ControlSkillSet(ControlSkillSet { name: "weather".into(), enabled: false }))).await.unwrap();
    let reply = voice_reply(&mut client, "disable").await;
    assert!(matches!(reply.message, Message::ControlSkillsResult(ref r) if r.skills.len() == 1 && !r.skills[0].enabled && r.skills[0].instructions.is_none()));
    let push = tokio::time::timeout(Duration::from_secs(3), async { loop { if let Event::Message(e) = next_reply(&mut modern).await { if matches!(e.message, Message::ControlSkillsResult(_)) { break e; } } } }).await.unwrap();
    assert_eq!(push.r#ref, None);
    assert_eq!(push.message, reply.message);
    assert!(tokio::time::timeout(Duration::from_millis(200), async { loop { if let Event::Message(e) = next_reply(&mut old).await { if matches!(e.message, Message::ControlSkillsResult(_)) { break; } } } }).await.is_err());
    tokio::time::timeout(Duration::from_secs(3), restart.notified()).await.expect("set restart");
    assert!(!file.exists());
    assert!(tmp.path().join("state/brain/skills-disabled/weather/SKILL.md").exists());
    let audit = store.list_audit().unwrap();
    let entry = audit.iter().find(|e| e.action == "skill.disabled").unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&entry.params_json).unwrap(), serde_json::json!({"name":"weather"}));
    server.shutdown().await;
}

#[tokio::test]
async fn skill_operator_list_with_and_without_name() {
    let (tmp, _store, server, _client) = chat_fixture().await;
    let dir = tmp.path().join("state");
    skill_seed(&dir);
    let socket = dir.join("operator.sock");
    let all = desktop_call(&socket, serde_json::json!({"id":1,"op":"skill.list"})).await;
    assert_eq!(all["ok"], true);
    assert_eq!(all["skills"], serde_json::json!([{"name":"weather","description":"Weather help","enabled":true}]));
    let one = desktop_call(&socket, serde_json::json!({"id":2,"op":"skill.list","name":"weather"})).await;
    assert_eq!(one["ok"], true);
    assert_eq!(one["skills"], serde_json::json!([{"name":"weather","description":"Weather help","enabled":true,"instructions":"Check the forecast."}]));
    let missing = desktop_call(&socket, serde_json::json!({"id":3,"op":"skill.list","name":"missing"})).await;
    assert_eq!(missing["skills"], serde_json::json!([]));
    server.shutdown().await;
}

#[tokio::test]
async fn backup_status_brain_reports_redacted_summary() {
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn call(path: &std::path::Path) -> (String, serde_json::Value) {
        let mut socket = tokio::net::UnixStream::connect(path).await.unwrap();
        socket.write_all(b"{\"id\":1,\"op\":\"backup.status\"}\n").await.unwrap();
        let mut raw = String::new();
        tokio::time::timeout(Duration::from_secs(3), BufReader::new(socket).read_line(&mut raw)).await.unwrap().unwrap();
        let value = serde_json::from_str(&raw).unwrap();
        (raw, value)
    }

    let (tmp, _store, server, _client) = chat_fixture().await;
    let dir = tmp.path().join("state");
    let _trusted = trusted_brain_turn(&server, &dir).await;
    let socket = dir.join("brain/ipc/operator.sock");
    let private_path = "/private/secret-location";
    let file = "nova-20231114-221320-auto.novabackup";
    let (raw, empty) = call(&socket).await;
    assert!(!raw.contains(private_path) && !raw.contains(file), "{raw}");
    let zone: chrono_tz::Tz = empty["time_zone"].as_str().unwrap().parse().expect("valid IANA time zone");
    let local = |timestamp| chrono::DateTime::from_timestamp(timestamp, 0).unwrap().with_timezone(&zone).format("%d/%m/%Y %H:%M %Z").to_string();
    assert_eq!(empty, json!({"id":1,"ok":true,"time_zone":zone.name(),"configured":false,"last_ok_at":null,"last_error_at":null,"last_error":null,"incomplete":false,"copies":0,"total_bytes":0}));

    let backups = dir.join("backups");
    std::fs::create_dir_all(&backups).unwrap();
    std::fs::write(backups.join("keys.json"), b"configured").unwrap();
    std::fs::write(backups.join(file), b"backup bytes").unwrap();
    let mut status = json!({
        "last_ok":{"at":1704067200,"file":file,"bytes":12,"automatic":true,"warnings":["incomplete:brain/root/work"]},
        "last_failure":{"at":1719792000,"automatic":true,"message":format!("failed at {private_path}")},
        "last_complete":null
    });
    std::fs::write(backups.join("status.json"), status.to_string()).unwrap();
    let (raw, populated) = call(&socket).await;
    assert!(!raw.contains(private_path) && !raw.contains(file), "{raw}");
    assert_eq!(populated, json!({"id":1,"ok":true,"time_zone":zone.name(),"configured":true,"last_ok_at":{"unix":1704067200,"local":local(1704067200)},"last_error_at":{"unix":1719792000,"local":local(1719792000)},"last_error":"No se pudo hacer la copia de seguridad.","incomplete":true,"copies":1,"total_bytes":12}));

    status["last_failure"]["at"] = json!(1704067199);
    std::fs::write(backups.join("status.json"), status.to_string()).unwrap();
    let (raw, older) = call(&socket).await;
    assert!(!raw.contains(private_path) && !raw.contains(file), "{raw}");
    assert_eq!(older, json!({"id":1,"ok":true,"time_zone":zone.name(),"configured":true,"last_ok_at":{"unix":1704067200,"local":local(1704067200)},"last_error_at":null,"last_error":null,"incomplete":true,"copies":1,"total_bytes":12}));
    server.shutdown().await;
}

#[tokio::test]
async fn skill_proposal_node_and_brain_cannot_answer() {
    let (tmp, store, server, _control, mut node)=session_fixture().await;
    let dir=tmp.path().join("state");
    let _trusted=trusted_brain_turn(&server,&dir).await;
    let socket=dir.join("brain/ipc/operator.sock");
    let proposal=desktop_call(&socket,serde_json::json!({"id":1,"op":"skill.propose","name":"weather","description":"Weather help","instructions":"Check the forecast.","reason":"Requested"})).await;
    let id=proposal["attention_id"].as_i64().unwrap();
    node.send(&Envelope::new("deny-node","node",None,Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer{following:vec![],values:None,attention_id:id,value:"Permitir".into()}))).await.unwrap();
    let Event::Message(reply)=tokio::time::timeout(Duration::from_secs(3),node.next()).await.unwrap().unwrap() else {panic!("expected refusal")};
    assert!(matches!(reply.message,Message::Error(_)),"{reply:?}");
    let brain=desktop_call(&socket,serde_json::json!({"id":2,"op":"attention","action":"resolve","attention_id":id})).await;
    assert_eq!(brain["ok"],false,"{brain}");
    assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    assert!(!dir.join("brain/skills/weather/SKILL.md").exists());
    server.shutdown().await;
}

#[tokio::test]
async fn skill_proposal_old_control_cannot_answer() {
    let (tmp,store,server,mut control)=chat_fixture_with_minor(Duration::from_secs(3600),12).await;
    let dir=tmp.path().join("state"); let _trusted=trusted_brain_turn(&server,&dir).await;
    let proposal=desktop_call(&dir.join("brain/ipc/operator.sock"),serde_json::json!({"id":1,"op":"skill.propose","name":"weather","description":"Weather help","instructions":"Check the forecast.","reason":"Requested"})).await;
    let id=proposal["attention_id"].as_i64().unwrap();
    control.send(&Envelope::new("old-skill","control",None,Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer{following:vec![],values:None,attention_id:id,value:"Permitir".into()}))).await.unwrap();
    let reply=loop {let Event::Message(e)=tokio::time::timeout(Duration::from_secs(3),control.next()).await.unwrap().unwrap() else {continue}; if e.r#ref.as_deref()==Some("old-skill") {break e;}};
    assert!(matches!(reply.message,Message::Error(ref e) if e.message=="Actualiza Control para responder a esta propuesta"),"{reply:?}");
    assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    assert!(!dir.join("brain/skills/weather/SKILL.md").exists()); server.shutdown().await;
}

#[tokio::test]
async fn skill_proposal_control_approves() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut control) = chat_fixture().await;
    let dir = tmp.path().join("state");
    let restart = server.brain_restart_observer_for_test();
    let (brain, fake) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(read, write));
    send_turn(&mut control, "skill-turn", None).await;
    turn_event(&mut control, nova_proto::ControlTurnEventKind::Started).await;
    let (read, mut write) = tokio::io::split(fake);
    let mut lines = BufReader::new(read).lines();
    let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(prompt["type"], "prompt");
    write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    let proposal = desktop_call(&dir.join("brain/ipc/operator.sock"), serde_json::json!({"id":1,"op":"skill.propose","name":"weather","description":"Weather help","instructions":"Check the forecast.","reason":"Requested"})).await;
    let id = proposal["attention_id"].as_i64().expect("proposal attention");
    control.send(&Envelope::new("approve-skill", "control", None, Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None, attention_id:id, value:"Permitir".into() }))).await.unwrap();
    let reply = loop { let Event::Message(e)=tokio::time::timeout(Duration::from_secs(3),control.next()).await.unwrap().unwrap() else {continue}; if e.r#ref.as_deref()==Some("approve-skill") {break e;} };
    assert!(matches!(reply.message,Message::ControlAttentionAnswerResult(ref r) if r.ok), "{reply:?}");
    assert!(std::fs::read_to_string(dir.join("brain/skills/weather/SKILL.md")).unwrap().contains("Check the forecast."));
    assert_eq!(store.get_attention(id).unwrap().resolution.as_deref(),Some("allowed"));
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err(), "restart must wait for the running turn");
    write.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
    let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), restart.notified()).await.expect("approved skill restart");
    server.shutdown().await;
}

#[tokio::test]
async fn secret_proposal_control_approves_destination() {
    let (tmp, store, server, mut control) = chat_fixture().await;
    let dir = tmp.path().join("state");
    let _trusted = trusted_brain_turn(&server, &dir).await;
    let vault = nova_core::secret_store::SecretStore::new(&store, &dir);
    vault.create("TOKEN", "private-value", vec![], "control:test", 1).unwrap();
    let proposal = desktop_call(&dir.join("brain/ipc/operator.sock"), serde_json::json!({"id":1,"op":"secret.propose","kind":"destination","secret":"TOKEN","destination":"https://example.com","purpose":"Acceso"})).await;
    let id = proposal["attention_id"].as_i64().unwrap();
    control.send(&Envelope::new("answer-proposal", "control", None, Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None, attention_id:id, value:"Permitir".into() }))).await.unwrap();
    let reply = loop { let Event::Message(e)=tokio::time::timeout(Duration::from_secs(3),control.next()).await.unwrap().unwrap() else {continue}; if e.r#ref.as_deref()==Some("answer-proposal") {break e;} };
    assert!(matches!(reply.message,Message::ControlAttentionAnswerResult(ref r) if r.ok), "{reply:?}");
    assert_eq!(vault.get("TOKEN").unwrap().destinations, vec![nova_core::secret_store::Destination::parse("https://example.com").unwrap()]);
    assert_eq!(store.get_attention(id).unwrap().resolution.as_deref(),Some("allowed"));
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_attention_answers() {
    use serde_json::json;
    for (value, accept) in [("Permitir", true), ("Rechazar", false), ("hazlo", true), ("yes", true), ("Y", true), ("allow", true), ("accept", true), ("OK", true), ("no", false), ("N", false), ("deny", false), ("reject", false)] {
        let (tmp, store, server, mut control, mut node) = session_fixture_screen().await;
        let path = tmp.path().join("state/operator.sock");
        let open_path = path.clone();
        let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
        let request_id = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; } };
        control.send(&Envelope::new("list", "control", None, Message::ControlAttentionList(ControlAttentionList { all: Some(false) }))).await.unwrap();
        let list = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if e.r#ref.as_deref() == Some("list") { break e; } };
        let Message::ControlAttentionListResult(list) = list.message else { panic!("expected attention list") };
        let item = list.items.iter().find(|item| item.session == format!("nova.desktop:{request_id}")).unwrap();
        assert_eq!(item.question_id.as_deref(), Some("nova.desktop.request.v1"));
        assert_eq!(item.options.as_deref(), Some(["Permitir".to_string(), "Rechazar".to_string()].as_slice()));
        let attention_id = item.id;
        for (reference, answer) in [("bad", "gibberish"), ("answer", value), ("again", value)] {
            control.send(&Envelope::new(reference, "control", None, Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None, attention_id, value: answer.into() }))).await.unwrap();
            let reply = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if e.r#ref.as_deref() == Some(reference) { break e; } };
            match reference {
                "bad" => {
                    assert!(matches!(reply.message, Message::Error(ref e) if e.code == nova_proto::ErrorCode::Invalid && e.message == "Responde Permitir o Rechazar"), "{reply:?}");
                    assert!(store.get_attention(attention_id).unwrap().resolved_at.is_none());
                    assert_eq!(desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await["pending"][0]["request_id"], request_id);
                }
                "answer" => {
                    assert!(matches!(reply.message, Message::ControlAttentionAnswerResult(ref r) if r.ok), "{reply:?}");
                    if accept {
                        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected open") };
                        let Message::DesktopOpen(payload) = e.message else { panic!("expected desktop.open") };
                        node.send(&Envelope::new("open-ok", "node", Some(e.id), Message::DesktopResult(nova_proto::DesktopResult { session: payload.session, ok: true }))).await.unwrap();
                    }
                }
                _ => assert!(matches!(reply.message, Message::Error(ref e) if e.code == nova_proto::ErrorCode::Invalid && e.message == "Esta solicitud ya no está pendiente"), "{reply:?}"),
            }
        }
        let result = opened.await.unwrap();
        assert_eq!(result["ok"], accept);
        if accept { assert_eq!(result["token"].as_str().unwrap().len(), 32); } else { assert_eq!(result["error"]["code"], "denied"); }
        assert!(store.get_attention(attention_id).unwrap().resolved_at.is_some());
        server.shutdown().await;
    }
}

#[tokio::test]
async fn approvals_desktop_refusal_keeps_request_pending() {
    use serde_json::json;
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let open = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node","controller":"tester"})).await });
    let request_id = loop {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue };
        if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; }
    };
    store.set_setting("approvals.device.control", "0").unwrap();
    for (name, accept) in [("refuse-allow", true), ("refuse-deny", false)] {
        control.send(&Envelope::new(name, "control", None, Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer { request_id, accept }))).await.unwrap();
        let reply = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if e.r#ref.as_deref() == Some(name) { break e; } };
        assert!(matches!(reply.message, Message::Error(ref error) if error.message == "Apruébalo en el móvil o en el PC"), "{reply:?}");
        assert!(store.list_attention(true).unwrap().iter().any(|a| a.session == format!("nova.desktop:{request_id}")));
    }
    assert_eq!(desktop_call(&path, json!({"id":2,"op":"desktop","action":"answer","request_id":request_id,"accept":false})).await["ok"], true);
    assert_eq!(open.await.unwrap()["error"]["code"], "denied");
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_control_answer_and_stop() {
    use serde_json::json;
    let (tmp, store, server, mut control, mut node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let open = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node","controller":"tester"})).await });
    let request_id = loop {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue };
        if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; }
    };
    control.send(&Envelope::new("answer", "control", None, Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer { request_id, accept: true }))).await.unwrap();
    let answer = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if e.r#ref.as_deref() == Some("answer") { break e; } };
    assert!(matches!(answer.message, Message::ControlDesktopChanged(ref s) if s.pending.is_empty() && s.active.len() == 1), "{answer:?}");
    let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected node open") };
    let Message::DesktopOpen(payload) = e.message else { panic!("expected open") };
    loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if matches!(e.message, Message::ControlDesktopChanged(ref s) if s.active.len() == 1) { break; } }
    node.send(&Envelope::new("open-ok", "node", Some(e.id), Message::DesktopResult(nova_proto::DesktopResult { session: payload.session.clone(), ok: true }))).await.unwrap();
    assert_eq!(open.await.unwrap()["ok"], true);
    loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.expect("opened snapshot").unwrap() else { continue }; if matches!(e.message, Message::ControlDesktopChanged(ref s) if s.active.len() == 1) { break; } }
    control.send(&Envelope::new("again", "control", None, Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer { request_id, accept: true }))).await.unwrap();
    let again = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if e.r#ref.as_deref() == Some("again") { break e; } };
    assert!(matches!(again.message, Message::Error(ref error) if error.message.contains("request not found")), "{again:?}");
    control.send(&Envelope::new("stop", "control", None, Message::ControlDesktopStop(nova_proto::ControlDesktopStop { node: Some("node".into()) }))).await.unwrap();
    let stopped = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if e.r#ref.as_deref() == Some("stop") { break e; } };
    assert!(matches!(stopped.message, Message::ControlDesktopChanged(ref s) if s.pending.is_empty() && s.active.is_empty()), "{stopped:?}");
    let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected node close") };
    assert!(matches!(&e.message, Message::DesktopClose(close) if close.session == payload.session && close.reason == nova_proto::DesktopCloseReason::EmergencyStop));
    node.send(&Envelope::new("close-ok", "node", Some(e.id), Message::DesktopResult(nova_proto::DesktopResult { session: payload.session, ok: true }))).await.unwrap();
    let audit = store.list_audit().unwrap();
    for action in ["desktop.answer", "desktop.stop"] { assert!(audit.iter().any(|e| e.action == action && e.actor == "control:control")); }
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_list_recovers_pending_for_late_control() {
    use serde_json::json;
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let open = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node","controller":"tester"})).await });
    let request_id = loop {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue };
        if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; }
    };
    let mut late = second_control(&tmp, &store, &server).await;
    late.send(&Envelope::new("desktop-list", "control-b", None, Message::ControlDesktopList(nova_proto::ControlDesktopList {}))).await.unwrap();
    let e = loop {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), late.next()).await.unwrap().unwrap() else { continue };
        if e.r#ref.as_deref() == Some("desktop-list") { break e; }
    };
    let Message::ControlDesktopChanged(snapshot) = e.message else { panic!("expected desktop snapshot") };
    assert_eq!(snapshot.pending.len(), 1);
    assert_eq!(snapshot.pending[0].request_id, request_id);
    assert_eq!(snapshot.pending[0].controller, "tester");
    assert!(snapshot.active.is_empty());
    assert_eq!(desktop_call(&path, json!({"id":2,"op":"desktop","action":"answer","request_id":request_id,"accept":false})).await["ok"], true);
    assert_eq!(open.await.unwrap()["error"]["code"], "denied");
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_pushes_request_and_snapshot_to_controls() {
    use serde_json::json;
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    let mut other = second_control(&tmp, &store, &server).await;
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let open = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node","controller":"tester"})).await });
    let mut request_id = 0;
    for client in [&mut control, &mut other] {
        let mut got_request = false;
        let mut got_snapshot = false;
        while !got_request || !got_snapshot {
            let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), client.next()).await.expect("desktop push timed out").unwrap() else { continue };
            match envelope.message {
                Message::ControlDesktopRequest(r) => { assert_eq!(r.node, "node"); assert_eq!(r.controller, "tester"); if request_id != 0 { assert_eq!(request_id, r.request_id); } request_id = r.request_id; got_request = true; }
                Message::ControlDesktopChanged(s) => { assert_eq!(s.pending.len(), 1); assert!(s.active.is_empty()); assert_eq!(s.pending[0].node, "node"); assert_eq!(s.pending[0].controller, "tester"); assert!(s.pending[0].expires_ms > 0); got_snapshot = true; }
                _ => {}
            }
        }
    }
    assert_eq!(desktop_call(&path, json!({"id":2,"op":"desktop","action":"answer","request_id":request_id,"accept":false})).await["ok"], true);
    for client in [&mut control, &mut other] {
        loop {
            let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), client.next()).await.expect("desktop changed timed out").unwrap() else { continue };
            if let Message::ControlDesktopChanged(s) = envelope.message { assert!(s.pending.is_empty()); assert!(s.active.is_empty()); break; }
        }
    }
    assert_eq!(open.await.unwrap()["error"]["code"], "denied");
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_open_checks_screen_and_presence() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, _control, node) = session_fixture().await;
    async fn open(path: &std::path::Path) -> serde_json::Value {
        let mut socket = tokio::net::UnixStream::connect(path).await.unwrap();
        socket.write_all(b"{\"id\":1,\"op\":\"desktop\",\"action\":\"open\",\"node\":\"node\"}\n").await.unwrap();
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(3), BufReader::new(socket).read_line(&mut line)).await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }
    let path = tmp.path().join("state/operator.sock");
    assert_eq!(open(&path).await["error"]["code"], "no_screen");
    drop(node);
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.get_node("node").unwrap().status != NodeStatus::Offline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    assert_eq!(open(&path).await["error"]["code"], "offline");
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_confirmation_accept_and_deny() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use serde_json::{json, Value};
    async fn call(path: &std::path::Path, value: Value) -> Value {
        let mut socket = tokio::net::UnixStream::connect(path).await.unwrap();
        socket.write_all(format!("{value}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(3), BufReader::new(socket).read_line(&mut line)).await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }
    let (tmp, _store, server, _control, mut node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    for accept in [false, true] {
        let mut socket = tokio::net::UnixStream::connect(&path).await.unwrap();
        socket.write_all(b"{\"id\":1,\"op\":\"desktop\",\"action\":\"open\",\"node\":\"node\",\"controller\":\"tester\"}\n").await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        assert!(tokio::time::timeout(Duration::from_millis(100), reader.read_line(&mut line)).await.is_err());
        let list = call(&path, json!({"id":2,"op":"desktop","action":"list"})).await;
        assert_eq!(list["ok"], true);
        assert_eq!(list["pending"].as_array().unwrap().len(), 1);
        let request_id = list["pending"][0]["request_id"].as_u64().unwrap();
        assert_eq!(list["pending"][0]["node"], "node");
        assert!(!list.to_string().contains("token"));
        let answer = call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":accept})).await;
        assert_eq!(answer["ok"], true);
        if accept {
            let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected desktop.open") };
            let Message::DesktopOpen(open) = envelope.message else { panic!("expected desktop.open") };
            node.send(&Envelope::new("reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session, ok: true }))).await.unwrap();
        }
        tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line)).await.unwrap().unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["ok"], accept);
        if accept { assert_eq!(response["token"].as_str().unwrap().len(), 32); } else { assert_eq!(response["error"]["code"], "denied"); }
        let list = call(&path, json!({"id":4,"op":"desktop","action":"list"})).await;
        assert!(list["pending"].as_array().unwrap().is_empty());
        assert_eq!(list["sessions"].as_array().unwrap().len(), usize::from(accept));
        assert!(!list.to_string().contains("token"));
    }
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_accept_dispatches_open_to_node() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use serde_json::{json, Value};
    async fn call(path: &std::path::Path, value: Value) -> Value {
        let mut socket = tokio::net::UnixStream::connect(path).await.unwrap();
        socket.write_all(format!("{value}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(3), BufReader::new(socket).read_line(&mut line)).await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }
    let (tmp, _store, server, _control, mut node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let mut socket = tokio::net::UnixStream::connect(&path).await.unwrap();
    socket.write_all(b"{\"id\":1,\"op\":\"desktop\",\"action\":\"open\",\"node\":\"node\",\"controller\":\"tester\"}\n").await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    assert!(tokio::time::timeout(Duration::from_millis(100), reader.read_line(&mut line)).await.is_err());
    let list = call(&path, json!({"id":2,"op":"desktop","action":"list"})).await;
    let request_id = list["pending"][0]["request_id"].as_u64().unwrap();
    assert_eq!(call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
    let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected desktop.open") };
    let Message::DesktopOpen(open) = envelope.message else { panic!("expected desktop.open") };
    assert_eq!(open.controller, "tester");
    assert!(open.purple_border);
    node.send(&Envelope::new("desktop-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session, ok: true }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line)).await.unwrap().unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["ok"], true);
    assert_eq!(response["token"].as_str().unwrap().len(), 32);
    server.shutdown().await;
}

async fn desktop_call(path: &std::path::Path, value: serde_json::Value) -> serde_json::Value {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut socket = tokio::net::UnixStream::connect(path).await.unwrap();
    socket.write_all(format!("{value}\n").as_bytes()).await.unwrap();
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(3), BufReader::new(socket).read_line(&mut line)).await.unwrap().unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn desktop_mcp_cannot_answer_own_request() {
    use serde_json::json;
    let (tmp, _store, server, _control, _node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let open = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","actor":"mcp","node":"node"})).await });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await;
            if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    let response = desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","actor":"mcp","request_id":request_id,"accept":true})).await;
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["code"], "forbidden");
    let list = desktop_call(&path, json!({"id":4,"op":"desktop","action":"list"})).await;
    assert_eq!(list["pending"][0]["request_id"], request_id);
    assert_eq!(desktop_call(&path, json!({"id":5,"op":"desktop","action":"answer","actor":"operator","request_id":request_id,"accept":false})).await["ok"], true);
    assert_eq!(open.await.unwrap()["error"]["code"], "denied");
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_actions_do_not_push_snapshots() {
    use serde_json::json;
    let (tmp, _store, server, mut control, mut node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async { loop {
        let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await;
        if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }}).await.unwrap();
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
    let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
    let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
    node.send(&Envelope::new("open-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session.clone(), ok: true }))).await.unwrap();
    let response = opened.await.unwrap();
    let token = response["token"].as_str().unwrap();
    // Drain lifecycle notifications before checking action-only traffic.
    while tokio::time::timeout(Duration::from_millis(100), control.next()).await.is_ok() {}
    for id in 0..3 {
        let action_path = path.clone();
        let request = json!({"id":id,"op":"desktop","action":"act","node":"node","token":token,"request":{"type":"desktop.type","payload":{"text":"hi"}}});
        let action = tokio::spawn(async move { desktop_call(&action_path, request).await });
        let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected action") };
        assert!(matches!(envelope.message, Message::DesktopType(_)));
        node.send(&Envelope::new("action-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session.clone(), ok: true }))).await.unwrap();
        assert_eq!(action.await.unwrap()["ok"], true);
    }
    let no_snapshot = tokio::time::timeout(Duration::from_millis(200), async { loop {
        if let Event::Message(envelope) = control.next().await.unwrap() {
            if matches!(envelope.message, Message::ControlDesktopChanged(_)) { break; }
        }
    }}).await;
    assert!(no_snapshot.is_err(), "action generated a desktop snapshot");
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_screenshot_coordinates() {
    use serde_json::json;
    let (tmp, store, server, _control, mut node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let opened = tokio::spawn(async move {
        desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await
    });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await;
            if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer",
        "request_id":request_id,"accept":true})).await["ok"], true);
    let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
    let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
    node.send(&Envelope::new("opened", "node", Some(envelope.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: open.session.clone(), ok: true,
        }))).await.unwrap();
    let token = opened.await.unwrap()["token"].as_str().unwrap().to_owned();
    for (kind, payload, expected) in [
        ("desktop.pointer.move", json!({"x":90,"y":83}), Some((90, 83))),
        ("desktop.screenshot", json!({"display":0,"max_dimension":816}), None),
        ("desktop.pointer.move", json!({"x":90,"y":83}), Some((381, 352))),
    ] {
        let call_path = path.clone();
        let request = json!({"id":4,"op":"desktop","action":"act","node":"node",
            "token":token,"request":{"type":kind,"payload":payload}});
        let response = tokio::spawn(async move { desktop_call(&call_path, request).await });
        let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next())
            .await.unwrap().unwrap() else { panic!("expected action") };
        let reply = if let Some((x, y)) = expected {
            assert!(matches!(envelope.message, Message::DesktopPointerMove(ref v)
                if (v.x, v.y) == (x, y)));
            Message::DesktopResult(nova_proto::DesktopResult {
                session: open.session.clone(), ok: true,
            })
        } else {
            Message::DesktopScreenshotResult(nova_proto::DesktopScreenshotResult {
                session: open.session.clone(), png: "aGk=".into(), width: 816, height: 341,
                display: 0,
            })
        };
        node.send(&Envelope::new("reply", "node", Some(envelope.id), reply)).await.unwrap();
        assert_eq!(response.await.unwrap()["ok"], true);
    }
    let rejected = desktop_call(&path, json!({"id":5,"op":"desktop","action":"act",
        "node":"node","token":token,"request":{"type":"desktop.pointer.move",
        "payload":{"x":816,"y":0}}})).await;
    assert_eq!(rejected["error"]["code"], "invalid");
    assert_eq!(rejected["error"]["message"],
        "Las coordenadas deben estar dentro de la última captura (ancho × alto)");
    assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err());
    let audit = store.list_audit().unwrap();
    let points: Vec<serde_json::Value> = audit.iter().filter(|row| row.action == "desktop.act")
        .filter_map(|row| serde_json::from_str(&row.params_json).ok())
        .filter(|value: &serde_json::Value| value["type"] == "desktop.pointer.move")
        .collect();
    assert_eq!(points.len(), 2);
    assert!(points.iter().any(|value| value["payload"]["x"] == 90
        && value["payload"]["y"] == 83 && value["payload"]["real"] == json!({"x":381,"y":352})));
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_act_gates_and_dispatches() {
    use serde_json::json;
    let (tmp, store, server, _control, mut node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let act = |token: &str| json!({"id":1,"op":"desktop","action":"act","node":"node","token":token,"request":{"type":"desktop.type","payload":{"text":"hello"}}});
    let exec = |token: &str| json!({"id":5,"op":"desktop","action":"act","node":"node","token":token,"request":{"type":"desktop.exec","payload":{"request":{"command":{"kind":"argv","program":"echo","args":["hi"]},"cwd":null,"env":{},"stdin":false,"timeout_secs":null,"max_output_bytes":null}}}});
    assert_eq!(desktop_call(&path, act("wrong")).await["error"]["code"], "no_session");
    assert_eq!(desktop_call(&path, exec("wrong")).await["error"]["code"], "no_session");
    let open_path = path.clone();
    let open = tokio::spawn(async move { desktop_call(&open_path, json!({"id":2,"op":"desktop","action":"open","node":"node"})).await });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async {
        loop { let list = desktop_call(&path, json!({"id":3,"op":"desktop","action":"list"})).await; if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; } tokio::time::sleep(Duration::from_millis(5)).await; }
    }).await.unwrap();
    assert_eq!(desktop_call(&path, json!({"id":4,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
    let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
    let Message::DesktopOpen(open_message) = envelope.message else { panic!("expected open") };
    node.send(&Envelope::new("r", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open_message.session.clone(), ok: true }))).await.unwrap();
    let opened = open.await.unwrap();
    let token = opened["token"].as_str().unwrap();
    assert_eq!(desktop_call(&path, act("wrong")).await["error"]["code"], "forbidden");
    assert_eq!(desktop_call(&path, exec("wrong")).await["error"]["code"], "forbidden");
    let act_path = path.clone();
    let request = act(token);
    let response = tokio::spawn(async move { desktop_call(&act_path, request).await });
    let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected action") };
    assert!(matches!(&envelope.message, Message::DesktopType(v) if v.text == "hello" && v.session == open_message.session));
    node.send(&Envelope::new("result", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open_message.session.clone(), ok: true }))).await.unwrap();
    let response = response.await.unwrap();
    assert_eq!(response["ok"], true);
    assert_eq!(response["result"]["ok"], true);
    let exec_path = path.clone();
    let request = exec(token);
    let response = tokio::spawn(async move { desktop_call(&exec_path, request).await });
    let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected exec") };
    assert!(matches!(&envelope.message, Message::DesktopExec(v) if v.session == open_message.session));
    node.send(&Envelope::new("exec-result", "node", Some(envelope.id), Message::DesktopExecResult(nova_proto::DesktopExecResult { session: open_message.session, result: nova_proto::ExecResult { exit_code: Some(0), signal: None, duration_ms: 1, truncated: false, timed_out: false, cancelled: false } }))).await.unwrap();
    let response = response.await.unwrap();
    assert_eq!(response["ok"], true);
    assert_eq!(response["result"]["exit_code"], 0);
    let exec_path = path.clone();
    let mut request = exec(token);
    request["request"]["payload"]["request"]["max_output_bytes"] = json!(4);
    let response = tokio::spawn(async move { desktop_call(&exec_path, request).await });
    let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected exec") };
    let Message::DesktopExec(exec_message) = envelope.message else { panic!("expected exec") };
    node.send(&Envelope::new("stream", "node", Some(envelope.id), Message::DesktopExecStream(nova_proto::DesktopExecStream { session: exec_message.session, stream: nova_proto::ExecStream { stream: nova_proto::StreamKind::Stdout, chunk: "aGVsbG8=".into(), seq: 0 } }))).await.unwrap();
    assert_eq!(response.await.unwrap()["error"]["code"], "output_limit");
    let rows = store.list_audit().unwrap();
    for action in ["desktop.request", "desktop.answer", "desktop.open", "desktop.act"] {
        assert!(rows.iter().any(|row| row.action == action), "missing {action}");
    }
    let act_audit = rows.iter().find(|row| row.action == "desktop.act" && row.params_json.contains("desktop.type")).expect("redacted action text");
    let params: serde_json::Value = serde_json::from_str(&act_audit.params_json).unwrap();
    assert_eq!(params["payload"]["text"], json!({"chars":5}));
    assert!(!act_audit.params_json.contains("hello"));
    assert!(!act_audit.params_json.contains("sha256"));
    assert!(!rows.iter().any(|row| row.params_json.contains(token)));
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_close_and_stop_dispatch_reasons() {
    use serde_json::json;
    let (tmp, store, server, _control, mut node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    for action in ["close", "stop"] {
        let open_path = path.clone();
        let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
        let request_id = tokio::time::timeout(Duration::from_secs(3), async { loop { let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await; if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; } tokio::time::sleep(Duration::from_millis(5)).await; } }).await.unwrap();
        assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
        let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
        let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
        node.send(&Envelope::new("open-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session.clone(), ok: true }))).await.unwrap();
        let response = opened.await.unwrap();
        let token = response["token"].as_str().unwrap();
        if action == "close" { assert_eq!(desktop_call(&path, json!({"id":4,"op":"desktop","action":"close","node":"node","token":"wrong"})).await["error"]["code"], "forbidden"); }
        let action_path = path.clone();
        let request = json!({"id":5,"op":"desktop","action":action,"node":"node","token":token});
        let response = tokio::spawn(async move { desktop_call(&action_path, request).await });
        let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected close") };
        let Message::DesktopClose(close) = envelope.message else { panic!("expected close") };
        assert_eq!(close.session, open.session);
        assert_eq!(close.reason, if action == "close" { nova_proto::DesktopCloseReason::Done } else { nova_proto::DesktopCloseReason::EmergencyStop });
        node.send(&Envelope::new("close-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: close.session, ok: true }))).await.unwrap();
        assert_eq!(response.await.unwrap()["ok"], true);
        assert!(desktop_call(&path, json!({"id":6,"op":"desktop","action":"list"})).await["sessions"].as_array().unwrap().is_empty());
    }
    let rows = store.list_audit().unwrap();
    assert!(rows.iter().any(|row| row.action == "desktop.close"));
    assert!(rows.iter().any(|row| row.action == "desktop.stop"));
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_failed_token_reply_closes_node_session() {
    use serde_json::json;
    use tokio::io::AsyncWriteExt;
    let (tmp, _store, server, _control, mut node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let mut socket = tokio::net::UnixStream::connect(&path).await.unwrap();
    socket.write_all(b"{\"id\":1,\"op\":\"desktop\",\"action\":\"open\",\"node\":\"node\"}\n").await.unwrap();
    let request_id = tokio::time::timeout(Duration::from_secs(3), async { loop { let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await; if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; } tokio::time::sleep(Duration::from_millis(5)).await; } }).await.unwrap();
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
    let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
    let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
    drop(socket);
    node.send(&Envelope::new("open-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session.clone(), ok: true }))).await.unwrap();
    let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected close") };
    let Message::DesktopClose(close) = envelope.message else { panic!("expected close") };
    assert_eq!(close.session, open.session);
    assert_eq!(close.reason, nova_proto::DesktopCloseReason::Done);
    node.send(&Envelope::new("close-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: close.session, ok: true }))).await.unwrap();
    assert!(desktop_call(&path, json!({"id":4,"op":"desktop","action":"list"})).await["sessions"].as_array().unwrap().is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_exec_keeps_session_alive_until_finished() {
    use serde_json::json;
    let (tmp, _store, server, _control, mut node) = session_fixture_screen().await;
    server.set_desktop_expiry_for_test(Duration::from_secs(1), Duration::from_millis(100));
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async { loop { let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await; if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; } tokio::time::sleep(Duration::from_millis(5)).await; } }).await.unwrap();
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
    let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
    let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
    node.send(&Envelope::new("open-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session.clone(), ok: true }))).await.unwrap();
    let token = opened.await.unwrap()["token"].as_str().unwrap().to_owned();
    let exec_path = path.clone();
    let response = tokio::spawn(async move { desktop_call(&exec_path, json!({"id":4,"op":"desktop","action":"act","node":"node","token":token,"request":{"type":"desktop.exec","payload":{"request":{"command":{"kind":"argv","program":"echo","args":[]},"cwd":null,"env":{},"stdin":false,"timeout_secs":null,"max_output_bytes":null}}}})).await });
    let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected exec") };
    assert!(matches!(envelope.message, Message::DesktopExec(_)));
    tokio::time::sleep(Duration::from_millis(1400)).await;
    assert_eq!(desktop_call(&path, json!({"id":5,"op":"desktop","action":"list"})).await["sessions"].as_array().unwrap().len(), 1);
    node.send(&Envelope::new("exec-reply", "node", Some(envelope.id), Message::DesktopExecResult(nova_proto::DesktopExecResult { session: open.session.clone(), result: nova_proto::ExecResult { exit_code: Some(0), signal: None, duration_ms: 1400, truncated: false, timed_out: false, cancelled: false } }))).await.unwrap();
    assert_eq!(response.await.unwrap()["ok"], true);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(desktop_call(&path, json!({"id":6,"op":"desktop","action":"list"})).await["sessions"].as_array().unwrap().len(), 1);
    let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected expiry close") };
    let Message::DesktopClose(close) = envelope.message else { panic!("expected expiry close") };
    assert_eq!(close.reason, nova_proto::DesktopCloseReason::Expired);
    node.send(&Envelope::new("close-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: close.session, ok: true }))).await.unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_idle_expiry_delivers_close_and_audit() {
    use serde_json::json;
    let (tmp, store, server, _control, mut node) = session_fixture_screen().await;
    server.set_desktop_expiry_for_test(Duration::from_secs(1), Duration::from_millis(100));
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
    let request_id = loop { let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await; if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; } tokio::time::sleep(Duration::from_millis(5)).await; };
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
    let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
    let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
    node.send(&Envelope::new("open-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session.clone(), ok: true }))).await.unwrap();
    assert_eq!(opened.await.unwrap()["ok"], true);
    let (envelope_id, close) = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match node.next().await.unwrap() {
                Event::Message(envelope) => if let Message::DesktopClose(close) = envelope.message { break (envelope.id, close); },
                Event::Offline => panic!("node went offline before expiry"),
                _ => {}
            }
        }
    }).await.expect("expiry close not delivered");
    assert_eq!(close.reason, nova_proto::DesktopCloseReason::Expired);
    assert_eq!(close.session, open.session);
    node.send(&Envelope::new("expiry-reply", "node", Some(envelope_id), Message::DesktopResult(nova_proto::DesktopResult { session: close.session, ok: true }))).await.unwrap();
    assert!(desktop_call(&path, json!({"id":5,"op":"desktop","action":"list"})).await["sessions"].as_array().unwrap().is_empty());
    assert!(store.list_audit().unwrap().iter().any(|row| row.action == "desktop.expire" && row.target_node.as_deref() == Some("node")));
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_stop_all_does_not_wait_for_slow_node() {
    use serde_json::json;
    let (tmp, store, server, _control, mut first) = session_fixture_screen().await;
    let mut second = add_test_node(&tmp, &store, &server, "node2", nova_proto::PROTOCOL_MINOR, true).await;
    let path = tmp.path().join("state/operator.sock");
    for (name, node) in [("node", &mut first), ("node2", &mut second)] {
        let open_path = path.clone();
        let name = name.to_string();
        let target = name.clone();
        let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":target})).await });
        let request_id = loop { let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await; if let Some(item) = list["pending"].as_array().unwrap().iter().find(|item| item["node"] == name) { break item["request_id"].as_u64().unwrap(); } tokio::time::sleep(Duration::from_millis(5)).await; };
        assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
        let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
        let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
        node.send(&Envelope::new("open-reply", &name, Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session, ok: true }))).await.unwrap();
        assert_eq!(opened.await.unwrap()["ok"], true);
    }
    let reply = tokio::time::timeout(Duration::from_secs(2), desktop_call(&path, json!({"id":4,"op":"desktop","action":"stop"}))).await.expect("stop waited for node");
    assert_eq!(reply["ok"], true);
    assert!(desktop_call(&path, json!({"id":5,"op":"desktop","action":"list"})).await["sessions"].as_array().unwrap().is_empty());
    for node in [&mut first, &mut second] {
        let envelope = tokio::time::timeout(Duration::from_secs(2), async { loop { if let Event::Message(envelope) = node.next().await.unwrap() { if matches!(envelope.message, Message::DesktopClose(_)) { break envelope; } } } }).await.expect("close missing");
        assert!(matches!(envelope.message, Message::DesktopClose(close) if close.reason == nova_proto::DesktopCloseReason::EmergencyStop));
    }
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_audit_failure_rejects_before_dispatch() {
    use serde_json::json;
    for action in ["request", "open", "act"] {
        let (tmp, _store, server, _control, mut node) = session_fixture_screen().await;
        let path = tmp.path().join("state/operator.sock");
        let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
        let fail_audit = || db.execute_batch(&format!("CREATE TRIGGER reject_desktop_audit BEFORE INSERT ON audit_log WHEN NEW.action='desktop.{action}' BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;")).unwrap();
        if action == "request" {
            fail_audit();
            let response = desktop_call(&path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await;
            assert_eq!(response["error"]["code"], "internal");
            assert!(desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await["pending"].as_array().unwrap().is_empty());
        } else {
            let open_path = path.clone();
            let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
            let request_id = loop { let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await; if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; } tokio::time::sleep(Duration::from_millis(5)).await; };
            if action == "open" { fail_audit(); }
            assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
            if action == "open" {
                assert_eq!(opened.await.unwrap()["error"]["code"], "internal");
            } else {
                let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
                let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
                node.send(&Envelope::new("open-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session, ok: true }))).await.unwrap();
                let response = opened.await.unwrap();
                let token = response["token"].as_str().unwrap();
                fail_audit();
                let response = desktop_call(&path, json!({"id":4,"op":"desktop","action":"act","node":"node","token":token,"request":{"type":"desktop.type","payload":{"text":"sensitive"}}})).await;
                assert_eq!(response["error"]["code"], "internal");
            }
        }
        assert!(tokio::time::timeout(Duration::from_millis(150), node.next()).await.is_err(), "{action} dispatched despite failed audit");
        server.shutdown().await;
    }
}

#[tokio::test]
async fn desktop_open_ack_after_stop_or_expiry_closes_and_returns_stopped() {
    use serde_json::json;
    for expiry in [false, true] {
        let (tmp, _store, server, _control, mut node) = session_fixture_screen().await;
        if expiry { server.set_desktop_expiry_for_test(Duration::from_millis(250), Duration::from_millis(25)); }
        let path = tmp.path().join("state/operator.sock");
        let open_path = path.clone();
        let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
        let request_id = loop { let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await; if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; } tokio::time::sleep(Duration::from_millis(5)).await; };
        assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
        let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
        let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
        if expiry {
            tokio::time::timeout(Duration::from_secs(2), async { loop { if desktop_call(&path, json!({"id":4,"op":"desktop","action":"list"})).await["sessions"].as_array().unwrap().is_empty() { break; } tokio::time::sleep(Duration::from_millis(20)).await; } }).await.unwrap();
        } else {
            assert_eq!(desktop_call(&path, json!({"id":4,"op":"desktop","action":"stop","node":"node"})).await["ok"], true);
        }
        node.send(&Envelope::new("open-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: open.session.clone(), ok: true }))).await.unwrap();
        let envelope = tokio::time::timeout(Duration::from_secs(2), async { loop { if let Event::Message(envelope) = node.next().await.unwrap() { if matches!(envelope.message, Message::DesktopClose(_)) { break envelope; } } } }).await.unwrap();
        let Message::DesktopClose(close) = envelope.message else { unreachable!() };
        assert_eq!(close.session, open.session);
        assert_eq!(close.reason, if expiry { nova_proto::DesktopCloseReason::Expired } else { nova_proto::DesktopCloseReason::EmergencyStop });
        node.send(&Envelope::new("close-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: close.session, ok: true }))).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(2), opened).await.unwrap().unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(result["error"]["code"], "stopped");
        assert!(result.get("token").is_none());
        server.shutdown().await;
    }
}

#[tokio::test]
async fn desktop_open_ack_timeout_closes_node() {
    use serde_json::json;
    let (tmp, _store, server, _control, mut node) = session_fixture_screen().await;
    server.set_desktop_ack_timeout_for_test(Duration::from_millis(100));
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async { loop {
        let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await;
        if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }}).await.unwrap();
    assert_eq!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["ok"], true);
    let Event::Message(envelope) = node.next().await.unwrap() else { panic!("expected open") };
    let Message::DesktopOpen(open) = envelope.message else { panic!("expected open") };
    let envelope = tokio::time::timeout(Duration::from_secs(2), async { loop {
        if let Event::Message(envelope) = node.next().await.unwrap() {
            if matches!(envelope.message, Message::DesktopClose(_)) { break envelope; }
        }
    }}).await.expect("missing timeout close");
    let Message::DesktopClose(close) = envelope.message else { unreachable!() };
    assert_eq!(close.session, open.session);
    assert_eq!(close.reason, nova_proto::DesktopCloseReason::Done);
    node.send(&Envelope::new("close-reply", "node", Some(envelope.id), Message::DesktopResult(nova_proto::DesktopResult { session: close.session, ok: true }))).await.unwrap();
    let response = opened.await.unwrap();
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["code"], "timeout");
    assert!(desktop_call(&path, json!({"id":4,"op":"desktop","action":"list"})).await["sessions"].as_array().unwrap().is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_late_answer_reports_and_audits_timeout() {
    use serde_json::json;
    let (tmp, store, server, _control, _node) = session_fixture_screen().await;
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async { loop {
        let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await;
        if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }}).await.unwrap();
    server.set_desktop_pending_for_test(Duration::from_millis(1));
    tokio::time::sleep(Duration::from_millis(20)).await;
    let answer = desktop_call(&path, json!({"id":3,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await;
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "timed_out");
    assert_eq!(opened.await.unwrap()["error"]["code"], "timed_out");
    let list = desktop_call(&path, json!({"id":4,"op":"desktop","action":"list"})).await;
    assert!(list["pending"].as_array().unwrap().is_empty());
    assert!(list["sessions"].as_array().unwrap().is_empty());
    let audit = store.list_audit().unwrap();
    assert!(audit.iter().any(|row| row.action == "desktop.answer" && row.outcome == "timed_out"));
    assert!(!audit.iter().any(|row| row.action == "desktop.answer" && row.outcome == "ok"));
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_pending_request_times_out_end_to_end() {
    use serde_json::json;
    let (tmp, _store, server, _control, _node) = session_fixture_screen().await;
    server.set_desktop_expiry_for_test(Duration::from_secs(30), Duration::from_millis(20));
    server.set_desktop_pending_for_test(Duration::from_millis(150));
    let path = tmp.path().join("state/operator.sock");
    let open_path = path.clone();
    let opened = tokio::spawn(async move { desktop_call(&open_path, json!({"id":1,"op":"desktop","action":"open","node":"node"})).await });
    let request_id = loop { let list = desktop_call(&path, json!({"id":2,"op":"desktop","action":"list"})).await; if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; } tokio::time::sleep(Duration::from_millis(5)).await; };
    let response = tokio::time::timeout(Duration::from_secs(2), opened).await.unwrap().unwrap();
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["code"], "timed_out");
    assert!(desktop_call(&path, json!({"id":3,"op":"desktop","action":"list"})).await["pending"].as_array().unwrap().is_empty());
    assert_eq!(desktop_call(&path, json!({"id":4,"op":"desktop","action":"answer","request_id":request_id,"accept":true})).await["error"]["code"], "no_request");
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_open_rejects_unknown_node() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, _store, server, _control) = chat_fixture().await;
    let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
    let request = serde_json::json!({"id":99,"op":"desktop","action":"open","actor":"mcp","node":"missing","controller":"test — desktop task"});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).await.unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], 99);
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["error"]["code"], "not_found");
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_missing_node_has_no_desktop_nodes_hint_for_other_callers() {
    let (tmp, _store, server, _control) = chat_fixture().await;
    for actor in ["mcp", "operator"] {
        let request = serde_json::json!({"id":99,"op":"desktop","action":"open","actor":actor,"node":"missing","controller":"test"});
        let reply = desktop_call(&tmp.path().join("state/operator.sock"), request).await;
        assert_eq!(reply["error"], serde_json::json!({"code":"not_found","message":"node not found: missing"}));
    }
    server.shutdown().await;
}

#[tokio::test]
async fn startup_survives_invalid_settings_and_reports_default() {
    let (tmp, _store, server, mut client) = chat_fixture_prepared(Duration::from_secs(3600), nova_proto::PROTOCOL_MINOR, |dir| {
        std::fs::write(dir.join("settings.json"), b"invalid json").unwrap();
        let env = nova_core::brain::BrainEnv::new(dir);
        for path in [env.persona_paths().0, env.persona_paths().1] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"{\"mode\":\"neutral\"}\n").unwrap();
        }
    }).await;
    client.send(&Envelope::new("get", "control", None, Message::ControlSettingsGet(nova_proto::ControlSettingsGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected error") };
    assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Internal, .. })));
    let restart = server.brain_restart_observer_for_test();
    client.send(&Envelope::new("repair", "control", None, Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: "gentleman".into() }))).await.unwrap();
    let mut result = false;
    let mut push = false;
    while !result || !push {
        let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected reply") };
        match reply.message {
            Message::ControlSettingsResult(r) => { assert_eq!(r.persona, "gentleman"); result = true; }
            Message::ControlSettingsChanged(r) => { assert_eq!(r.persona, "gentleman"); push = true; }
            other => panic!("unexpected {other:?}"),
        }
    }
    tokio::time::timeout(Duration::from_secs(3), restart.notified()).await.unwrap();
    let state = tmp.path().join("state");
    let env = nova_core::brain::BrainEnv::new(&state);
    for path in [env.persona_paths().0, env.persona_paths().1] {
        assert_eq!(std::fs::read(path).unwrap(), b"{\"mode\":\"gentleman\"}\n");
    }
    client.send(&Envelope::new("get-after", "control", None, Message::ControlSettingsGet(nova_proto::ControlSettingsGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected result") };
    assert!(matches!(reply.message, Message::ControlSettingsResult(r) if r.persona == "gentleman"));
    server.shutdown().await;
}

#[tokio::test]
async fn startup_survives_unwritable_persona_path() {
    const CHILD: &str = "NOVA_TEST_UNWRITABLE_PERSONA_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "startup_survives_unwritable_persona_path", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed: {}\n{stderr}", String::from_utf8_lossy(&output.stdout));
        assert!(stderr.contains("startup persona reconciliation failed:"), "missing reconciliation diagnostic: {stderr}");
        return;
    }
    let (_tmp, _store, server, mut client) = chat_fixture_prepared(Duration::from_secs(3600), nova_proto::PROTOCOL_MINOR, |dir| {
        std::fs::write(dir.join("settings.json"), b"{\"persona\":\"neutral\"}").unwrap();
        let env = nova_core::brain::BrainEnv::new(dir);
        std::fs::create_dir_all(&env.root).unwrap();
        std::fs::write(env.root.join(".gentle-shell"), b"not a directory").unwrap();
    }).await;
    client.send(&Envelope::new("get", "control", None, Message::ControlSettingsGet(nova_proto::ControlSettingsGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected result") };
    assert!(matches!(reply.message, Message::ControlSettingsResult(r) if r.persona == "neutral"));
    server.shutdown().await;
}

#[tokio::test]
async fn persisted_persona_is_reconciled_before_brain_start() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    std::fs::write(dir.join("settings.json"), b"{\"persona\":\"neutral\"}\n").unwrap();
    let env = nova_core::brain::BrainEnv::new(&dir);
    let (global, project) = env.persona_paths();
    assert_eq!(global, dir.join("brain/root/.gentle-shell/config/gentle-ai/persona.json"));
    assert_eq!(project, dir.join("brain/root/work/.pi/gentle-ai/persona.json"));
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    for path in [global, project] {
        assert_eq!(std::fs::read(path).unwrap(), b"{\"mode\":\"neutral\"}\n");
    }
    server.shutdown().await;
}

/// Like `next_reply`, but keeps the do not disturb pushes.
async fn next_quiet_event(client: &mut nova_link::Session) -> Event {
    loop {
        let event = client.next().await.unwrap();
        if !matches!(&event, Event::Message(envelope) if matches!(
            envelope.message,
            Message::ControlAttentionChanged(_) | Message::ControlTurnEvent(_)
        )) {
            return event;
        }
    }
}

async fn next_reply(client: &mut nova_link::Session) -> Event {
    loop {
        let event = client.next().await.unwrap();
        if !matches!(&event, Event::Message(envelope) if matches!(envelope.message, Message::ControlAttentionChanged(_) | Message::ControlTurnEvent(_)
            | Message::ControlQuietChanged(_)))
        {
            return event;
        }
    }
}

#[tokio::test]
async fn control_resolve_audits_actor() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca = Ca::load(&dir.join("ca")).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca
            .issue_client(
                &key.csr_der().unwrap(),
                "control",
                nova_pki::Role::Control,
                now,
            )
            .unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store
            .insert_node(&Node {
                id: "control".into(),
                display_name: "control".into(),
                parent_id: None,
                os: "linux".into(),
                user: "u".into(),
                host: "h".into(),
                fingerprint: key.spki_fingerprint(),
                role: Role::Control,
                status: NodeStatus::Offline,
                bound_at: now,
                last_seen: None,
                client_version: None,
                inventory_json: None,
            })
            .unwrap();
        store
            .insert_certificate(&Certificate {
                serial: cert.serial.clone(),
                node_id: "control".into(),
                role: Role::Control,
                fingerprint: key.spki_fingerprint(),
                bundle_sent_at: Some(now),
                not_before: cert.not_before,
                not_after: cert.not_after,
                revoked_at: None,
                revoke_reason: None,
            })
            .unwrap();
        let item = nova_core::storage::Attention { question: None,
            id: 0,
            node: "control".into(),
            session: "s".into(),
            kind: "needs_you".into(),
            title: "title".into(),
            cwd: "/".into(),
            detail: None,
            question_id: None,
            options: None,
            since: now,
            created_at: now,
            updated_at: now,
            resolved_at: None,
            resolution: None,
        };
        let (item, _) = store.upsert_attention(&item).unwrap();
        let server = serve::start(Config {
            state_dir: dir,
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let dial = Dialer::new(
            server.local_addr.to_string(),
            "127.0.0.1",
            Arc::new(tls),
            nova_link::Config::new("control"),
        );
        let hello = Hello {
            node_id: "control".into(),
            client_version: "1".into(),
            protocol_version: 1,
            os: "linux".into(),
            child_nodes: vec![],
            protocol_minor: nova_proto::PROTOCOL_MINOR,
            app: Some("control".into()),
            capabilities: Some(Capabilities {
                audio_out: Some(Default::default()),
                ..Default::default()
            }),
        };
        let (mut client, _) = dial.connect(&hello, Some(1)).await.unwrap();
        client
            .send(&Envelope::new(
                "resolve",
                "control",
                None,
                Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve {
                    attention_id: item.id,
                    note: None,
                    dismiss: None,
                }),
            ))
            .await
            .unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(2), next_reply(&mut client))
            .await
            .expect("resolve response");
        let Event::Message(reply) = reply else {
            panic!("expected reply")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("resolve"));
        assert!(matches!(
            reply.message,
            Message::ControlAttentionResolveResult(nova_proto::SessionCloseResult { ok: true })
        ));
        assert_eq!(
            store.get_attention(item.id).unwrap().resolution.as_deref(),
            Some("resolved")
        );
        assert!(store
            .list_audit()
            .unwrap()
            .iter()
            .any(|entry| entry.actor == "control:control"
                && entry.action == "attention.resolve"
                && entry.outcome == "ok"));
        let audit_count = store.list_audit().unwrap().len();
        client
            .send(&Envelope::new(
                "again",
                "control",
                None,
                Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve {
                    attention_id: item.id,
                    note: None,
                    dismiss: None,
                }),
            ))
            .await
            .unwrap();
        let Event::Message(reply) = next_reply(&mut client).await else {
            panic!("expected error")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("again"));
        assert!(matches!(
            reply.message,
            Message::Error(nova_proto::ErrorPayload {
                code: nova_proto::ErrorCode::Invalid,
                ..
            })
        ));
        assert_eq!(store.list_audit().unwrap().len(), audit_count);
        let mut other = item.clone();
        other.id = 0;
        other.session = "other".into();
        other.resolved_at = None;
        other.resolution = None;
        let (other, _) = store.upsert_attention(&other).unwrap();
        client
            .send(&Envelope::new(
                "dismiss",
                "control",
                None,
                Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve {
                    attention_id: other.id,
                    note: Some("hello".into()),
                    dismiss: Some(true),
                }),
            ))
            .await
            .unwrap();
        let Event::Message(reply) = next_reply(&mut client).await else {

            panic!("expected dismiss result")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("dismiss"));
        assert!(matches!(
            reply.message,
            Message::ControlAttentionResolveResult(nova_proto::SessionCloseResult { ok: true })
        ));
        assert_eq!(
            store.get_attention(other.id).unwrap().resolution.as_deref(),
            Some("dismissed")
        );
        let mut operator_item = item.clone();
        operator_item.id = 0;
        operator_item.session = "operator".into();
        let (operator_item, _) = store.upsert_attention(&operator_item).unwrap();
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        socket.write_all(format!("{}\n", serde_json::json!({"id":99,"op":"attention","action":"dismiss","attention_id":operator_item.id,"note":"hello"})).as_bytes()).await.unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        let audit = store.list_audit().unwrap();
        let note = |actor: &str| {
            let entry = audit.iter().rev().find(|e| e.actor == actor && e.action == "attention.resolve").unwrap();
            serde_json::from_str::<serde_json::Value>(&entry.params_json).unwrap()["note"].clone()
        };
        assert_eq!(note("operator"), serde_json::json!({"sha256":"2cf24dba5fb0a30e","chars":5}));
        assert_eq!(note("control:control"), note("operator"));
        client
            .send(&Envelope::new(
                "text",
                "control",
                None,
                Message::Unknown(nova_proto::UnknownMessage {
                    type_name: "control.foo".into(),
                    payload: serde_json::json!({}),
                }),
            ))
            .await
            .unwrap();
        let Event::Message(reply) = next_reply(&mut client).await else {
            panic!("expected unsupported")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("text"));
        assert!(matches!(
            reply.message,
            Message::Error(nova_proto::ErrorPayload {
                code: nova_proto::ErrorCode::Unsupported,
                ..
            })
        ));
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn brain_options_list_live_models() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let command: serde_json::Value = serde_json::from_str(&line).unwrap();
            let data = match command["type"].as_str().unwrap() {
                "get_available_models" => serde_json::json!({"models":[{"provider":"p","id":"m","name":"Model","reasoning":true}]}),
                "get_state" => serde_json::json!({"model":{"provider":"p","id":"m"},"thinkingLevel":"high"}),
                "get_available_thinking_levels" => serde_json::json!({"levels":["off","high"]}),
                other => panic!("unexpected RPC {other}"),
            };
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":command["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
        }
    });
    client.send(&Envelope::new("options", "control", None, Message::ControlBrainOptionsGet(nova_proto::ControlBrainOptionsGet {}))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected reply") };
    assert_eq!(reply.r#ref.as_deref(), Some("options"));
    let Message::ControlBrainOptionsResult(options) = reply.message else { panic!("expected options result") };
    assert_eq!(options.models.len(), 1);
    assert_eq!(options.models[0].id, "m");
    assert_eq!(options.current.unwrap().level, "high");
    assert_eq!(options.levels, ["off", "high"]);
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn brain_model_set_persists_broadcasts_and_validates() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let mut old = second_control_with_minor(&tmp, &store, &server, 10).await;
    let restart = server.brain_restart_observer_for_test();
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let command: serde_json::Value = serde_json::from_str(&line).unwrap();
            let data = match command["type"].as_str().unwrap() {
                "get_available_models" => serde_json::json!({"models":[{"provider":"p","id":"m","name":"Model","reasoning":true}]}),
                "get_state" => serde_json::json!({"model":{"provider":"p","id":"m"},"thinkingLevel":"high","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
                "get_available_thinking_levels" => serde_json::json!({"levels":["off","high"]}),
                "set_model" => { assert_eq!(command["provider"], "p"); assert_eq!(command["modelId"], "m"); serde_json::json!({}) },
                "set_thinking_level" => { assert_eq!(command["level"], "high"); serde_json::json!({}) },
                other => panic!("unexpected RPC {other}"),
            };
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":command["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
        }
    });
    let model = nova_proto::ControlBrainModel { provider: "p".into(), model: "m".into(), level: "high".into() };
    client.send(&Envelope::new("set-model", "control", None, Message::ControlBrainModelSet(model.clone()))).await.unwrap();
    let mut changed = false;
    let mut result = false;
    while !changed || !result {
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected reply") };
        match reply.message {
            Message::ControlBrainModelChanged(v) => { assert_eq!(v, model); assert!(reply.r#ref.is_none()); changed = true; }
            Message::ControlBrainModelResult(v) => { assert_eq!(v, model); assert_eq!(reply.r#ref.as_deref(), Some("set-model")); result = true; }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(tokio::time::timeout(Duration::from_millis(200), old.next()).await.is_err());
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    let path = tmp.path().join("state/settings.json");
    let persisted = std::fs::read(&path).unwrap();
    let data: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
    assert_eq!(data["brain_model"], "p/m");
    assert_eq!(data["brain_thinking"], "high");
    client.send(&Envelope::new("selected-options", "control", None, Message::ControlBrainOptionsGet(nova_proto::ControlBrainOptionsGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    let Message::ControlBrainOptionsResult(options) = reply.message else { panic!("expected options") };
    let options = serde_json::to_value(options).unwrap();
    assert_eq!(options["selected"], serde_json::json!({"provider":"p","model":"m","level":"high"}));
    assert_eq!(options["current"], options["selected"]);
    assert!(store.list_audit().unwrap().iter().any(|e| e.action == "settings.brain_model.set" && e.outcome == "ok" && e.actor == "control:control"));
    client.send(&Envelope::new("same", "control", None, Message::ControlBrainModelSet(model.clone()))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    assert!(matches!(reply.message, Message::ControlBrainModelResult(v) if v == model));
    assert_eq!(std::fs::read(&path).unwrap(), persisted);
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    let bad = nova_proto::ControlBrainModel { model: "missing".into(), ..model };
    client.send(&Envelope::new("bad", "control", None, Message::ControlBrainModelSet(bad))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Invalid));
    assert_eq!(std::fs::read(&path).unwrap(), persisted);
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    let unsupported = nova_proto::ControlBrainModel { provider: "p".into(), model: "m".into(), level: "max".into() };
    client.send(&Envelope::new("bad-level", "control", None, Message::ControlBrainModelSet(unsupported))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Invalid));
    assert_eq!(std::fs::read(&path).unwrap(), persisted);
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    assert_eq!(store.list_audit().unwrap().iter().filter(|e| e.action == "settings.brain_model.set").count(), 1);
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn brain_model_second_set_is_promptly_busy() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let mut observer = second_control(&tmp, &store, &server).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let fake = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let mut entered = Some(entered_tx); let mut release = Some(release_rx);
        while let Some(line) = lines.next_line().await.unwrap() {
            let command: serde_json::Value = serde_json::from_str(&line).unwrap();
            let data = match command["type"].as_str().unwrap() {
                "get_available_models" => {
                    if let Some(tx) = entered.take() { let _ = tx.send(()); let _ = release.take().unwrap().await; }
                    serde_json::json!({"models":[{"provider":"p","id":"m","name":"M","reasoning":true}]})
                },
                "get_state" => serde_json::json!({"model":{"provider":"p","id":"m"},"thinkingLevel":"high","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
                "get_available_thinking_levels" => serde_json::json!({"levels":["off","high"]}),
                "set_model" | "set_thinking_level" => serde_json::json!({}),
                other => panic!("unexpected RPC {other}"),
            };
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":command["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
        }
    });
    let selection = nova_proto::ControlBrainModel { provider:"p".into(), model:"m".into(), level:"high".into() };
    client.send(&Envelope::new("first", "control", None, Message::ControlBrainModelSet(selection.clone()))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), entered_rx).await.unwrap().unwrap();
    observer.send(&Envelope::new("second", "control-b", None, Message::ControlBrainModelSet(selection))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_millis(500), next_reply(&mut observer)).await.expect("second request must get prompt busy") else { panic!() };
    assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Busy));
    release_tx.send(()).unwrap();
    loop { let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() }; if reply.r#ref.as_deref() == Some("first") { assert!(matches!(reply.message, Message::ControlBrainModelResult(_))); break; } }
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn brain_model_provider_busy_text_in_options_is_internal() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let cmd: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(cmd["type"], "get_available_models");
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":cmd["id"],"success":false,"error":"provider busy quota"})).as_bytes()).await.unwrap();
    });
    let selection = nova_proto::ControlBrainModel { provider:"p".into(), model:"m".into(), level:"high".into() };
    client.send(&Envelope::new("busy-text", "control", None, Message::ControlBrainModelSet(selection))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() };
    assert!(matches!(reply.message, Message::Error(error) if error.code == nova_proto::ErrorCode::Internal));
    assert!(std::fs::read(tmp.path().join("state/settings.json")).is_err());
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.brain_model.set"));
    fake.await.unwrap(); server.shutdown().await;
}

#[tokio::test]
async fn brain_model_idle_check_timeout_reports_busy() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines(); let mut states = 0;
        while let Some(line) = lines.next_line().await.unwrap() {
            let command: serde_json::Value = serde_json::from_str(&line).unwrap();
            let data = match command["type"].as_str().unwrap() {
                "get_available_models" => serde_json::json!({"models":[{"provider":"p","id":"m","name":"M","reasoning":true}]}),
                "get_available_thinking_levels" => serde_json::json!({"levels":["off","high"]}),
                "get_state" => { states += 1; if states == 2 { tokio::time::sleep(Duration::from_secs(8)).await; } serde_json::json!({"model":{"provider":"p","id":"m"},"thinkingLevel":"high","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}) },
                other => panic!("unexpected mutation {other}"),
            };
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":command["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
        }
    });
    let selection = nova_proto::ControlBrainModel { provider:"p".into(), model:"m".into(), level:"high".into() };
    client.send(&Envelope::new("timeout", "control", None, Message::ControlBrainModelSet(selection))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(7), next_reply(&mut client)).await.unwrap() else { panic!() };
    assert!(matches!(reply.message, Message::Error(error) if error.code == nova_proto::ErrorCode::Busy && error.message.contains("busy")));
    assert!(std::fs::read(tmp.path().join("state/settings.json")).is_err());
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.brain_model.set"));
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn disconnected_model_set_does_not_apply() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
    let selection = nova_proto::ControlBrainModel { provider:"p".into(), model:"m".into(), level:"high".into() };
    client.send(&Envelope::new("abandon", "control", None, Message::ControlBrainModelSet(selection))).await.unwrap();
    let command: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
    assert_eq!(command["type"], "get_available_models");
    drop(client);
    tokio::time::sleep(Duration::from_millis(300)).await;
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":command["id"],"success":true,"data":{"models":[{"provider":"p","id":"m","name":"M","reasoning":true}]}})).as_bytes()).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(300), lines.next_line()).await.is_err(), "disconnected request must not reach mutation");
    assert!(std::fs::read(tmp.path().join("state/settings.json")).is_err());
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.brain_model.set"));
    server.shutdown().await;
}

#[tokio::test]
async fn model_transaction_survives_disconnect_after_mutation_starts() {
    model_transaction_after_disconnect(false).await;
}

#[tokio::test]
async fn model_transaction_panic_replies_and_pushes_actual_state() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let mut observer = second_control(&tmp, &store, &server).await;
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    server.panic_next_model_transaction_for_test();
    let fake = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let line = lines.next_line().await.unwrap().unwrap();
        let cmd: serde_json::Value = serde_json::from_str(&line).unwrap(); assert_eq!(cmd["type"], "get_state");
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":cmd["id"],"success":true,"data":{"model":{"provider":"old","id":"model"},"thinkingLevel":"low"}})).as_bytes()).await.unwrap();
    });
    let selection = nova_proto::ControlBrainModel { provider:"new".into(), model:"model".into(), level:"high".into() };
    client.send(&Envelope::new("panic-model", "control", None, Message::ControlBrainModelSet(selection))).await.unwrap();
    let mut got_result = false;
    while !got_result {
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() };
        if reply.r#ref.as_deref() == Some("panic-model") { assert!(matches!(reply.message, Message::Error(error) if error.code == nova_proto::ErrorCode::Internal && error.message == "brain model transaction interrupted")); got_result = true; }
    }
    let Event::Message(push) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut observer)).await.unwrap() else { panic!() };
    assert!(matches!(push.message, Message::ControlBrainModelChanged(v) if v.provider == "old" && v.model == "model" && v.level == "low"));
    assert!(std::fs::read(tmp.path().join("state/settings.json")).is_err());
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.brain_model.set"));
    fake.await.unwrap(); server.shutdown().await;
}

#[tokio::test]
async fn shutdown_waits_for_detached_model_transaction() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, _store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
    let selection = nova_proto::ControlBrainModel { provider:"new".into(), model:"model".into(), level:"high".into() };
    client.send(&Envelope::new("shutdown-set", "control", None, Message::ControlBrainModelSet(selection))).await.unwrap();
    loop {
        let cmd: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
        let kind = cmd["type"].as_str().unwrap();
        if kind == "set_model" {
            let shutdown = tokio::spawn(server.shutdown());
            tokio::time::sleep(Duration::from_secs(6)).await;
            assert!(!shutdown.is_finished(), "shutdown must await the detached model transaction");
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":cmd["id"],"success":true,"data":{}})).as_bytes()).await.unwrap();
            for (kind, data) in [("set_thinking_level", serde_json::json!({})), ("get_state", serde_json::json!({"model":{"provider":"new","id":"model"},"thinkingLevel":"high"}))] {
                let cmd: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
                assert_eq!(cmd["type"], kind);
                w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":cmd["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
            }
            tokio::time::timeout(Duration::from_secs(3), shutdown).await.unwrap().unwrap();
            let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(tmp.path().join("state/settings.json")).unwrap()).unwrap();
            assert_eq!(saved["brain_model"], "new/model"); assert_eq!(saved["brain_thinking"], "high");
            break;
        }
        let data = match kind {
            "get_available_models" => serde_json::json!({"models":[{"provider":"new","id":"model","name":"M","reasoning":true}]}),
            "get_available_thinking_levels" => serde_json::json!({"levels":["off","low","high"]}),
            "get_state" => serde_json::json!({"model":{"provider":"old","id":"model"},"thinkingLevel":"low","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
            _ => panic!("unexpected RPC {kind}"),
        };
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":cmd["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
    }
}

#[tokio::test]
async fn failed_model_transaction_broadcasts_after_disconnect() {
    model_transaction_after_disconnect(true).await;
}

async fn model_transaction_after_disconnect(fail_model: bool) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let mut observer = second_control(&tmp, &store, &server).await;
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
    let selection = nova_proto::ControlBrainModel { provider:"new".into(), model:"model".into(), level:"high".into() };
    client.send(&Envelope::new("set-disconnect", "control", None, Message::ControlBrainModelSet(selection.clone()))).await.unwrap();
    let mut state_calls = 0;
    loop {
        let cmd: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
        let kind = cmd["type"].as_str().unwrap();
        if kind == "set_model" {
            drop(client);
            // Exceed the connection's 5 s request-drain timeout before completing the mutation.
            tokio::time::sleep(Duration::from_secs(6)).await;
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":cmd["id"],"success":!fail_model,"error":"model failed","data":{}})).as_bytes()).await.unwrap();
            break;
        }
        let data = match kind {
            "get_available_models" => serde_json::json!({"models":[{"provider":"new","id":"model","name":"M","reasoning":true}]}),
            "get_available_thinking_levels" => serde_json::json!({"levels":["off","low","high"]}),
            "get_state" => { state_calls += 1; serde_json::json!({"model":{"provider":"old","id":"model"},"thinkingLevel":"low","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}) },
            _ => panic!("unexpected RPC {kind}"),
        };
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":cmd["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
    }
    assert!(state_calls >= 2);
    if fail_model {
        let cmd: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
        assert_eq!(cmd["type"], "get_state");
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":cmd["id"],"success":true,"data":{"model":{"provider":"old","id":"model"},"thinkingLevel":"low"}})).as_bytes()).await.unwrap();
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut observer)).await.expect("failed transaction must broadcast actual state") else { panic!() };
        assert!(matches!(push.message, Message::ControlBrainModelChanged(v) if v.provider == "old" && v.model == "model" && v.level == "low"));
        assert!(std::fs::read(tmp.path().join("state/settings.json")).is_err());
        assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.brain_model.set"));
        server.shutdown().await;
        return;
    }
    for (kind, data) in [("set_thinking_level", serde_json::json!({})), ("get_state", serde_json::json!({"model":{"provider":"new","id":"model"},"thinkingLevel":"high","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}))] {
        let cmd: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
        assert_eq!(cmd["type"], kind);
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":cmd["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
    }
    let Event::Message(push) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut observer)).await.expect("detached transaction must broadcast") else { panic!() };
    assert!(matches!(push.message, Message::ControlBrainModelChanged(v) if v == selection));
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(tmp.path().join("state/settings.json")).unwrap()).unwrap();
    assert_eq!(saved["brain_model"], "new/model"); assert_eq!(saved["brain_thinking"], "high");
    assert!(store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.brain_model.set" && entry.outcome == "ok"));
    server.shutdown().await;
}

#[tokio::test]
async fn brain_model_live_waits_for_idle_and_reports_state() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let restart = server.brain_restart_observer_for_test();
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (commands_tx, mut commands_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release_tx, mut release_rx) = tokio::sync::watch::channel(false);
    let fake = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let mut applied = false;
        while let Some(line) = lines.next_line().await.unwrap() {
            let command: serde_json::Value = serde_json::from_str(&line).unwrap();
            let kind = command["type"].as_str().unwrap();
            commands_tx.send(kind.to_owned()).unwrap();
            let data = match kind {
                "get_available_models" => serde_json::json!({"models":[{"provider":"p","id":"m","name":"M","reasoning":true}]}),
                "get_available_thinking_levels" => serde_json::json!({"levels":["off","high"]}),
                "get_state" => serde_json::json!({"model":{"provider":"p","id":if applied {"actual"} else {"m"}},"thinkingLevel":if applied {"off"} else {"high"},"isStreaming":!*release_rx.borrow_and_update(),"isCompacting":false,"autoCompactionEnabled":true}),
                "set_model" => { assert!(*release_rx.borrow()); assert_eq!(command["provider"], "p"); assert_eq!(command["modelId"], "m"); serde_json::json!({}) },
                "set_thinking_level" => { assert_eq!(command["level"], "high"); applied = true; serde_json::json!({}) },
                _ => panic!("unexpected RPC {kind}"),
            };
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":command["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
        }
    });
    let selection = nova_proto::ControlBrainModel { provider:"p".into(), model:"m".into(), level:"high".into() };
    client.send(&Envelope::new("busy", "control", None, Message::ControlBrainModelSet(selection.clone()))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() };
    assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Busy));
    release_tx.send(true).unwrap();
    client.send(&Envelope::new("set", "control", None, Message::ControlBrainModelSet(selection))).await.unwrap();
    let mut kinds = Vec::new();
    let reply = loop {
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() };
        if reply.r#ref.as_deref() == Some("set") { break reply; }
    };
    while let Ok(kind) = commands_rx.try_recv() { kinds.push(kind); }
    assert!(kinds.windows(3).any(|w| w == ["set_model", "set_thinking_level", "get_state"]), "{kinds:?}");
    assert!(matches!(reply.message, Message::ControlBrainModelResult(v) if v.model == "actual" && v.level == "off"));
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(tmp.path().join("state/settings.json")).unwrap()).unwrap();
    assert_eq!(saved["brain_model"], "p/actual"); assert_eq!(saved["brain_thinking"], "off");
    let audits = store.list_audit().unwrap();
    let audit = audits.iter().find(|entry| entry.action == "settings.brain_model.set").unwrap();
    let params: serde_json::Value = serde_json::from_str(&audit.params_json).unwrap();
    assert_eq!(params["model"], "actual"); assert_eq!(params["level"], "off");
    assert!(tokio::time::timeout(Duration::from_millis(150), restart.notified()).await.is_err());
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn brain_model_persistence_failure_restores_live_state() {
    brain_model_persistence_failure(false).await;
}

#[tokio::test]
async fn brain_model_persistence_and_restore_failure_pushes_actual_state() {
    brain_model_persistence_failure(true).await;
}

async fn brain_model_persistence_failure(fail_restore: bool) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let mut observer = second_control(&tmp, &store, &server).await;
    let path = tmp.path().join("state/settings.json");
    std::fs::write(&path, r#"{"persona":"neutral","brain_model":"old/model","brain_thinking":"low"}"#).unwrap();
    let fake_path = path.clone();
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let mut current = "old"; let mut level = "low"; let mut first_apply = true;
        while let Some(line) = lines.next_line().await.unwrap() {
            let command: serde_json::Value = serde_json::from_str(&line).unwrap();
            let kind = command["type"].as_str().unwrap();
            let mut success = true;
            let data = match kind {
                "get_available_models" => serde_json::json!({"models":[{"provider":"new","id":"model","name":"M","reasoning":true}]}),
                "get_available_thinking_levels" => serde_json::json!({"levels":["off","low","high"]}),
                "get_state" => serde_json::json!({"model":{"provider":current,"id":"model"},"thinkingLevel":level,"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
                "set_model" => { if command["provider"] == "old" && fail_restore { success = false; } else if command["provider"] == "old" { current = "old"; } else { current = "new"; } serde_json::json!({}) },
                "set_thinking_level" => { if command["level"] == "high" { level = "high"; if first_apply { first_apply = false; std::fs::write(&fake_path, b"invalid settings").unwrap(); } } else { level = "low"; } serde_json::json!({}) },
                other => panic!("unexpected RPC {other}"),
            };
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":command["id"],"success":success,"error":"restore rejected","data":data})).as_bytes()).await.unwrap();
        }
    });
    let selection = nova_proto::ControlBrainModel { provider:"new".into(), model:"model".into(), level:"high".into() };
    client.send(&Envelope::new("set", "control", None, Message::ControlBrainModelSet(selection.clone()))).await.unwrap();
    let reply = loop { let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() }; if reply.r#ref.as_deref() == Some("set") { break reply; } };
    let Message::Error(error) = reply.message else { panic!("expected error") };
    assert!(error.message.contains("persist"), "{}", error.message);
    if fail_restore {
        assert!(error.message.contains("restor") && error.message.contains("new/model"), "{}", error.message);
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut observer)).await.unwrap() else { panic!() };
        assert!(matches!(push.message, Message::ControlBrainModelChanged(v) if v == selection));
    } else {
        assert!(error.message.contains("restored"), "{}", error.message);
        assert!(tokio::time::timeout(Duration::from_millis(150), next_reply(&mut observer)).await.is_err());
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"invalid settings");
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.brain_model.set" && entry.outcome == "ok"));
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn brain_model_apply_rollback_failures_leave_persisted_selection_unchanged() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    for branch in ["model", "level", "unavailable"] {
        let (tmp, store, server, mut client) = chat_fixture().await;
        let path = tmp.path().join("state/settings.json");
        let before = b"{\"persona\":\"neutral\",\"brain_model\":\"old/model\",\"brain_thinking\":\"low\"}";
        std::fs::write(&path, before).unwrap();
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
        let fake = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let mut current = String::from("old");
            let mut model_calls = 0;
            let mut level_calls = 0;
            while let Some(line) = lines.next_line().await.unwrap() {
                let command: serde_json::Value = serde_json::from_str(&line).unwrap();
                let mut success = true;
                let data = match command["type"].as_str().unwrap() {
                    "get_available_models" => serde_json::json!({"models":[{"provider":"new","id":"model","name":"M","reasoning":true}]}),
                    "get_available_thinking_levels" => serde_json::json!({"levels":["low","high"]}),
                    "get_state" => serde_json::json!({"model":if branch == "unavailable" && model_calls == 0 { serde_json::Value::Null } else { serde_json::json!({"provider":current,"id":"model"}) },"thinkingLevel":"low","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
                    "set_model" => {
                        model_calls += 1;
                        if model_calls == 2 && branch == "model" { success = false; }
                        else { current = command["provider"].as_str().unwrap().to_owned(); }
                        serde_json::json!({})
                    },
                    "set_thinking_level" => { level_calls += 1; success = false; serde_json::json!({}) },
                    other => panic!("unexpected RPC {other}"),
                };
                let error = if model_calls == 2 && level_calls == 1 { "restore model failed" } else if level_calls == 2 { "restore level failed" } else { "apply level failed" };
                w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":command["id"],"success":success,"error":error,"data":data})).as_bytes()).await.unwrap();
            }
        });
        let selection = nova_proto::ControlBrainModel { provider:"new".into(), model:"model".into(), level:"high".into() };
        client.send(&Envelope::new("set", "control", None, Message::ControlBrainModelSet(selection))).await.unwrap();
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() };
        let Message::Error(error) = reply.message else { panic!("expected error") };
        let expected = match branch {
            "model" => "brain command failed: brain command failed: apply level failed; previous model restoration failed: brain command failed: restore model failed",
            "level" => "brain command failed: brain command failed: apply level failed; previous level restoration failed: brain command failed: restore level failed",
            _ => "invalid brain protocol: brain command failed: apply level failed; previous model unavailable for restoration",
        };
        assert_eq!(error.code, nova_proto::ErrorCode::Internal);
        assert_eq!(error.message, expected);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "settings.brain_model.set" && e.outcome == "ok"));
        client.send(&Envelope::new("options", "control", None, Message::ControlBrainOptionsGet(nova_proto::ControlBrainOptionsGet {}))).await.unwrap();
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() };
        let Message::ControlBrainOptionsResult(options) = reply.message else { panic!("expected options") };
        let options = serde_json::to_value(options).unwrap();
        assert_eq!(options["selected"], serde_json::json!({"provider":"old","model":"model","level":"low"}));
        assert_eq!(options["current"], serde_json::json!({"provider":if branch == "level" {"old"} else {"new"},"model":"model","level":"low"}));
        fake.abort(); server.shutdown().await;
    }
}

#[tokio::test]
async fn brain_model_live_rpc_error_is_not_reported_applied() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let settings_path = tmp.path().join("state/settings.json");
    std::fs::write(&settings_path, r#"{"persona":"neutral","brain_model":"old/model","brain_thinking":"low"}"#).unwrap();
    let before = std::fs::read(&settings_path).unwrap();
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            let command: serde_json::Value = serde_json::from_str(&line).unwrap();
            let kind = command["type"].as_str().unwrap();
            let data = match kind {
                "get_available_models" => serde_json::json!({"models":[{"provider":"p","id":"m","name":"M","reasoning":true}]}),
                "get_available_thinking_levels" => serde_json::json!({"levels":["off","high"]}),
                "get_state" => serde_json::json!({"model":{"provider":"p","id":"m"},"thinkingLevel":"high","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
                "set_model" => serde_json::json!({}),
                _ => panic!("unexpected RPC {kind}"),
            };
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":command["id"],"success":kind != "set_model","error":"provider busy quota","data":data})).as_bytes()).await.unwrap();
        }
    });
    let selection = nova_proto::ControlBrainModel { provider:"p".into(), model:"m".into(), level:"high".into() };
    client.send(&Envelope::new("set", "control", None, Message::ControlBrainModelSet(selection))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() };
    assert_eq!(reply.r#ref.as_deref(), Some("set"));
    assert!(matches!(reply.message, Message::Error(error) if error.code == nova_proto::ErrorCode::Internal && error.message.contains("provider busy quota")));
    assert_eq!(std::fs::read(&settings_path).unwrap(), before);
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "settings.brain_model.set" && e.outcome == "ok"));
    assert!(tokio::time::timeout(Duration::from_millis(150), client.next()).await.is_err());
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn brain_model_selection_for_other_models() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, _store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let mut current = "current".to_owned(); let mut level = "high".to_owned();
        while let Ok(Some(line)) = lines.next_line().await {
            let command: serde_json::Value = serde_json::from_str(&line).unwrap();
            let data = match command["type"].as_str().unwrap() {
                "get_available_models" => serde_json::json!({"models":[{"provider":"p","id":"current","name":"Current","reasoning":true},{"provider":"p","id":"other","name":"Other","reasoning":true},{"provider":"p","id":"plain","name":"Plain","reasoning":false}]}),
                "get_state" => serde_json::json!({"model":{"provider":"p","id":current},"thinkingLevel":level,"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
                "set_model" => { current = command["modelId"].as_str().unwrap().into(); serde_json::json!({}) },
                "set_thinking_level" => { level = command["level"].as_str().unwrap().into(); serde_json::json!({}) },
                "get_available_thinking_levels" => serde_json::json!({"levels":["off","high"]}),
                other => panic!("unexpected RPC {other}"),
            };
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":command["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
        }
    });
    for (id, model, level, accepted) in [("other", "other", "max", true), ("reject", "plain", "high", false), ("plain", "plain", "off", true)] {
        let before = std::fs::read(tmp.path().join("state/settings.json")).ok();
        let selection = nova_proto::ControlBrainModel { provider: "p".into(), model: model.into(), level: level.into() };
        client.send(&Envelope::new(id, "control", None, Message::ControlBrainModelSet(selection.clone()))).await.unwrap();
        loop {
            let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() };
            if reply.r#ref.as_deref() != Some(id) { continue; }
            if accepted { assert!(matches!(reply.message, Message::ControlBrainModelResult(v) if v == selection)); }
            else { assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Invalid)); assert_eq!(std::fs::read(tmp.path().join("state/settings.json")).ok(), before); }
            break;
        }
    }
    fake.abort(); server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn brain_options_reports_actual_model_after_fallback() {
    fallback_selection_retry("bad").await;
}

#[cfg(unix)]
#[tokio::test]
async fn selecting_different_model_after_fallback_clears_note_and_passes_model() {
    fallback_selection_retry("good").await;
}

#[cfg(unix)]
async fn fallback_selection_retry(selected: &str) {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, store, server, mut client) = chat_fixture_prepared(Duration::from_secs(3600), nova_proto::PROTOCOL_MINOR, |state| {
        std::fs::write(state.join("settings.json"), r#"{"persona":"neutral","brain_model":"p/bad","brain_thinking":"high"}"#).unwrap();
        let env = nova_core::brain::BrainEnv::new(state);
        let path = env.launcher();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r##"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/attempts"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *set_model*) if [ ! -f "$HOME/repaired" ]; then if [ -f "$HOME/switched" ]; then printf '{"id":%s,"type":"response","success":false,"error":"restore failed"}\n' "$id"; continue; else touch "$HOME/switched"; fi; fi ;;
    *set_thinking_level*) if [ ! -f "$HOME/repaired" ]; then printf '{"id":%s,"type":"response","success":false,"error":"unsupported effort"}\n' "$id"; continue; fi ;;
  esac
  case "$line" in
    *get_available_models*) data='{"models":[{"provider":"p","id":"good","name":"Good","reasoning":true},{"provider":"p","id":"bad","name":"Bad","reasoning":true}]}' ;;
    *get_available_thinking_levels*) data='{"levels":["off","high"]}' ;;
    *) if [ -f "$HOME/switched" ]; then data='{"model":{"provider":"p","id":"bad"},"thinkingLevel":"high","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}'; else data='{"model":{"provider":"p","id":"good"},"thinkingLevel":"high","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}'; fi ;;
  esac
  printf '{"id":%s,"type":"response","success":true,"data":%s}\n' "$id" "$data"
done
"##).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }).await;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            client.send(&Envelope::new("get-options", "control", None, Message::ControlBrainOptionsGet(nova_proto::ControlBrainOptionsGet {}))).await.unwrap();
            let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
            if let Message::ControlBrainOptionsResult(options) = reply.message {
                assert_eq!(options.current.unwrap().model, "bad");
                assert_eq!(options.fallback.as_deref(), Some("el modelo configurado no se pudo aplicar; usando p/bad"));
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }).await.unwrap();
    let root = tmp.path().join("state/brain/root");
    let mut observer = second_control(&tmp, &store, &server).await;
    std::fs::write(root.join("repaired"), "").unwrap();
    let restart = server.brain_restart_observer_for_test();
    let model = nova_proto::ControlBrainModel { provider: "p".into(), model: selected.into(), level: "high".into() };
    client.send(&Envelope::new("retry", "control", None, Message::ControlBrainModelSet(model.clone()))).await.unwrap();
    loop {
        let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
        if reply.r#ref.as_deref() != Some("retry") { continue; }
        assert!(matches!(reply.message, Message::ControlBrainModelResult(v) if v.model == "bad" && v.level == "high"));
        break;
    }
    let Event::Message(push) = tokio::time::timeout(Duration::from_secs(3), observer.next()).await.unwrap().unwrap() else { panic!("expected model changed") };
    assert!(matches!(push.message, Message::ControlBrainModelChanged(v) if v.model == "bad"));
    let audits = store.list_audit().unwrap();
    let audit = audits.iter().find(|entry| entry.action == "settings.brain_model.set").expect("fallback retry is audited even when stored selection is unchanged");
    let params: serde_json::Value = serde_json::from_str(&audit.params_json).unwrap();
    assert_eq!(params["model"], "bad"); assert_eq!(params["level"], "high");
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            client.send(&Envelope::new("after-retry", "control", None, Message::ControlBrainOptionsGet(nova_proto::ControlBrainOptionsGet {}))).await.unwrap();
            let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
            if let Message::ControlBrainOptionsResult(options) = reply.message { assert_eq!(options.fallback, None); break; }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await.unwrap();
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn brain_model_clear_applies_startup_defaults_live() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, store, server, mut client) = chat_fixture_prepared(Duration::from_secs(3600), nova_proto::PROTOCOL_MINOR, |state| {
        std::fs::write(state.join("settings.json"), r#"{"persona":"neutral","brain_model":"p/selected","brain_thinking":"high"}"#).unwrap();
        let env = nova_core::brain::BrainEnv::new(state);
        let path = env.launcher(); std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r##"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$HOME/commands"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *get_state*) data='{"model":{"provider":"default","id":"base"},"thinkingLevel":"low","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}' ;;
    *get_available_models*) data='{"models":[{"provider":"default","id":"base","name":"Base","reasoning":true}]}' ;;
    *get_available_thinking_levels*) data='{"levels":["off","low"]}' ;;
    *) data='{}' ;;
  esac
  printf '{"id":%s,"type":"response","success":true,"data":%s}\n' "$id" "$data"
done
"##).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }).await;
    let root = tmp.path().join("state/brain/root");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let commands = std::fs::read_to_string(root.join("commands")).unwrap_or_default();
            if commands.contains("set_thinking_level") { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before = std::fs::read_to_string(root.join("commands")).unwrap().lines().count();
    let clear = nova_proto::ControlBrainModel { provider:"".into(), model:"".into(), level:"off".into() };
    let mut observer = second_control(&tmp, &store, &server).await;
    client.send(&Envelope::new("clear-live", "control", None, Message::ControlBrainModelSet(clear.clone()))).await.unwrap();
    loop { let Event::Message(reply) = next_reply(&mut client).await else { panic!() }; if reply.r#ref.as_deref() == Some("clear-live") { assert!(matches!(reply.message, Message::ControlBrainModelResult(v) if v == clear)); break; } }
    let Event::Message(push) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut observer)).await.unwrap() else { panic!("expected push") };
    assert!(matches!(push.message, Message::ControlBrainModelChanged(v) if v == clear));
    let audit = store.list_audit().unwrap().into_iter().find(|entry| entry.action == "settings.brain_model.set").unwrap();
    let params: serde_json::Value = serde_json::from_str(&audit.params_json).unwrap();
    assert_eq!(params["provider"], ""); assert_eq!(params["model"], ""); assert_eq!(params["level"], "off");
    let commands = std::fs::read_to_string(root.join("commands")).unwrap();
    let after: Vec<serde_json::Value> = commands.lines().skip(before).map(|line| serde_json::from_str(line).unwrap()).collect();
    assert!(after.iter().any(|cmd| cmd["type"] == "set_model" && cmd["provider"] == "default" && cmd["modelId"] == "base"));
    assert!(after.iter().any(|cmd| cmd["type"] == "set_thinking_level" && cmd["level"] == "low"));
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(tmp.path().join("state/settings.json")).unwrap()).unwrap();
    assert!(data.get("brain_model").is_none());
    client.send(&Envelope::new("after-clear-options", "control", None, Message::ControlBrainOptionsGet(nova_proto::ControlBrainOptionsGet {}))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() };
    let Message::ControlBrainOptionsResult(options) = reply.message else { panic!("expected options") };
    let options = serde_json::to_value(options).unwrap();
    assert!(options.get("selected").is_some());
    assert!(options["selected"].is_null());
    assert_eq!(options["current"], serde_json::json!({"provider":"default","model":"base","level":"low"}));
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn brain_model_clear_works_without_brain() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, store, server, mut client) = chat_fixture().await;
    let path = tmp.path().join("state/settings.json");
    std::fs::write(&path, r#"{"persona":"neutral","brain_model":"p/bad","brain_thinking":"high"}"#).unwrap();
    let restart = server.brain_restart_observer_for_test();
    let clear = nova_proto::ControlBrainModel { provider: "".into(), model: "".into(), level: "off".into() };
    client.send(&Envelope::new("clear", "control", None, Message::ControlBrainModelSet(clear.clone()))).await.unwrap();
    let mut changed = false;
    let mut result = false;
    while !changed || !result {
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!() };
        match reply.message {
            Message::ControlBrainModelChanged(v) => { assert_eq!(v, clear); changed = true; },
            Message::ControlBrainModelResult(v) => { assert_eq!(v, clear); assert_eq!(reply.r#ref.as_deref(), Some("clear")); result = true; },
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(data, serde_json::json!({"persona":"neutral"}));
    assert!(store.list_audit().unwrap().iter().any(|e| e.action == "settings.brain_model.set" && e.outcome == "ok"));
    let env = nova_core::brain::BrainEnv::new(&tmp.path().join("state"));
    let launcher = env.launcher();
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    std::fs::write(&launcher, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$HOME/clear-args\"\nwhile IFS= read -r line; do id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p'); printf '{\"id\":%s,\"type\":\"response\",\"success\":true,\"data\":{\"isStreaming\":false,\"isCompacting\":false,\"autoCompactionEnabled\":true}}\\n' \"$id\"; done\n").unwrap();
    std::fs::set_permissions(launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        let args = env.root.join("clear-args");
        while !args.exists() { tokio::time::sleep(Duration::from_millis(20)).await; }
        let args = std::fs::read_to_string(args).unwrap();
        assert!(!args.contains("--model"));
        assert!(!args.contains("--thinking"));
        assert!(args.contains("--continue"));
    }).await.unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn brain_options_without_brain_reports_unavailable() {
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    client.send(&Envelope::new("options", "control", None, Message::ControlBrainOptionsGet(nova_proto::ControlBrainOptionsGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    let Message::Error(error) = reply.message else { panic!("expected error") };
    assert_eq!(serde_json::to_value(error.code).unwrap(), "unavailable");
    assert_eq!(error.message, "brain is not running (run nova-core brain setup)");
    let model = nova_proto::ControlBrainModel { provider: "p".into(), model: "m".into(), level: "high".into() };
    client.send(&Envelope::new("set", "control", None, Message::ControlBrainModelSet(model))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    let Message::Error(error) = reply.message else { panic!("expected error") };
    assert_eq!(serde_json::to_value(error.code).unwrap(), "unavailable");
    assert_eq!(error.message, "brain is not running (run nova-core brain setup)");
    server.shutdown().await;
}

#[tokio::test]
async fn quiet_operator_initial_state() {
    use serde_json::json;
    let (tmp, _store, server, _client) = chat_fixture().await;
    let path = tmp.path().join("state/operator.sock");
    let response = desktop_call(&path, json!({"id":1,"op":"quiet.get"})).await;
    assert_eq!(response["id"], 1);
    assert_eq!(response["ok"], true);
    assert_eq!(response["quiet"]["revision"], 0);
    assert_eq!(response["quiet"]["tz"], "Europe/Madrid");
    assert_eq!(response["quiet"]["schedules"], json!([]));
    assert_eq!(response["quiet"]["manual"], json!([]));
    assert!(response["quiet"]["devices"].is_array());
    server.shutdown().await;
}

#[tokio::test]
async fn quiet_connection_snapshot() {
    let (tmp, store, server, _client) = chat_fixture().await;
    let mut control = named_control_connect(
        &tmp, &store, &server, "quiet-new", 15, false, "linux",
    ).await;
    let event = tokio::time::timeout(Duration::from_secs(3), next_quiet_event(&mut control))
        .await.unwrap();
    assert!(matches!(event, Event::Message(e)
        if matches!(e.message, Message::ControlQuietChanged(ref r) if r.snapshot.revision == 0)));
    server.shutdown().await;
}

#[tokio::test]
async fn quiet_control_operations_and_push() {
    use nova_proto::{ControlQuietGet, ControlQuietScheduleRemove, ControlQuietScheduleSave};
    use nova_proto::{ControlQuietSetManual, QuietScheduleWire, QuietTarget};
    use serde_json::json;
    let (tmp, store, server, _client) =
        chat_fixture_with_minor(Duration::from_secs(3600), 14).await;
    let mut a = named_control_with_minor(&tmp, &store, &server, "quiet-a", 15).await;
    let mut b = named_control_with_minor(&tmp, &store, &server, "quiet-b", 15).await;
    let mut old = named_control_with_minor(&tmp, &store, &server, "quiet-old", 14).await;
    let requests = vec![
        Message::ControlQuietGet(ControlQuietGet {}),
        Message::ControlQuietSetManual(ControlQuietSetManual {
            targets: vec![QuietTarget::Device("quiet-a".into())], on: true,
        }),
        Message::ControlQuietScheduleSave(ControlQuietScheduleSave {
            schedule: QuietScheduleWire {
                id: String::new(), name: "night".into(), days: vec![1],
                start: "00:00".into(), end: "07:30".into(),
                devices: vec![QuietTarget::All], enabled: true,
            },
        }),
    ];
    let mut schedule_id = String::new();
    for (index, request) in requests.into_iter().enumerate() {
        let id = format!("quiet-{index}");
        a.send(&Envelope::new(&id, "quiet-a", None, request)).await.unwrap();
        loop {
            let Event::Message(reply) = next_quiet_event(&mut a).await else { continue };
            if reply.r#ref.as_deref() != Some(&id) { continue; }
            let Message::ControlQuietResult(result) = reply.message else { panic!("wrong reply") };
            assert!(result.ok, "{:?}", result);
            let snapshot = result.snapshot.unwrap();
            if index == 1 { assert!(snapshot.state.active); }
            if index == 2 { schedule_id = snapshot.schedules[0].id.clone(); }
            break;
        }
    }
    a.send(&Envelope::new("remove", "quiet-a", None,
        Message::ControlQuietScheduleRemove(ControlQuietScheduleRemove { id: schedule_id })))
        .await.unwrap();
    loop {
        let Event::Message(reply) = next_quiet_event(&mut a).await else { continue };
        if reply.r#ref.as_deref() != Some("remove") { continue; }
        assert!(matches!(reply.message, Message::ControlQuietResult(r)
            if r.ok && r.snapshot.as_ref().unwrap().schedules.is_empty()));
        break;
    }
    for _ in 0..3 {
        let Event::Message(reply) = next_quiet_event(&mut b).await else { panic!() };
        assert!(matches!(reply.message, Message::ControlQuietChanged(r)
            if !r.snapshot.state.active));
    }
    let response = desktop_call(&tmp.path().join("state/operator.sock"), json!({
        "id":0,"op":"quiet.set","targets":["quiet-a"],"on":false
    })).await;
    assert_eq!(response["ok"], true);
    for peer in [&mut a, &mut b] {
        let Event::Message(reply) = next_quiet_event(peer).await else { panic!() };
        assert!(matches!(reply.message, Message::ControlQuietChanged(r)
            if !r.snapshot.state.active));
    }
    let response = desktop_call(&tmp.path().join("state/operator.sock"), json!({
        "id":1,"op":"quiet.set","targets":["quiet-b"],"on":true
    })).await;
    assert_eq!(response["ok"], true);
    for (peer, active) in [(&mut a, false), (&mut b, true)] {
        let Event::Message(reply) = next_quiet_event(peer).await else { panic!() };
        assert!(matches!(reply.message, Message::ControlQuietChanged(r)
            if r.snapshot.state.active == active));
    }
    let same = desktop_call(&tmp.path().join("state/operator.sock"), json!({
        "id":2,"op":"quiet.set","targets":["quiet-b"],"on":true
    })).await;
    assert_eq!(same["ok"], true);
    assert!(tokio::time::timeout(Duration::from_millis(200), b.next()).await.is_err());
    assert!(tokio::time::timeout(Duration::from_millis(200), old.next()).await.is_err());
    old.send(&Envelope::new("style", "quiet-old", None,
        Message::ControlStyleGet(nova_proto::ControlStyleGet {}))).await.unwrap();
    let Event::Message(reply) = next_quiet_event(&mut old).await else { panic!() };
    assert!(matches!(reply.message, Message::ControlStyleResult(_)));
    server.shutdown().await;
}

#[tokio::test]
async fn quiet_terminal_forbidden_schedules() {
    use nova_proto::{ControlQuietScheduleRemove, ControlQuietScheduleSave, QuietScheduleWire};
    use nova_proto::QuietTarget;
    let (tmp, store, server, _client) =
        chat_fixture_with_minor(Duration::from_secs(3600), 14).await;
    let mut terminal = named_control_connect(
        &tmp, &store, &server, "quiet-terminal", 15, true, "esp32",
    ).await;
    let requests = [
        Message::ControlQuietScheduleSave(ControlQuietScheduleSave {
            schedule: QuietScheduleWire {
                id: String::new(), name: "night".into(), days: vec![1],
                start: "00:00".into(), end: "07:30".into(),
                devices: vec![QuietTarget::All], enabled: true,
            },
        }),
        Message::ControlQuietScheduleRemove(ControlQuietScheduleRemove { id: "missing".into() }),
    ];
    for request in requests {
        terminal.send(&Envelope::new("reject", "quiet-terminal", None, request)).await.unwrap();
        let Event::Message(reply) = next_reply(&mut terminal).await else { panic!() };
        let Message::ControlQuietResult(result) = reply.message else { panic!("wrong reply") };
        assert!(!result.ok);
        assert!(result.snapshot.is_none());
        assert_eq!(result.code.as_deref(), Some("forbidden"));
        assert_eq!(result.message.as_deref(), Some("Cambia los horarios desde el móvil o el PC"));
    }
    assert!(store.get_setting("quiet.config").unwrap().is_none());
    terminal.send(&Envelope::new("get", "quiet-terminal", None,
        Message::ControlQuietGet(nova_proto::ControlQuietGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut terminal).await else { panic!() };
    assert!(matches!(reply.message, Message::ControlQuietResult(r) if r.ok));
    terminal.send(&Envelope::new("set", "quiet-terminal", None,
        Message::ControlQuietSetManual(nova_proto::ControlQuietSetManual {
            targets: vec![QuietTarget::All], on: true,
        }))).await.unwrap();
    loop {
        let Event::Message(reply) = next_reply(&mut terminal).await else { continue };
        if reply.r#ref.as_deref() != Some("set") { continue; }
        assert!(matches!(reply.message, Message::ControlQuietResult(r)
            if r.ok && r.snapshot.as_ref().unwrap().state.active));
        break;
    }
    server.shutdown().await;
}

#[tokio::test]
async fn quiet_operator_changes() {
    use serde_json::json;
    let (tmp, _store, server, _client) = chat_fixture().await;
    let path = tmp.path().join("state/operator.sock");
    let on = desktop_call(&path, json!({"id":1,"op":"quiet.set",
        "targets":["all"],"on":true})).await;
    assert_eq!(on["ok"], true);
    let devices = on["quiet"]["devices"].as_array().unwrap();
    assert!(!devices.is_empty());
    assert!(devices.iter().all(|d| d["active"] == true && d["source"] == "manual"));
    let id = devices[0]["id"].as_str().unwrap();
    let off = desktop_call(&path, json!({"id":2,"op":"quiet.set",
        "targets":[id],"on":false})).await;
    assert_eq!(off["ok"], true);
    for device in off["quiet"]["devices"].as_array().unwrap() {
        assert_eq!(device["active"], device["id"] != id);
    }
    let mut schedule = json!({"id":"","name":"night","days":[1,3,5],
        "start":"00:00","end":"07:30","targets":["terminals"],"enabled":true});
    let saved = desktop_call(&path, json!({"id":3,"op":"quiet.schedule_save",
        "schedule":schedule})).await;
    assert_eq!(saved["ok"], true);
    schedule["id"] = saved["quiet"]["schedules"][0]["id"].clone();
    let read = desktop_call(&path, json!({"id":4,"op":"quiet.get"})).await;
    assert_eq!(read["quiet"]["schedules"][0], schedule);
    schedule["name"] = json!("edited");
    let edited = desktop_call(&path, json!({"id":5,"op":"quiet.schedule_save",
        "schedule":schedule})).await;
    assert_eq!(edited["quiet"]["schedules"][0], schedule);
    let removed = desktop_call(&path, json!({"id":6,"op":"quiet.schedule_remove",
        "schedule_id":schedule["id"]})).await;
    assert_eq!(removed["ok"], true);
    assert_eq!(removed["quiet"]["schedules"], json!([]));
    let before = removed["quiet"].clone();
    for (request, message) in [
        (json!({"id":7,"op":"quiet.set","targets":["missing"],"on":true}),
            "No conozco ese dispositivo"),
        (json!({"id":7,"op":"quiet.schedule_remove","schedule_id":"missing"}),
            "Ese horario no existe"),
        (json!({"id":7,"op":"quiet.set","targets":["all"],"on":true,"extra":1}),
            "invalid quiet request"),
        (json!({"id":7,"op":"quiet.set","targets":["all"],"on":"true"}),
            "invalid quiet request"),
        (json!({"id":7,"op":"quiet.schedule_remove","schedule_id":1}),
            "invalid quiet request"),
        (json!({"id":7,"op":"quiet.schedule_save","schedule":{
            "id":"","name":"","days":[1],"start":"00:00","end":"07:30",
            "targets":["all"],"enabled":true}}), "Horario no válido"),
        (json!({"id":7,"op":"quiet.schedule_save","schedule":{
            "id":"","name":"night","days":[1],"start":"00:00","end":"07:30",
            "targets":["all"],"enabled":true,"extra":1}}), "invalid quiet request"),
    ] {
        let response = desktop_call(&path, request).await;
        assert_eq!(response["error"], json!({"code":"invalid","message":message}));
        let state = desktop_call(&path, json!({"id":8,"op":"quiet.get"})).await;
        assert_eq!(state["quiet"], before);
    }
    server.shutdown().await;
}

#[tokio::test]
async fn quiet_brain_audits_turn_origin() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (tmp, store, server, _control, _node) = session_fixture().await;
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    let dir = tmp.path().join("state");
    let full = dir.join("operator.sock");
    let created = desktop_call(&full, json!({"id":1,"op":"schedule","action":"create",
        "name":"test","instruction":"test","cron":"0 0 * * *"})).await;
    assert_eq!(created["ok"], true);
    let run = desktop_call(&full, json!({"id":2,"op":"schedule","action":"run_now",
        "task_id":created["task"]["id"]})).await;
    assert_eq!(run["ok"], true);
    let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let brain = dir.join("brain/ipc/operator.sock");
    assert_eq!(desktop_call(&brain, json!({"id":3,"op":"quiet.set", "actor":"operator",
        "targets":["all"],"on":true})).await["ok"], true);
    let audit = store.list_audit().unwrap();
    let entry = audit.iter().rev().find(|row| row.action == "settings.quiet.set").unwrap();
    assert_eq!(entry.actor, "schedule");
    server.shutdown().await;
}

#[tokio::test]
async fn quiet_brain_untrusted_turn() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (tmp, _store, server, _control, _node) = session_fixture().await;
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    let dir = tmp.path().join("state");
    let full = dir.join("operator.sock");
    let created = desktop_call(&full, json!({"id":1,"op":"schedule","action":"create",
        "name":"test","instruction":"test","cron":"0 0 * * *"})).await;
    assert_eq!(created["ok"], true);
    let run = desktop_call(&full, json!({"id":2,"op":"schedule","action":"run_now",
        "task_id":created["task"]["id"]})).await;
    assert_eq!(run["ok"], true);
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(prompt["type"], "prompt");
    let brain = dir.join("brain/ipc/operator.sock");
    assert_eq!(desktop_call(&brain, json!({"id":3,"op":"quiet.get"})).await["ok"], true);
    assert_eq!(desktop_call(&brain, json!({"id":9,"op":"weather.get"})).await,
        json!({"id":9,"ok":true,"needs_place":true}));
    assert_eq!(desktop_call(&brain, json!({"id":4,"op":"quiet.set",
        "targets":["all"],"on":true})).await["ok"], true);
    for request in [
        json!({"id":5,"op":"quiet.schedule_save","schedule":{}}),
        json!({"id":6,"op":"quiet.schedule_remove","schedule_id":"missing"}),
    ] {
        let reply = desktop_call(&brain, request).await;
        assert_eq!(reply["error"]["code"], "forbidden");
        assert_eq!(reply["error"]["message"],
            "Desde este dispositivo no puedo hacer eso. Pídemelo desde el móvil o el PC.");
    }
    server.shutdown().await;
}

#[tokio::test]
async fn style_operator_order_and_reconnect() {
    use serde_json::json;
    use nova_proto::{ControlStyleGet, StyleAvatar};
    let (tmp, store, server, _client) = chat_fixture().await;
    let mut a = named_control_with_minor(&tmp, &store, &server, "style-op-a", 14).await;
    let mut b = named_control_with_minor(&tmp, &store, &server, "style-op-b", 14).await;
    let path = tmp.path().join("state/operator.sock");
    store.set_setting("style.avatar", "unreadable").unwrap();
    assert_eq!(desktop_call(&path, json!({"id":1,"op":"style.get"})).await["avatar"], "pablo");
    for (actor, avatar) in [("mcp", "gentleman"), ("operator", "pablo")] {
        let response = desktop_call(&path, json!({"id":1,"op":"style.set","actor":actor,"avatar":avatar})).await;
        assert_eq!(response["ok"], true);
        assert_eq!(response["avatar"], avatar);
    }
    for peer in [&mut a, &mut b] {
        for avatar in [StyleAvatar::Gentleman, StyleAvatar::Pablo] {
            let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), next_reply(peer)).await.unwrap() else { panic!() };
            assert!(matches!(e.message, Message::ControlStyleChanged(r) if r.avatar == avatar));
        }
    }
    assert_eq!(store.get_setting("style.avatar").unwrap().as_deref(), Some("pablo"));
    let entries: Vec<_> = store.list_audit().unwrap().into_iter().filter(|e| e.action == "settings.style.set").collect();
    assert_eq!(entries.iter().map(|e| e.actor.as_str()).collect::<Vec<_>>(), vec!["mcp", "operator"]);
    drop(a);
    let mut reconnected = named_control_with_minor(&tmp, &store, &server, "style-op-later", 14).await;
    reconnected.send(&Envelope::new("get", "style-op-later", None, Message::ControlStyleGet(ControlStyleGet {}))).await.unwrap();
    loop {
        let Event::Message(e) = next_reply(&mut reconnected).await else { continue };
        if e.r#ref.as_deref() == Some("get") {
            assert!(matches!(e.message, Message::ControlStyleResult(r) if r.avatar == StyleAvatar::Pablo));
            break;
        }
    }
    server.shutdown().await;
}

#[tokio::test]
async fn style_control_persists_broadcasts_and_validates() {
    use nova_proto::{ControlStyleGet, ControlStyleSet, StyleAvatar};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let mut second = named_control_with_minor(&tmp, &store, &server, "style-b", 14).await;
    let mut third = named_control_with_minor(&tmp, &store, &server, "style-c", 14).await;
    let mut old = named_control_with_minor(&tmp, &store, &server, "style-old", 13).await;
    let restart = server.brain_restart_observer_for_test();
    let settings = std::fs::read(tmp.path().join("state/settings.json")).ok();
    client.send(&Envelope::new("get-style", "control", None, Message::ControlStyleGet(ControlStyleGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    assert!(matches!(reply.message, Message::ControlStyleResult(r) if r.avatar == StyleAvatar::Pablo));
    client.send(&Envelope::new("set-style", "control", None, Message::ControlStyleSet(ControlStyleSet { avatar: StyleAvatar::Gentleman }))).await.unwrap();
    let mut got_result = false;
    let mut got_push = false;
    while !got_result || !got_push {
        let Event::Message(e) = next_reply(&mut client).await else { continue };
        match e.message {
            Message::ControlStyleResult(r) => { assert_eq!(r.avatar, StyleAvatar::Gentleman); got_result = true; }
            Message::ControlStyleChanged(r) => { assert_eq!(r.avatar, StyleAvatar::Gentleman); got_push = true; }
            other => panic!("unexpected {other:?}"),
        }
    }
    for peer in [&mut second, &mut third] {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), next_reply(peer)).await.unwrap() else { panic!() };
        assert!(matches!(e.message, Message::ControlStyleChanged(r) if r.avatar == StyleAvatar::Gentleman));
    }
    assert!(tokio::time::timeout(Duration::from_millis(200), old.next()).await.is_err());
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    assert_eq!(std::fs::read(tmp.path().join("state/settings.json")).ok(), settings);
    assert_eq!(store.get_setting("style.avatar").unwrap().as_deref(), Some("gentleman"));
    let reopened = Store::open(tmp.path().join("state/core.db")).unwrap();
    assert_eq!(reopened.get_setting("style.avatar").unwrap().as_deref(), Some("gentleman"));
    let count = store.list_audit().unwrap().iter().filter(|a| a.action == "settings.style.set").count();
    assert_eq!(count, 1);
    for (id, avatar) in [("same", StyleAvatar::Gentleman), ("invalid", StyleAvatar::Unknown)] {
        client.send(&Envelope::new(id, "control", None, Message::ControlStyleSet(ControlStyleSet { avatar }))).await.unwrap();
        let Event::Message(e) = next_reply(&mut client).await else { panic!() };
        if id == "same" { assert!(matches!(e.message, Message::ControlStyleResult(_))); }
        else { assert!(matches!(e.message, Message::Error(ref error) if error.code == nova_proto::ErrorCode::Invalid)); }
    }
    assert!(tokio::time::timeout(Duration::from_millis(200), second.next()).await.is_err());
    assert_eq!(store.get_setting("style.avatar").unwrap().as_deref(), Some("gentleman"));
    assert_eq!(store.list_audit().unwrap().iter().filter(|a| a.action == "settings.style.set").count(), count);
    server.shutdown().await;
}

#[tokio::test]
async fn voice_devices_get_lists_online_control() {
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    client.send(&Envelope::new("voice-list", "control", None, Message::ControlVoiceDevicesGet(nova_proto::ControlVoiceDevicesGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected reply") };
    assert_eq!(reply.r#ref.as_deref(), Some("voice-list"));
    assert!(matches!(reply.message, Message::ControlVoiceDevicesResult(r) if r.devices.iter().any(|d| d.id == "control" && d.online)));
    server.shutdown().await;
}

#[tokio::test]
async fn voice_devices_filter_stored_nodes() {
    let (_tmp, store, server, mut client) = chat_fixture().await;
    for (id, role, status) in [("offline-control", Role::Control, NodeStatus::Offline), ("revoked-control", Role::Control, NodeStatus::Revoked), ("ordinary-node", Role::Node, NodeStatus::Offline)] {
        store.insert_node(&Node { id: id.into(), display_name: id.into(), parent_id: None, os: "linux".into(), user: "u".into(), host: "h".into(), fingerprint: id.into(), role, status, bound_at: 0, last_seen: None, client_version: None, inventory_json: None }).unwrap();
    }
    client.send(&Envelope::new("filtered", "control", None, Message::ControlVoiceDevicesGet(nova_proto::ControlVoiceDevicesGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    assert_eq!(reply.r#ref.as_deref(), Some("filtered"));
    let Message::ControlVoiceDevicesResult(result) = reply.message else { panic!() };
    assert!(result.devices.iter().any(|d| d.id == "control" && d.online));
    assert!(result.devices.iter().any(|d| d.id == "offline-control" && !d.online));
    assert!(!result.devices.iter().any(|d| d.id == "revoked-control" || d.id == "ordinary-node"));
    server.shutdown().await;
}

#[tokio::test]
async fn voice_groups_roundtrip_broadcast_and_errors() {
    use nova_proto::{ControlVoiceGroupDelete, ControlVoiceGroupPut, ErrorCode};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let mut second = second_control_with_minor(&tmp, &store, &server, 20).await;
    let mut old = named_control_with_minor(&tmp, &store, &server, "voice-old", 19).await;
    store.set_setting("approvals.device.control", "1").unwrap();
    let put = |id: Option<String>, name: &str, devices: Vec<String>| Message::ControlVoiceGroupPut(ControlVoiceGroupPut { id, name: name.into(), devices });
    let mut group_id = String::new();
    for (request, name) in [("create", "Sala"), ("rename", "Cocina"), ("delete", "")] {
        let message = match request {
            "create" => put(None, name, vec!["control".into()]),
            "rename" => put(Some(group_id.clone()), name, vec!["control".into()]),
            _ => Message::ControlVoiceGroupDelete(ControlVoiceGroupDelete { id: group_id.clone() }),
        };
        client.send(&Envelope::new(request, "control", None, message)).await.unwrap();
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), async { loop {
            let event = next_reply(&mut client).await;
            if matches!(&event, Event::Message(e) if e.r#ref.as_deref() == Some(request)) { break event; }
        }}).await.unwrap() else { panic!() };
        assert_eq!(reply.r#ref.as_deref(), Some(request));
        let Message::ControlVoiceDevicesResult(result) = reply.message else { panic!("expected voice result") };
        if request == "delete" { assert!(result.groups.is_empty()); } else {
            assert_eq!(result.groups.len(), 1);
            assert_eq!(result.groups[0].name, name);
            assert_eq!(result.groups[0].devices, vec!["control"]);
            group_id = result.groups[0].id.clone();
        }
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(3), async { loop {
            let event = next_reply(&mut second).await;
            if matches!(&event, Event::Message(e) if matches!(e.message, Message::ControlVoiceDevicesResult(_))) { break event; }
        }}).await.unwrap() else { panic!() };
        assert_eq!(push.r#ref, None);
        assert!(matches!(push.message, Message::ControlVoiceDevicesResult(r) if r == result));
        assert!(tokio::time::timeout(Duration::from_millis(200), async { loop {
            if let Event::Message(e) = next_reply(&mut old).await { if matches!(e.message, Message::ControlVoiceDevicesResult(_)) { break; } }
        }}).await.is_err());
    }
    old.send(&Envelope::new("old-get", "voice-old", None, Message::ControlVoiceDevicesGet(nova_proto::ControlVoiceDevicesGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut old).await else { panic!() };
    assert_eq!(reply.r#ref.as_deref(), Some("old-get"));
    assert!(matches!(reply.message, Message::Error(e) if e.code == ErrorCode::Unsupported));
    client.send(&Envelope::new("seed", "control", None, put(None, "Sala", vec![]))).await.unwrap();
    let reply = loop { if let Event::Message(reply) = next_reply(&mut client).await { if reply.r#ref.as_deref() == Some("seed") { break reply; } } };
    let Message::ControlVoiceDevicesResult(seed) = reply.message else { panic!() };
    for (id, message, code, text) in [
        ("duplicate", put(None, "sala", vec![]), ErrorCode::Invalid, "Ya existe un grupo con ese nombre"),
        ("device", put(None, "Other", vec!["missing".into()]), ErrorCode::Invalid, "Dispositivo desconocido: missing"),
        ("group", Message::ControlVoiceGroupDelete(ControlVoiceGroupDelete { id: "missing".into() }), ErrorCode::NotFound, "El grupo no existe"),
    ] {
        client.send(&Envelope::new(id, "control", None, message)).await.unwrap();
        let reply = loop { if let Event::Message(reply) = next_reply(&mut client).await { if reply.r#ref.as_deref() == Some(id) { break reply; } } };
        assert_eq!(reply.r#ref.as_deref(), Some(id));
        assert!(matches!(reply.message, Message::Error(e) if e.code == code && e.message == text));
    }
    client.send(&Envelope::new("check", "control", None, Message::ControlVoiceDevicesGet(nova_proto::ControlVoiceDevicesGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    assert!(matches!(reply.message, Message::ControlVoiceDevicesResult(r) if r.groups == seed.groups));
    server.shutdown().await;
}

async fn voice_reply(client: &mut nova_link::Session, id: &str) -> Envelope {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(reply) = next_reply(client).await {
                if reply.r#ref.as_deref() == Some(id) { return reply; }
            }
        }
    }).await.unwrap()
}

#[tokio::test]
async fn voice_corrupt_group_does_not_block_revocation() {
    let (tmp, store, server, _client) = chat_fixture().await;
    rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap().execute("INSERT INTO voice_groups(id,name,devices_json,updated_at) VALUES ('broken','Broken','invalid',0)", []).unwrap();
    let response = desktop_call(&tmp.path().join("state/operator.sock"), serde_json::json!({"id":1,"op":"node.revoke","node_id":"control"})).await;
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(store.get_node("control").unwrap().status, NodeStatus::Revoked);
    assert!(store.list_certificates("control").unwrap().iter().all(|cert| cert.revoked_at.is_some()));
    server.shutdown().await;
}

#[tokio::test]
async fn voice_group_writes_refuse_non_approver() {
    use nova_proto::{ControlVoiceDevicesGet, ControlVoiceGroupDelete, ControlVoiceGroupPut, ErrorCode};
    let (tmp, store, server, mut owner) = chat_fixture().await;
    let mut other = second_control_with_minor(&tmp, &store, &server, 20).await;
    store.set_setting("approvals.device.control", "1").unwrap();
    store.set_setting("approvals.device.control-b", "0").unwrap();
    owner.send(&Envelope::new("seed", "control", None, Message::ControlVoiceGroupPut(ControlVoiceGroupPut { id: None, name: "Existing".into(), devices: vec![] }))).await.unwrap();
    let Message::ControlVoiceDevicesResult(seed) = voice_reply(&mut owner, "seed").await.message else { panic!("expected seed"); };
    let group = seed.groups[0].id.clone();
    for (id, message) in [
        ("put", Message::ControlVoiceGroupPut(ControlVoiceGroupPut { id: None, name: "Denied".into(), devices: vec![] })),
        ("delete", Message::ControlVoiceGroupDelete(ControlVoiceGroupDelete { id: group })),
    ] {
        other.send(&Envelope::new(id, "control-b", None, message)).await.unwrap();
        let reply = voice_reply(&mut other, id).await;
        assert!(matches!(reply.message, Message::Error(ref error) if error.code == ErrorCode::Unknown && error.message == "Apruébalo en el móvil o en el PC"), "{reply:?}");
        owner.send(&Envelope::new("check", "control", None, Message::ControlVoiceDevicesGet(ControlVoiceDevicesGet {}))).await.unwrap();
        assert!(matches!(voice_reply(&mut owner, "check").await.message, Message::ControlVoiceDevicesResult(result) if result.groups == seed.groups));
    }
    server.shutdown().await;
}

#[tokio::test]
async fn voice_group_deletion_and_control_revocation_prune_schedule_targets() {
    use nova_proto::{ControlScheduleUpsert, ControlVoiceDevicesGet, ControlVoiceGroupDelete, ControlVoiceGroupPut, VoiceTarget};
    use serde_json::json;
    let (tmp, store, server, mut owner) = chat_fixture().await;
    let mut other = second_control_with_minor(&tmp, &store, &server, 20).await;
    store.set_setting("approvals.device.control", "1").unwrap();
    owner.send(&Envelope::new("group", "control", None, Message::ControlVoiceGroupPut(ControlVoiceGroupPut { id: None, name: "Group".into(), devices: vec!["control-b".into(), "control".into()] }))).await.unwrap();
    let Message::ControlVoiceDevicesResult(groups) = voice_reply(&mut owner, "group").await.message else { panic!() };
    let group = groups.groups[0].id.clone();
    owner.send(&Envelope::new("task", "control", None, Message::ControlScheduleUpsert(ControlScheduleUpsert { task: json!({"name":"Report","instruction":"Report","cron":"0 7 * * *","enabled":false,"deliver":{"ntfy":true,"conversation":true,"voice_targets":[{"device":"control-b"},{"group":group}]}}) }))).await.unwrap();
    let Message::ControlScheduleResult(result) = voice_reply(&mut owner, "task").await.message else { panic!() };
    let task = result.task.expect("task created");
    assert_eq!(task.deliver.voice_targets, vec![VoiceTarget::Device("control-b".into()), VoiceTarget::Group(group.clone())]);
    owner.send(&Envelope::new("delete", "control", None, Message::ControlVoiceGroupDelete(ControlVoiceGroupDelete { id: group }))).await.unwrap();
    assert!(matches!(voice_reply(&mut owner, "delete").await.message, Message::ControlVoiceDevicesResult(_)));
    let changed = tokio::time::timeout(Duration::from_secs(5), async { loop {
        if let Event::Message(e) = next_reply(&mut other).await {
            if let Message::ControlScheduleChanged(change) = e.message {
                if let Some(task) = change.tasks.into_iter().find(|t| t.id == task.id && t.deliver.voice_targets == vec![VoiceTarget::Device("control-b".into())]) { break task; }
            }
        }
    }}).await.unwrap();
    assert!(changed.deliver.ntfy && changed.deliver.conversation);
    owner.send(&Envelope::new("group2", "control", None, Message::ControlVoiceGroupPut(ControlVoiceGroupPut { id: None, name: "Remaining".into(), devices: vec!["control-b".into(), "control".into()] }))).await.unwrap();
    let Message::ControlVoiceDevicesResult(groups) = voice_reply(&mut owner, "group2").await.message else { panic!() };
    let remaining = groups.groups[0].id.clone();
    let response = desktop_call(&tmp.path().join("state/operator.sock"), json!({"id":1,"op":"node.revoke","node_id":"control-b"})).await;
    assert_eq!(response["ok"], true, "{response}");
    owner.send(&Envelope::new("groups-after", "control", None, Message::ControlVoiceDevicesGet(ControlVoiceDevicesGet {}))).await.unwrap();
    let Message::ControlVoiceDevicesResult(groups) = voice_reply(&mut owner, "groups-after").await.message else { panic!() };
    assert_eq!(groups.groups.iter().find(|g| g.id == remaining).unwrap().devices, vec!["control"]);
    let saved = store.get_scheduled_task(&task.id).unwrap();
    assert!(saved.voice_targets.is_empty(), "{:?}", saved.voice_targets);
    assert!(saved.deliver_ntfy && saved.deliver_conversation);
    server.shutdown().await;
}

#[tokio::test]
async fn location_settings_roundtrip_and_minor_gate() {
    serve::set_location_zone_lookup_for_test(Some(Arc::new(|_| Err(()))));
    let (tmp, store, server, mut client) = chat_fixture().await;
    let mut second = second_control(&tmp, &store, &server).await;
    let mut old = named_control_with_minor(&tmp, &store, &server, "control-old", 17).await;
    let restart = server.brain_restart_observer_for_test();
    client.send(&Envelope::new("get", "control", None, Message::ControlLocationGet(nova_proto::ControlLocationGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    assert!(matches!(reply.message, Message::ControlLocationResult(r) if r.location.is_empty()));
    for message in [Message::ControlLocationGet(nova_proto::ControlLocationGet {}), Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Villa Ejemplo".into() })] {
        old.send(&Envelope::new("old", "control-old", None, message)).await.unwrap();
        let Event::Message(reply) = next_reply(&mut old).await else { panic!() };
        assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Unsupported));
    }
    client.send(&Envelope::new("set", "control", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Villa Ejemplo".into() }))).await.unwrap();
    let (mut result, mut changed) = (false, false);
    while !result || !changed {
        let Event::Message(reply) = next_reply(&mut client).await else { continue };
        match reply.message {
            Message::ControlLocationResult(r) => { assert_eq!(r.location, "Villa Ejemplo"); result = true; }
            Message::ControlLocationChanged(r) => { assert_eq!(r.location, "Villa Ejemplo"); changed = true; }
            Message::ControlTimeZoneChanged(_) => {},
            other => panic!("unexpected {other:?}"),
        }
    }
    let Event::Message(reply) = next_reply(&mut second).await else { panic!() };
    assert!(matches!(reply.message, Message::ControlLocationChanged(r) if r.location == "Villa Ejemplo"));
    assert!(tokio::time::timeout(Duration::from_millis(200), old.next()).await.is_err());
    tokio::time::timeout(Duration::from_secs(3), restart.notified()).await.unwrap();
    let audit = store.list_audit().unwrap();
    let entries: Vec<_> = audit.iter().filter(|e| e.action == "settings.location.set").collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].actor, "control:control");
    assert_eq!(entries[0].outcome, "ok");
    assert!(!entries[0].params_json.contains("Villa Ejemplo"));
    for (id, value) in [("same", "Villa Ejemplo"), ("invalid", "bad\nvalue")] {
        client.send(&Envelope::new(id, "control", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: value.into() }))).await.unwrap();
        let reply = loop {
            let Event::Message(reply) = next_reply(&mut client).await else { continue };
            if reply.r#ref.as_deref() == Some(id) { break reply; }
        };
        if id == "same" { assert!(matches!(reply.message, Message::ControlLocationResult(r) if r.location == "Villa Ejemplo")); }
        else { assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Invalid)); }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(200);
    while let Ok(Ok(event)) = tokio::time::timeout_at(deadline, second.next()).await {
        assert!(matches!(event, Event::Message(Envelope { message: Message::ControlTimeZoneChanged(_), .. })));
    }
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    assert_eq!(store.list_audit().unwrap().iter().filter(|e| e.action == "settings.location.set").count(), 1);
    client.send(&Envelope::new("get-again", "control", None, Message::ControlLocationGet(nova_proto::ControlLocationGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    assert!(matches!(reply.message, Message::ControlLocationResult(r) if r.location == "Villa Ejemplo"));
    client.send(&Envelope::new("clear", "control", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "".into() }))).await.unwrap();
    let (mut result, mut changed) = (false, false);
    while !result || !changed {
        let Event::Message(reply) = next_reply(&mut client).await else { continue };
        match reply.message {
            Message::ControlLocationResult(r) => { assert!(r.location.is_empty()); result = true; }
            Message::ControlLocationChanged(r) => { assert!(r.location.is_empty()); changed = true; }
            Message::ControlTimeZoneChanged(_) => {},
            other => panic!("unexpected {other:?}"),
        }
    }
    client.send(&Envelope::new("get-clear", "control", None, Message::ControlLocationGet(nova_proto::ControlLocationGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!() };
    assert!(matches!(reply.message, Message::ControlLocationResult(r) if r.location.is_empty()));
    server.shutdown().await;
}

#[tokio::test]
async fn settings_get_set_push_and_audit() {
    let (tmp, store, server, mut client) = chat_fixture().await;
    let mut old = second_control_with_minor(&tmp, &store, &server, 7).await;
    client.send(&Envelope::new("get", "control", None, Message::ControlSettingsGet(nova_proto::ControlSettingsGet {}))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected result") };
    assert_eq!(reply.r#ref.as_deref(), Some("get"));
    assert!(matches!(reply.message, Message::ControlSettingsResult(r) if r.persona == "gentleman"));
    client.send(&Envelope::new("set", "control", None, Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: "neutral".into() }))).await.unwrap();
    let mut changed = false;
    let mut result = false;
    while !changed || !result {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), client.next()).await.unwrap().unwrap() else { continue };
        match e.message {
            Message::ControlSettingsChanged(v) => { assert_eq!(v.persona, "neutral"); assert!(e.r#ref.is_none()); changed = true; },
            Message::ControlSettingsResult(v) => { assert_eq!(v.persona, "neutral"); assert_eq!(e.r#ref.as_deref(), Some("set")); result = true; },
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(tokio::time::timeout(Duration::from_millis(200), old.next()).await.is_err());
    let state = tmp.path().join("state");
    assert_eq!(std::fs::read_to_string(state.join("settings.json")).unwrap(), "{\"persona\":\"neutral\"}\n");
    let env = nova_core::brain::BrainEnv::new(&state);
    for path in [env.persona_paths().0, env.persona_paths().1] {
        assert_eq!(std::fs::read_to_string(path).unwrap(), "{\"mode\":\"neutral\"}\n");
    }
    let audit = store.list_audit().unwrap();
    assert!(audit.iter().any(|entry| entry.actor == "control:control" && entry.action == "settings.persona.set" && entry.outcome == "ok"));
    server.shutdown().await;
}

#[tokio::test]
async fn settings_audit_failure_still_restarts_and_pushes() {
    const CHILD: &str = "NOVA_TEST_SETTINGS_AUDIT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "settings_audit_failure_still_restarts_and_pushes", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed: {}\n{stderr}", String::from_utf8_lossy(&output.stdout));
        assert!(stderr.contains("settings persona audit failed") && stderr.contains("neutral") && stderr.contains("control:control") && stderr.contains("audit unavailable"), "missing audit diagnostic: {stderr}");
        return;
    }
    let (tmp, store, server, mut client) = chat_fixture().await;
    let restart = server.brain_restart_observer_for_test();
    let state = tmp.path().join("state");
    rusqlite::Connection::open(state.join("core.db")).unwrap().execute_batch(
        "CREATE TRIGGER refuse_settings_audit BEFORE INSERT ON audit_log WHEN NEW.action='settings.persona.set' BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;"
    ).unwrap();
    client.send(&Envelope::new("set-audit-fail", "control", None, Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: "neutral".into() }))).await.unwrap();
    let mut result = false;
    let mut push = false;
    while !result || !push {
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), client.next()).await.unwrap().unwrap() else { continue };
        match reply.message {
            Message::ControlSettingsResult(value) => { assert_eq!(reply.r#ref.as_deref(), Some("set-audit-fail")); assert_eq!(value.persona, "neutral"); result = true; }
            Message::ControlSettingsChanged(value) => { assert!(reply.r#ref.is_none()); assert_eq!(value.persona, "neutral"); push = true; }
            other => panic!("unexpected reply: {other:?}"),
        }
    }
    tokio::time::timeout(Duration::from_secs(3), restart.notified()).await.expect("restart requested");
    assert_eq!(std::fs::read_to_string(state.join("settings.json")).unwrap(), "{\"persona\":\"neutral\"}\n");
    let env = nova_core::brain::BrainEnv::new(&state);
    for path in [env.persona_paths().0, env.persona_paths().1] {
        assert_eq!(std::fs::read_to_string(path).unwrap(), "{\"mode\":\"neutral\"}\n");
    }
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.persona.set"));
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn settings_read_does_not_block_runtime() {
    use std::{ffi::CString, os::unix::ffi::OsStrExt, sync::atomic::{AtomicBool, Ordering}, io::Write};
    unsafe extern "C" { fn mkfifo(path: *const std::ffi::c_char, mode: u32) -> i32; }
    let (tmp, _store, server, mut client) = chat_fixture().await;
    let path = tmp.path().join("state/settings.json");
    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { mkfifo(name.as_ptr(), 0o600) }, 0);
    let progressed = Arc::new(AtomicBool::new(false));
    let thread_flag = progressed.clone();
    let writer = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !thread_flag.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let before_write = thread_flag.load(Ordering::SeqCst);
        std::fs::OpenOptions::new().write(true).open(path).unwrap().write_all(b"{\"persona\":\"gentleman\"}").unwrap();
        before_write
    });
    client.send(&Envelope::new("get-blocking", "control", None, Message::ControlSettingsGet(nova_proto::ControlSettingsGet {}))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    progressed.store(true, Ordering::SeqCst);
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected result") };
    assert!(matches!(reply.message, Message::ControlSettingsResult(r) if r.persona == "gentleman"));
    assert!(writer.join().unwrap(), "settings I/O blocked the runtime");
    server.shutdown().await;
}

#[tokio::test]
async fn settings_same_persona_is_noop() {
    let (tmp, store, server, mut client) = chat_fixture().await;
    let restart = server.brain_restart_observer_for_test();
    let state = tmp.path().join("state");
    let env = nova_core::brain::BrainEnv::new(&state);
    std::fs::write(state.join("settings.json"), b"{\"persona\":\"gentleman\"}\n").unwrap();
    for path in [env.persona_paths().0, env.persona_paths().1] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"{\"mode\":\"gentleman\"}\n").unwrap();
    }
    client.send(&Envelope::new("same", "control", None, Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: "gentleman".into() }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected result") };
    assert_eq!(reply.r#ref.as_deref(), Some("same"));
    assert!(matches!(reply.message, Message::ControlSettingsResult(r) if r.persona == "gentleman"));
    assert_eq!(std::fs::read(state.join("settings.json")).unwrap(), b"{\"persona\":\"gentleman\"}\n");
    assert!(env.persona_paths().0.exists());
    assert!(env.persona_paths().1.exists());
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    assert!(tokio::time::timeout(Duration::from_millis(200), client.next()).await.is_err());
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.persona.set"));
    server.shutdown().await;
}

#[tokio::test]
async fn settings_repairs_missing_persona_file() { assert_persona_repair(true).await; }

#[tokio::test]
async fn settings_repairs_mismatched_persona_file() { assert_persona_repair(false).await; }

async fn assert_persona_repair(missing: bool) {
    {
        let (tmp, store, server, mut client) = chat_fixture().await;
        let restart = server.brain_restart_observer_for_test();
        let state = tmp.path().join("state");
        let env = nova_core::brain::BrainEnv::new(&state);
        let (global, project) = env.persona_paths();
        std::fs::write(state.join("settings.json"), b"{\"persona\":\"gentleman\"}\n").unwrap();
        for path in [&global, &project] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        std::fs::write(&global, b"{\"mode\":\"gentleman\"}\n").unwrap();
        if !missing { std::fs::write(&project, b"{\"mode\":\"neutral\"}\n").unwrap(); }
        client.send(&Envelope::new("repair", "control", None, Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: "gentleman".into() }))).await.unwrap();
        let (mut result, mut push) = (false, false);
        while !result || !push {
            let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected reply") };
            match reply.message {
                Message::ControlSettingsResult(r) => { assert_eq!(r.persona, "gentleman"); assert_eq!(reply.r#ref.as_deref(), Some("repair")); result = true; }
                Message::ControlSettingsChanged(r) => { assert_eq!(r.persona, "gentleman"); push = true; }
                other => panic!("unexpected {other:?}"),
            }
        }
        tokio::time::timeout(Duration::from_secs(3), restart.notified()).await.unwrap();
        for path in [global, project] { assert_eq!(std::fs::read(path).unwrap(), b"{\"mode\":\"gentleman\"}\n"); }
        assert!(store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.persona.set" && entry.outcome == "ok"));
        server.shutdown().await;
    }
}

#[tokio::test]
async fn settings_persona_write_failure_returns_error_without_persisting() {
    let (tmp, store, server, mut client) = chat_fixture().await;
    let restart = server.brain_restart_observer_for_test();
    let state = tmp.path().join("state");
    let env = nova_core::brain::BrainEnv::new(&state);
    let blocker = env.root.join(".gentle-shell");
    std::fs::create_dir_all(&env.root).unwrap();
    std::fs::write(&blocker, b"not a directory").unwrap();
    client.send(&Envelope::new("set-fail", "control", None, Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: "neutral".into() }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected error") };
    assert_eq!(reply.r#ref.as_deref(), Some("set-fail"));
    assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Internal, .. })));
    assert!(!state.join("settings.json").exists());
    assert_eq!(std::fs::read(blocker).unwrap(), b"not a directory");
    assert!(!env.persona_paths().1.exists());
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    assert!(tokio::time::timeout(Duration::from_millis(200), client.next()).await.is_err());
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.persona.set"));
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn settings_second_persona_failure_restores_first() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let (tmp, store, server, mut client) = chat_fixture().await;
    let restart = server.brain_restart_observer_for_test();
    let state = tmp.path().join("state");
    let env = nova_core::brain::BrainEnv::new(&state);
    let (global, project) = env.persona_paths();
    std::fs::create_dir_all(global.parent().unwrap()).unwrap();
    std::fs::write(&global, b"original global").unwrap();
    let original = std::fs::File::open(&global).unwrap();
    let original_inode = original.metadata().unwrap().ino();
    std::fs::create_dir_all(project.parent().unwrap()).unwrap();
    std::fs::write(&project, b"original project").unwrap();
    let parent = project.parent().unwrap();
    let original_permissions = std::fs::metadata(parent).unwrap().permissions();
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o555)).unwrap();
    client.send(&Envelope::new("set-fail", "control", None, Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: "neutral".into() }))).await.unwrap();
    let reply = next_reply(&mut client).await;
    std::fs::set_permissions(parent, original_permissions).unwrap();
    let Event::Message(reply) = reply else { panic!("expected error") };
    assert_eq!(reply.r#ref.as_deref(), Some("set-fail"));
    assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Internal, .. })));
    assert_eq!(std::fs::read(&global).unwrap(), b"original global");
    assert_ne!(std::fs::metadata(&global).unwrap().ino(), original_inode, "first file was never replaced");
    assert_eq!(std::fs::read(&project).unwrap(), b"original project");
    assert!(!state.join("settings.json").exists());
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    assert!(tokio::time::timeout(Duration::from_millis(200), client.next()).await.is_err());
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.persona.set"));
    server.shutdown().await;
}

#[tokio::test]
async fn settings_commit_failure_restores_both_persona_files() {
    let (tmp, store, server, mut client) = chat_fixture().await;
    let restart = server.brain_restart_observer_for_test();
    let state = tmp.path().join("state");
    let env = nova_core::brain::BrainEnv::new(&state);
    let (global, project) = env.persona_paths();
    for path in [&global, &project] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"original").unwrap();
    }
    std::fs::create_dir(state.join("settings.json")).unwrap();
    client.send(&Envelope::new("set-fail", "control", None, Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: "neutral".into() }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected error") };
    assert_eq!(reply.r#ref.as_deref(), Some("set-fail"));
    assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Internal, .. })));
    assert_eq!(std::fs::read(global).unwrap(), b"original");
    assert_eq!(std::fs::read(project).unwrap(), b"original");
    assert!(state.join("settings.json").is_dir());
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    assert!(tokio::time::timeout(Duration::from_millis(200), client.next()).await.is_err());
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "settings.persona.set"));
    server.shutdown().await;
}

#[tokio::test]
async fn settings_restart_waits_for_running_turn() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    let restart = server.brain_restart_observer_for_test();
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake);
    let mut lines = BufReader::new(r).lines();
    send_turn(&mut client, "first", None).await;
    turn_event(&mut client, nova_proto::ControlTurnEventKind::Started).await;
    let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    client.send(&Envelope::new("set-running", "control", None, Message::ControlSettingsSet(nova_proto::ControlSettingsSet { persona: "neutral".into() }))).await.unwrap();
    loop {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), client.next()).await.unwrap().unwrap() else { continue };
        if e.r#ref.as_deref() == Some("set-running") { assert!(matches!(e.message, Message::ControlSettingsResult(_))); break; }
    }
    assert!(tokio::time::timeout(Duration::from_millis(200), restart.notified()).await.is_err());
    w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
    let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), restart.notified()).await.expect("restart after turn");
    drop(w);
    server.shutdown().await;
}

async fn chat_fixture() -> (
    tempfile::TempDir,
    Store,
    serve::ServeHandle,
    nova_link::Session,
) {
    chat_fixture_with_idle(Duration::from_secs(3600)).await
}

async fn chat_fixture_with_idle(
    idle: Duration,
) -> (
    tempfile::TempDir,
    Store,
    serve::ServeHandle,
    nova_link::Session,
) {
    chat_fixture_with_minor(idle, nova_proto::PROTOCOL_MINOR).await
}

async fn chat_fixture_with_minor(
    idle: Duration,
    minor: u64,
) -> (
    tempfile::TempDir,
    Store,
    serve::ServeHandle,
    nova_link::Session,
) {
    chat_fixture_prepared(idle, minor, |_| {}).await
}

async fn chat_fixture_prepared(
    idle: Duration,
    minor: u64,
    prepare: impl FnOnce(&std::path::Path),
) -> (
    tempfile::TempDir,
    Store,
    serve::ServeHandle,
    nova_link::Session,
) {
    chat_fixture_prepared_config(idle, minor, prepare, false).await
}

async fn chat_fixture_prepared_config(
    idle: Duration,
    minor: u64,
    prepare: impl FnOnce(&std::path::Path),
    esp: bool,
) -> (tempfile::TempDir, Store, serve::ServeHandle, nova_link::Session) {
    chat_fixture_prepared_terminal(idle, minor, prepare, esp, false).await
}

async fn chat_fixture_prepared_terminal(
    idle: Duration,
    minor: u64,
    prepare: impl FnOnce(&std::path::Path),
    esp: bool,
    terminal: bool,
) -> (tempfile::TempDir, Store, serve::ServeHandle, nova_link::Session) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = Ca::load(&dir.join("ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca
        .issue_client(
            &key.csr_der().unwrap(),
            "control",
            nova_pki::Role::Control,
            now,
        )
        .unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store
        .insert_node(&Node {
            id: "control".into(),
            display_name: "control".into(),
            parent_id: None,
            os: if terminal { "esp32" } else { "linux" }.into(),
            user: "u".into(),
            host: "h".into(),
            fingerprint: key.spki_fingerprint(),
            role: Role::Control,
            status: NodeStatus::Offline,
            bound_at: now,
            last_seen: None,
            client_version: None,
            inventory_json: None,
        })
        .unwrap();
    store
        .insert_certificate(&Certificate {
            serial: cert.serial.clone(),
            node_id: "control".into(),
            role: Role::Control,
            fingerprint: key.spki_fingerprint(),
            bundle_sent_at: Some(now),
            not_before: cert.not_before,
            not_after: cert.not_after,
            revoked_at: None,
            revoke_reason: None,
        })
        .unwrap();
    #[cfg(unix)] fake_bwrap::install();
    prepare(&dir);
    let server = serve::start_with_announcement_config(
        Config {
            state_dir: dir,
            listen: "127.0.0.1:0".parse().unwrap(),
        },
        serve::AnnouncementConfig { idle },
    )
    .await
    .unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let mut link_config = nova_link::Config::new("control");
    if esp { link_config.limits.max_frame_bytes = 1500; }
    let dial = Dialer::new(
        server.local_addr.to_string(),
        "127.0.0.1",
        Arc::new(tls),
        link_config,
    );
    let hello = Hello {
        node_id: "control".into(),
        client_version: "1".into(),
        protocol_version: 1,
        os: "linux".into(),
        child_nodes: vec![],
        protocol_minor: minor,
        app: Some("control".into()),
        capabilities: Some(if esp { Capabilities {
            audio_in: Some(nova_proto::AudioIn { codecs: vec!["pcm16".into()], sample_rates: vec![16000], channels: 1, frame_ms: vec![20] }),
            audio_out: Some(nova_proto::AudioOut { codecs: vec!["pcm16".into()], sample_rates: vec![16000], channels: 1 }),
            limits: Some(nova_proto::CapabilityLimits { max_frame_bytes: Some(1500), ..Default::default() }),
            screen: None,
            ..Default::default()
        } } else { Capabilities { audio_out: Some(Default::default()), ..Default::default() } }),
    };
    let (mut client, _) = dial.connect(&hello, Some(1)).await.unwrap();
    // The state machine starts idle without activity, regardless of the idle duration.
    client
        .send(&Envelope::new(
            "fixture-presence",
            "control",
            None,
            Message::ControlPresence(nova_proto::ControlPresence { active: true }),
        ))
        .await
        .unwrap();
    client
        .send(&Envelope::new(
            "fixture-ready",
            "control",
            None,
            Message::ControlAttentionList(ControlAttentionList { all: None }),
        ))
        .await
        .unwrap();
    loop {
        let Event::Message(reply) = next_reply(&mut client).await else { continue };
        if reply.r#ref.as_deref() == Some("fixture-ready") {
            break;
        }
        assert!(matches!(reply.message, Message::ControlQuietChanged(_)));
    }
    (tmp, store, server, client)
}

async fn chat_fixture_esp(port: u16, minor: u64) -> (tempfile::TempDir, Store, serve::ServeHandle, nova_link::Session) {
    chat_fixture_prepared_config(Duration::from_secs(3600), minor, move |dir| {
        std::fs::write(dir.join("speech.json"), serde_json::to_vec(&serde_json::json!({"stt":{"kind":"wyoming","endpoint":format!("tcp://127.0.0.1:{port}")},"tts":{"kind":"wyoming","endpoint":format!("tcp://127.0.0.1:{port}"),"voices":{"es":"x"},"out_rate":16000}})).unwrap()).unwrap();
    }, true).await
}

async fn chat_fixture_terminal(port: u16) -> (tempfile::TempDir, Store, serve::ServeHandle, nova_link::Session) {
    chat_fixture_prepared_terminal(Duration::from_secs(3600), nova_proto::PROTOCOL_MINOR, move |dir| {
        std::fs::write(dir.join("speech.json"), serde_json::to_vec(&serde_json::json!({"stt":{"kind":"wyoming","endpoint":format!("tcp://127.0.0.1:{port}")},"tts":{"kind":"wyoming","endpoint":format!("tcp://127.0.0.1:{port}"),"voices":{"es":"x"},"out_rate":16000}})).unwrap()).unwrap();
    }, true, true).await
}

// Three seconds of 22.05 kHz mono PCM, forcing the TTS provider to resample.
async fn fake_tts() -> (u16, tokio::task::JoinHandle<()>) {
    fake_tts_recording(None).await
}

async fn fake_tts_recording(record: Option<tokio::sync::mpsc::UnboundedSender<String>>) -> (u16, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let record = record.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                let Some(line) = lines.next_line().await.unwrap() else { return };
                let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(event["type"], "synthesize");
                if let Some(record) = record { let _ = record.send(event["data"]["text"].as_str().unwrap().to_owned()); }
                let start = serde_json::json!({"type":"audio-start","data":{"rate":22050,"width":2,"channels":1}});
                if write.write_all(format!("{start}\n").as_bytes()).await.is_err() { return; }
                for _ in 0..30 {
                    let payload = vec![0u8; 4410];
                    let header = serde_json::json!({"type":"audio-chunk","payload_length":payload.len()});
                    if write.write_all(format!("{header}\n").as_bytes()).await.is_err() || write.write_all(&payload).await.is_err() { return; }
                }
                let _ = write.write_all(b"{\"type\":\"audio-stop\"}\n").await;
            });
        }
    });
    (port, task)
}

#[tokio::test]
async fn esp_spoken_reply_streams_paced_audio() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (record, mut recorded) = tokio::sync::mpsc::unbounded_channel();
    let (port, tts) = fake_tts_recording(Some(record)).await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake_brain = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        for event in [serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), serde_json::json!({"type":"agent_settled","aborted":false})] {
            w.write_all(format!("{event}\n").as_bytes()).await.unwrap();
        }
        let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"Todo correcto 🟢 y listo."}})).as_bytes()).await.unwrap();
    });
    client.send(&Envelope::new("voice-on", "control", None, Message::ControlVoiceSet(nova_proto::ControlVoiceSet { speak: true }))).await.unwrap();
    send_turn(&mut client, "spoken", None).await;
    let (mut final_seen, mut stream, mut seq, mut bytes, mut last_seen, mut started) = (false, None, 0u32, 0usize, false, None);
    let (mut early_bytes, mut early_elapsed) = (0usize, Duration::ZERO);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match client.next().await.unwrap() {
                Event::Message(e) => match e.message {
                    Message::ControlTextReply(r) if r.kind == nova_proto::ControlTextReplyKind::Final => { assert_eq!(r.text.as_deref(), Some("Todo correcto 🟢 y listo.")); assert_eq!(r.turn_id, Some(1)); final_seen = true; },
                    Message::ControlSpeakStart(s) => { assert!(final_seen); assert_eq!(s.turn_id, 1); assert_eq!(s.codec, "pcm16"); assert_eq!(s.sample_rate, 16000); assert_eq!(s.text, "Todo correcto 🟢 y listo."); stream = Some(s.stream_id); started = Some(tokio::time::Instant::now()); },
                    Message::ControlSpeakEnd(e) => { assert_eq!(Some(e.stream_id), stream); assert_eq!(e.reason, None); assert!(last_seen); break; },
                    _ => {}
                },
                Event::Frame(f) => { assert_eq!(Some(f.stream_id), stream); assert_eq!(f.kind, nova_proto::FrameKind::Audio); assert_eq!(f.seq, seq); assert!(!last_seen); assert!(f.payload.len() <= 1490); let elapsed = started.expect("speak start before frame").elapsed(); if elapsed < Duration::from_millis(200) { early_bytes += f.payload.len(); early_elapsed = elapsed; } bytes += f.payload.len(); seq += 1; last_seen = f.last; },
                _ => {}
            }
        }
    }).await.expect("spoken reply did not complete");
    assert_eq!(bytes, 96000);
    assert_eq!(recorded.recv().await.as_deref(), Some("Todo correcto y listo."));
    // Allow four frames for frame granularity and the offset between core's first-PCM clock and the client's clock.
    let early_limit = 32_000 + (early_elapsed.as_micros() * 32_000 / 1_000_000) as usize + 4 * 640;
    assert!(early_bytes <= early_limit, "early burst carried {early_bytes} bytes in {early_elapsed:?}, limit {early_limit}");
    assert!(early_bytes * 2 < bytes, "early burst carried at least half the audio");
    assert!(started.unwrap().elapsed() >= Duration::from_millis(1800));
    fake_brain.await.unwrap(); tts.abort(); server.shutdown().await;
}

fn spoken_test_brain(server: &serve::ServeHandle) -> tokio::task::JoinHandle<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let prompt: serde_json::Value = serde_json::from_str(&line).unwrap();
            for event in [serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), serde_json::json!({"type":"agent_settled","aborted":false})] {
                if w.write_all(format!("{event}\n").as_bytes()).await.is_err() { return; }
            }
            let Some(line) = lines.next_line().await.unwrap() else { return };
            let last: serde_json::Value = serde_json::from_str(&line).unwrap();
            if w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"hola"}})).as_bytes()).await.is_err() { return; }
        }
    })
}

async fn voice_set(client: &mut nova_link::Session, speak: bool) {
    client.send(&Envelope::new("voice-set", "control", None, Message::ControlVoiceSet(nova_proto::ControlVoiceSet { speak }))).await.unwrap();
}

async fn spoken_final(client: &mut nova_link::Session) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop { match client.next().await.unwrap() {
            Event::Message(e) if matches!(e.message, Message::ControlTextReply(nova_proto::ControlTextReply { kind: nova_proto::ControlTextReplyKind::Final, .. })) => break,
            Event::Frame(_) => panic!("audio before final"),
            _ => {}
        }}
    }).await.unwrap();
}

async fn spoken_start(client: &mut nova_link::Session) -> u32 {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop { if let Event::Message(e) = client.next().await.unwrap() { if let Message::ControlSpeakStart(s) = e.message { break s.stream_id; } } }
    }).await.unwrap()
}

fn custom_spoken_brain(server: &serve::ServeHandle, text: String) -> tokio::task::JoinHandle<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (brain, fake) = tokio::io::duplex(16384);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        for event in [serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), serde_json::json!({"type":"agent_settled","aborted":false})] {
            w.write_all(format!("{event}\n").as_bytes()).await.unwrap();
        }
        let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":text}})).as_bytes()).await.unwrap();
    })
}

#[tokio::test]
async fn brain_reply_is_spoken_before_final_and_flushes_remainder() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (record, mut recorded) = tokio::sync::mpsc::unbounded_channel();
    let (port, tts) = fake_tts_recording(Some(record)).await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (release, wait) = tokio::sync::oneshot::channel::<()>();
    let fake_brain = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        for event in [
            serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}),
            serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"The first sentence is long enough to speak. "}}),
        ] { w.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
        let _ = wait.await;
        let delta = serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Final remainder"}});
        w.write_all(format!("{delta}\n").as_bytes()).await.unwrap();
        w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
        let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"The first sentence is long enough to speak. Final remainder"}})).as_bytes()).await.unwrap();
    });
    voice_set(&mut client, true).await;
    send_turn(&mut client, "streaming-brain", None).await;
    assert_eq!(tokio::time::timeout(Duration::from_secs(3), recorded.recv()).await.expect("first sentence must be synthesized before final").as_deref(), Some("The first sentence is long enough to speak."));
    release.send(()).unwrap();
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), recorded.recv()).await.unwrap().as_deref(), Some("Final remainder"));
    fake_brain.await.unwrap(); tts.abort(); server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn brain_speech_does_not_spawn_rewrite() {
    let (record, mut recorded) = tokio::sync::mpsc::unbounded_channel();
    let (port, tts) = fake_tts_recording(Some(record)).await;
    let (tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let state = tmp.path().join("state");
    install_rewrite_node(&state, "echo spawned > \"$HOME/rewrite-spawned\"; /usr/bin/cat");
    let brain = custom_spoken_brain(&server, "Original answer".into());
    voice_set(&mut client, true).await;
    send_turn(&mut client, "no-rewrite", None).await;
    spoken_final(&mut client).await;
    let _sid = spoken_start(&mut client).await;
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), recorded.recv()).await.unwrap().as_deref(), Some("Original answer"));
    assert!(!state.join("brain/root/rewrite-spawned").exists(), "speech must not spawn a rewrite process");
    brain.await.unwrap(); tts.abort(); server.shutdown().await;
}

#[cfg(unix)]
fn install_rewrite_node(state: &std::path::Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let shell = state.join("brain/root/.gentle-shell");
    let node = shell.join("runtime/node-test/bin/node");
    std::fs::create_dir_all(node.parent().unwrap()).unwrap();
    std::fs::write(&node, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cli = shell.join("current/node_modules/@earendil-works/pi-coding-agent/dist/cli.js");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    std::fs::write(cli, "").unwrap();
}

#[tokio::test]
async fn speech_normalizes_split_deltas_and_notices_missing_text() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (record, mut recorded) = tokio::sync::mpsc::unbounded_channel();
    let (port, tts) = fake_tts_recording(Some(record)).await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let brain = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let events = [
            serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}),
            serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Please read **bo"}}),
            serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"ld** at https://exa"}}),
            serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"mple.com for further details. "}}),
            serde_json::json!({"type":"agent_settled","aborted":false}),
        ];
        for event in events { w.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
        let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"Different final answer"}})).as_bytes()).await.unwrap();
    });
    voice_set(&mut client, true).await;
    send_turn(&mut client, "split-and-drop", None).await;
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), recorded.recv()).await.unwrap().as_deref(), Some("Please read bold at el enlace for further details."));
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), recorded.recv()).await.unwrap().as_deref(), Some("el resto, en el texto"));
    brain.await.unwrap(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_chunked_speech_prefetches_across_provider_latency() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let tts = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                if BufReader::new(r).lines().next_line().await.unwrap().is_none() { return; }
                tokio::time::sleep(Duration::from_millis(1500)).await;
                if w.write_all(b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n").await.is_err() { return; }
                for _ in 0..30 {
                    if w.write_all(b"{\"type\":\"audio-chunk\",\"payload_length\":3200}\n").await.is_err() || w.write_all(&[0; 3200]).await.is_err() { return; }
                }
                let _ = w.write_all(b"{\"type\":\"audio-stop\"}\n").await;
            });
        }
    });
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let brain = custom_spoken_brain(&server, "Sentence. ".repeat(250));
    voice_set(&mut client, true).await; send_turn(&mut client, "prefetch", None).await;
    spoken_final(&mut client).await; let sid = spoken_start(&mut client).await;
    let mut origin = None; let mut bytes = 0u64; let mut seq = 0; let mut last = 0;
    tokio::time::timeout(Duration::from_secs(12), async { loop { match client.next().await.unwrap() {
        Event::Frame(frame) => {
            assert_eq!(frame.stream_id, sid); assert_eq!(frame.seq, seq); seq += 1;
            let now = tokio::time::Instant::now(); let start = *origin.get_or_insert(now);
            let expected = start + Duration::from_micros(bytes * 1_000_000 / 32_000);
            assert!(now <= expected + Duration::from_millis(200), "playback gap: frame {seq}, {:?} late", now.saturating_duration_since(expected));
            bytes += frame.payload.len() as u64; if frame.last { last += 1; }
        },
        Event::Message(e) => if let Message::ControlSpeakEnd(end) = e.message { assert_eq!(end.stream_id, sid); assert_eq!(end.reason, None); break; }, _ => {}
    } } }).await.unwrap();
    assert_eq!(bytes, 192_000); assert_eq!(last, 1);
    brain.await.unwrap(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn spoken_reply_uses_default_voice_for_every_sentence() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let tts = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let tx = tx.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let Some(line) = BufReader::new(read).lines().next_line().await.unwrap() else { return };
                let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(event["type"], "synthesize");
                tx.send(event["data"].clone()).unwrap();
                let _ = write.write_all(b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n{\"type\":\"audio-stop\"}\n").await;
            });
        }
    });
    let (_tmp, _store, server, mut client) = chat_fixture_prepared_config(Duration::from_secs(3600), nova_proto::VOICE_MINOR, move |dir| {
        std::fs::write(dir.join("speech.json"), serde_json::to_vec(&serde_json::json!({"tts":{"endpoint":format!("tcp://127.0.0.1:{port}"),"voices":{"es":"em_alex","en":"en_US-lessac-medium"}}})).unwrap()).unwrap();
    }, true).await;
    let (brain_io, fake) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(brain_io);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(read, write));
    let brain = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(fake);
        let mut lines = BufReader::new(read).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        for event in [
            serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}),
            serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Haz un push a master cuando termines con el resto. "}}),
            serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Listo, ya he creado el pull request y el deploy."}}),
            serde_json::json!({"type":"agent_settled","aborted":false}),
        ] { write.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
        let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        write.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"Haz un push a master cuando termines con el resto. Listo, ya he creado el pull request y el deploy."}})).as_bytes()).await.unwrap();
    });
    voice_set(&mut client, true).await; send_turn(&mut client, "voice-test", None).await;
    spoken_final(&mut client).await; let sid = spoken_start(&mut client).await;
    tokio::time::timeout(Duration::from_secs(5), async { loop { if let Event::Message(e) = client.next().await.unwrap() { if let Message::ControlSpeakEnd(end) = e.message { assert_eq!(end.stream_id, sid); assert_eq!(end.reason, None); break; } } } }).await.unwrap();
    let mut requests = Vec::new(); while let Ok(request) = rx.try_recv() { requests.push(request); }
    assert!(requests.len() >= 2, "{requests:?}");
    let text = requests.iter().map(|r| r["text"].as_str().unwrap()).collect::<Vec<_>>().join(" ");
    assert!(text.contains("Haz un push a master cuando termines con el resto.")); assert!(text.contains("Listo, ya he creado el pull request y el deploy."));
    assert!(requests.iter().all(|r| r["voice"]["name"] == "em_alex"), "{requests:?}");
    brain.await.unwrap(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_long_reply_synthesizes_every_chunk_in_one_stream() {
    let (record, mut recorded) = tokio::sync::mpsc::unbounded_channel();
    let (port, tts) = fake_tts_recording(Some(record)).await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let text = format!("{}{}", "Hola mundo. ".repeat(140), "Otra frase. ".repeat(140)).trim_end().to_owned();
    assert!(text.chars().count() > 3000);
    let brain = custom_spoken_brain(&server, text.clone());
    voice_set(&mut client, true).await; send_turn(&mut client, "long-reply", None).await;
    spoken_final(&mut client).await; let sid = spoken_start(&mut client).await;
    let (mut seq, mut bytes, mut last) = (0, 0, 0);
    tokio::time::timeout(Duration::from_secs(12), async { loop { match client.next().await.unwrap() {
        Event::Frame(frame) => { assert_eq!(frame.stream_id, sid); assert_eq!(frame.seq, seq); seq += 1; bytes += frame.payload.len(); if frame.last { last += 1; } },
        Event::Message(e) => if let Message::ControlSpeakEnd(end) = e.message { assert_eq!(end.stream_id, sid); assert_eq!(end.reason, None); break; },
        _ => {}
    } } }).await.unwrap();
    let mut chunks = Vec::new(); while let Ok(chunk) = recorded.try_recv() { chunks.push(chunk); }
    assert!(chunks.len() > 1); assert!(chunks.iter().all(|c| c.chars().count() <= 2000));
    assert_eq!(chunks.join(" "), text); assert_eq!(bytes, chunks.len() * 96000); assert_eq!(last, 1);
    brain.await.unwrap(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_long_multibyte_speak_start_is_bounded_and_all_text_is_synthesized() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (record, mut recorded) = tokio::sync::mpsc::unbounded_channel();
    let tts = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let record = record.clone();
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let Some(line) = BufReader::new(r).lines().next_line().await.unwrap() else { return };
                let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                record.send(event["data"]["text"].as_str().unwrap().to_owned()).unwrap();
                w.write_all(b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n{\"type\":\"audio-chunk\",\"payload_length\":4}\n\0\0\0\0{\"type\":\"audio-stop\"}\n").await.unwrap();
            });
        }
    });
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let text = "ñ".repeat(nova_proto::MAX_CONTROL_TEXT_BYTES / 2 + 1);
    let brain = custom_spoken_brain(&server, text.clone());
    voice_set(&mut client, true).await; send_turn(&mut client, "multibyte", None).await;
    let mut started = false; let mut frames = 0;
    tokio::time::timeout(Duration::from_secs(10), async { loop { match client.next().await.unwrap() {
        Event::Message(e) => match e.message {
            Message::ControlSpeakStart(s) => { assert!(s.text.len() <= nova_proto::MAX_CONTROL_TEXT_BYTES); assert!(text.starts_with(&s.text)); started = true; },
            Message::ControlSpeakEnd(end) => { assert_eq!(end.reason, None); break; },
            _ => {}
        },
        Event::Frame(_) => frames += 1,
        _ => {}
    } } }).await.unwrap();
    let mut synthesized = String::new(); while let Ok(chunk) = recorded.try_recv() { synthesized.push_str(&chunk); }
    assert!(started && frames > 1); assert_eq!(synthesized, text);
    brain.await.unwrap(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_speech_queue_drops_oldest_and_logs() {
    const CHILD: &str = "NOVA_SPEECH_QUEUE_LOG_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "esp_speech_queue_drops_oldest_and_logs", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stderr).contains("dropping oldest queued speech"));
        return;
    }
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (release, wait) = tokio::sync::oneshot::channel();
    let fake_brain = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let mut wait = Some(wait);
        while let Ok(Some(line)) = lines.next_line().await {
            let prompt: serde_json::Value = serde_json::from_str(&line).unwrap();
            if let Some(wait) = wait.take() { let _ = wait.await; }
            for event in [serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), serde_json::json!({"type":"agent_settled","aborted":false})] {
                w.write_all(format!("{event}\n").as_bytes()).await.unwrap();
            }
            let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"hola"}})).as_bytes()).await.unwrap();
        }
    });
    voice_set(&mut client, true).await;
    for i in 1..=5 { send_turn(&mut client, &format!("queued-{i}"), None).await; }
    tokio::time::timeout(Duration::from_secs(5), async { loop { if let Event::Message(e) = client.next().await.unwrap() {
        if matches!(e.message, Message::ControlTurnEvent(nova_proto::ControlTurnEvent { turn_id: 5, kind: nova_proto::ControlTurnEventKind::Queued, .. })) { break; }
    } } }).await.unwrap();
    release.send(()).unwrap();
    let mut starts = Vec::new(); let mut ends = 0;
    tokio::time::timeout(Duration::from_secs(15), async { loop { if let Event::Message(e) = client.next().await.unwrap() { match e.message {
        Message::ControlSpeakStart(s) => starts.push(s.turn_id),
        Message::ControlSpeakEnd(end) => { assert_eq!(end.reason, None); ends += 1; if ends == 4 { break; } },
        _ => {}
    } } } }).await.unwrap();
    assert_eq!(starts, vec![1, 3, 4, 5]);
    fake_brain.abort(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_later_chunk_failure_reports_partial_and_finishes_audio() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (seen_tx, mut seen_rx) = tokio::sync::mpsc::unbounded_channel();
    let tts = tokio::spawn(async move {
        for i in 0..2 {
            let (stream, _) = listener.accept().await.unwrap(); let (r, mut w) = stream.into_split();
            let line = BufReader::new(r).lines().next_line().await.unwrap().unwrap();
            seen_tx.send(line).unwrap();
            if i == 0 { w.write_all(b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n{\"type\":\"audio-chunk\",\"payload_length\":4}\n\0\0\0\0{\"type\":\"audio-stop\"}\n").await.unwrap(); }
        }
        // Keep listening to detect an erroneous third synthesis request.
        if let Ok(Ok(_)) = tokio::time::timeout(Duration::from_millis(500), listener.accept()).await { panic!("synthesized a chunk after failure"); }
    });
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let text = "Sentence. ".repeat(450);
    let brain = custom_spoken_brain(&server, text);
    voice_set(&mut client, true).await; send_turn(&mut client, "partial-later", None).await;
    spoken_final(&mut client).await; let sid = spoken_start(&mut client).await;
    let mut seq = 0; let mut last = 0; let mut bytes = 0;
    tokio::time::timeout(Duration::from_secs(5), async { loop { match client.next().await.unwrap() {
        Event::Frame(frame) => { assert_eq!(frame.stream_id, sid); assert_eq!(frame.seq, seq); seq += 1; bytes += frame.payload.len(); if frame.last { last += 1; } },
        Event::Message(e) => if let Message::ControlSpeakEnd(end) = e.message { assert_eq!(end.stream_id, sid); assert_eq!(end.reason.as_deref(), Some("partial")); break; }, _ => {}
    } } }).await.unwrap();
    assert_eq!(bytes, 4); assert_eq!(last, 1);
    tts.await.unwrap(); assert_eq!(seen_rx.recv().await.is_some(), true); assert_eq!(seen_rx.recv().await.is_some(), true); assert!(seen_rx.recv().await.is_none());
    brain.await.unwrap(); server.shutdown().await;
}

#[tokio::test]
async fn esp_midstream_tts_error_finishes_last_frame() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let tts = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap(); let (r, mut w) = stream.into_split();
        let _ = BufReader::new(r).lines().next_line().await;
        w.write_all(b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n{\"type\":\"audio-chunk\",\"payload_length\":4}\n\0\0\0\0").await.unwrap();
    });
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let brain = spoken_test_brain(&server);
    voice_set(&mut client, true).await; send_turn(&mut client, "partial-tts", None).await;
    spoken_final(&mut client).await; let sid = spoken_start(&mut client).await;
    let mut last = false;
    tokio::time::timeout(Duration::from_secs(5), async { loop { match client.next().await.unwrap() {
        Event::Frame(frame) => { assert_eq!(frame.stream_id, sid); if frame.last { assert!(!frame.payload.is_empty()); last = true; } },
        Event::Message(e) => if let Message::ControlSpeakEnd(end) = e.message { assert_eq!(end.stream_id, sid); assert_eq!(end.reason, None); assert!(last); break; },
        _ => {}
    } } }).await.unwrap();
    brain.abort(); tts.await.unwrap(); server.shutdown().await;
}

#[tokio::test]
async fn esp_voice_off_has_no_speech() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let brain = spoken_test_brain(&server);
    voice_set(&mut client, true).await;
    voice_set(&mut client, false).await;
    send_turn(&mut client, "off", None).await;
    spoken_final(&mut client).await;
    let result = tokio::time::timeout(Duration::from_millis(300), async {
        loop { match client.next().await.unwrap() { Event::Frame(_) => panic!("unexpected audio"), Event::Message(e) if matches!(e.message, Message::ControlSpeakStart(_) | Message::ControlSpeakEnd(_)) => panic!("unexpected speech"), _ => {} } }
    }).await;
    assert!(result.is_err()); brain.abort(); tts.abort(); server.shutdown().await;
}

// Submit both turns before releasing the brain, so the second reply queues behind
// the first speech stream rather than superseding it as a new interaction.
async fn queued_speech_fixture(client: &mut nova_link::Session, server: &serve::ServeHandle) -> (u32, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (release, wait) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let mut wait = Some(wait);
        while let Ok(Some(line)) = lines.next_line().await {
            let prompt: serde_json::Value = serde_json::from_str(&line).unwrap();
            if let Some(wait) = wait.take() { let _ = wait.await; }
            for event in [serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), serde_json::json!({"type":"agent_settled","aborted":false})] {
                if w.write_all(format!("{event}\n").as_bytes()).await.is_err() { return; }
            }
            let Some(line) = lines.next_line().await.unwrap() else { return };
            let last: serde_json::Value = serde_json::from_str(&line).unwrap();
            if w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"hola"}})).as_bytes()).await.is_err() { return; }
        }
    });
    voice_set(client, true).await;
    send_turn(client, "first-queued-speech", None).await;
    send_turn(client, "second-queued-speech", None).await;
    tokio::time::timeout(Duration::from_secs(5), async { loop { if let Event::Message(e) = client.next().await.unwrap() {
        if matches!(e.message, Message::ControlTurnEvent(nova_proto::ControlTurnEvent { turn_id: 2, kind: nova_proto::ControlTurnEventKind::Queued, .. })) { break; }
    } } }).await.unwrap();
    release.send(()).unwrap();
    let mut sid = None; let mut second_final = false;
    tokio::time::timeout(Duration::from_secs(5), async { while sid.is_none() || !second_final { match client.next().await.unwrap() {
        Event::Message(e) => match e.message {
            Message::ControlSpeakStart(s) => { assert_eq!(s.turn_id, 1); sid = Some(s.stream_id); },
            Message::ControlTextReply(r) if r.turn_id == Some(2) && r.kind == nova_proto::ControlTextReplyKind::Final => second_final = true,
            Message::ControlSpeakEnd(_) => panic!("first speech ended before second reply queued"),
            _ => {}
        },
        _ => {}
    } } }).await.unwrap();
    (sid.unwrap(), task)
}

#[tokio::test]
async fn esp_speak_cancel_clears_queued_speech() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let (sid, brain) = queued_speech_fixture(&mut client, &server).await;
    client.send(&Envelope::new("cancel-queued-speech", "control", None, Message::ControlSpeakCancel(nova_proto::ControlSpeakCancel { stream_id: sid }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async { loop { if let Event::Message(e) = client.next().await.unwrap() {
        if let Message::ControlSpeakEnd(end) = e.message { assert_eq!(end.stream_id, sid); assert_eq!(end.reason.as_deref(), Some("cancelled")); break; }
    } } }).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(400), async { loop { match client.next().await.unwrap() {
        Event::Message(e) if matches!(e.message, Message::ControlSpeakStart(_) | Message::ControlSpeakEnd(_)) => panic!("queued speech resumed after cancel"),
        Event::Frame(_) => panic!("audio after cancel"), _ => {}
    } } }).await.is_err());
    brain.abort(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_listen_start_supersedes_and_clears_queued_speech() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let (sid, brain) = queued_speech_fixture(&mut client, &server).await;
    client.send(&Envelope::new("interrupt-listen", "control", None, Message::ControlListenStart(nova_proto::ControlListenStart { format: "pcm16".into(), rate: 16000, channels: 1, max_ms: None, wake: false }))).await.unwrap();
    let mut ended = false; let mut accepted = false;
    tokio::time::timeout(Duration::from_secs(3), async { while !ended || !accepted { match client.next().await.unwrap() {
        Event::Message(e) => match e.message {
            Message::ControlSpeakEnd(end) => { assert_eq!(end.stream_id, sid); assert_eq!(end.reason.as_deref(), Some("superseded")); ended = true; },
            Message::ControlListenAccept(_) => accepted = true,
            Message::ControlSpeakStart(s) => panic!("queued stream {} started", s.stream_id), _ => {}
        },
        Event::Frame(f) if ended => panic!("stale frame {} after supersede", f.stream_id), _ => {}
    } } }).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(400), async { loop { match client.next().await.unwrap() {
        Event::Message(e) if matches!(e.message, Message::ControlSpeakStart(_) | Message::ControlSpeakEnd(_)) => panic!("queued speech resumed"),
        Event::Frame(_) => panic!("audio after supersede"), _ => {}
    } } }).await.is_err());
    brain.abort(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_text_input_supersedes_and_clears_queued_speech() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let (sid, brain) = queued_speech_fixture(&mut client, &server).await;
    send_turn(&mut client, "interrupt-text", None).await;
    let mut ended = false;
    tokio::time::timeout(Duration::from_secs(5), async { loop { match client.next().await.unwrap() {
        Event::Message(e) => match e.message {
            Message::ControlSpeakEnd(end) => { assert_eq!(end.stream_id, sid); assert_eq!(end.reason.as_deref(), Some("superseded")); ended = true; },
            Message::ControlSpeakStart(start) => { assert!(ended); assert_eq!(start.turn_id, 3, "queued speech was not cleared"); break; }, _ => {}
        },
        Event::Frame(f) if ended => panic!("stale frame {} after supersede", f.stream_id), _ => {}
    } } }).await.unwrap();
    brain.abort(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_speak_cancel_stops_audio() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let brain = spoken_test_brain(&server);
    voice_set(&mut client, true).await; send_turn(&mut client, "cancel", None).await;
    spoken_final(&mut client).await; let sid = spoken_start(&mut client).await;
    client.send(&Envelope::new("cancel-speech", "control", None, Message::ControlSpeakCancel(nova_proto::ControlSpeakCancel { stream_id: sid }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async { loop { if let Event::Message(e) = client.next().await.unwrap() { if let Message::ControlSpeakEnd(end) = e.message { assert_eq!(end.stream_id, sid); assert_eq!(end.reason.as_deref(), Some("cancelled")); break; } } } }).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(300), async { loop { if let Event::Frame(_) = client.next().await.unwrap() { panic!("audio after cancel"); } } }).await.is_err());
    brain.abort(); tts.abort(); server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn esp_speak_supersedes_active_stream() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let brain = spoken_test_brain(&server);
    voice_set(&mut client, true).await; send_turn(&mut client, "first-spoken", None).await;
    spoken_final(&mut client).await; let old = spoken_start(&mut client).await;
    send_turn(&mut client, "second-spoken", None).await;
    let mut ended = false; let mut final_seen = false;
    tokio::time::timeout(Duration::from_secs(5), async { loop { match client.next().await.unwrap() {
        Event::Message(e) => match e.message {
            Message::ControlTextReply(r) if r.kind == nova_proto::ControlTextReplyKind::Final => final_seen = true,
            Message::ControlSpeakEnd(end) => { assert_eq!(end.stream_id, old); assert_eq!(end.reason.as_deref(), Some("superseded")); ended = true; },
            Message::ControlSpeakStart(start) => { assert!(ended && final_seen); assert_ne!(start.stream_id, old); break; },
            _ => {}
        },
        Event::Frame(f) => { assert!(!ended, "stale frame after supersede"); assert_eq!(f.stream_id, old); },
        _ => {}
    } } }).await.unwrap();
    brain.abort(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_tts_failure_falls_back_to_text() {
    let bound = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    bound.set_nonblocking(true).unwrap();
    let port = bound.local_addr().unwrap().port();
    let listener = tokio::net::TcpListener::from_std(bound).unwrap();
    let drop_connections = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await { drop(stream); }
    });
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let brain = spoken_test_brain(&server);
    voice_set(&mut client, true).await; send_turn(&mut client, "tts-down", None).await;
    spoken_final(&mut client).await; let sid = spoken_start(&mut client).await;
    tokio::time::timeout(Duration::from_secs(5), async { loop { match client.next().await.unwrap() {
        Event::Frame(_) => panic!("unexpected audio"),
        Event::Message(e) => if let Message::ControlSpeakEnd(end) = e.message { assert_eq!(end.stream_id, sid); assert_eq!(end.reason.as_deref(), Some("error")); break; },
        _ => {}
    } } }).await.unwrap();
    brain.abort(); server.shutdown().await; drop_connections.abort();
}

#[tokio::test]
async fn connection_refused_tts_finishes_with_error() {
    let bound = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = bound.local_addr().unwrap().port();
    drop(bound);
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let brain = spoken_test_brain(&server);
    voice_set(&mut client, true).await;
    send_turn(&mut client, "tts-refused", None).await;
    spoken_final(&mut client).await;
    let sid = spoken_start(&mut client).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match client.next().await.unwrap() {
                Event::Frame(_) => panic!("unexpected audio"),
                Event::Message(e) => if let Message::ControlSpeakEnd(end) = e.message {
                    assert_eq!(end.stream_id, sid);
                    assert_eq!(end.reason.as_deref(), Some("error"));
                    break;
                },
                _ => {}
            }
        }
    }).await.unwrap();
    brain.abort();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_off_at_short_stream_completion_has_one_end() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let tts = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let _ = BufReader::new(read).lines().next_line().await;
                let _ = write.write_all(b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n{\"type\":\"audio-chunk\",\"payload_length\":2}\n\0\0{\"type\":\"audio-stop\"}\n").await;
            });
        }
    });
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let brain = spoken_test_brain(&server);
    let mut ended = std::collections::HashSet::new();
    tokio::time::timeout(Duration::from_secs(30), async {
        for i in 0..30 {
            voice_set(&mut client, true).await;
            send_turn(&mut client, &format!("short-{i}"), None).await;
            let mut sid = None;
            loop {
                match client.next().await.unwrap() {
                    Event::Message(e) => match e.message {
                        Message::ControlSpeakStart(s) => { sid = Some(s.stream_id); },
                        Message::ControlSpeakEnd(end) => { assert!(ended.insert(end.stream_id), "duplicate end for {}", end.stream_id); assert_eq!(Some(end.stream_id), sid); break; },
                        _ => {}
                    },
                    Event::Frame(frame) => {
                        assert!(!ended.contains(&frame.stream_id), "audio after end");
                        assert_eq!(Some(frame.stream_id), sid);
                        if frame.last { voice_set(&mut client, false).await; }
                    },
                    _ => {}
                }
            }
            voice_set(&mut client, false).await;
        }
        while let Ok(event) = tokio::time::timeout(Duration::from_millis(200), client.next()).await {
            match event.unwrap() {
                Event::Message(e) => if let Message::ControlSpeakEnd(end) = e.message { assert!(ended.insert(end.stream_id), "duplicate end for {}", end.stream_id); },
                Event::Frame(frame) => assert!(!ended.contains(&frame.stream_id), "audio after end"),
                _ => {}
            }
        }
    }).await.unwrap();
    assert_eq!(ended.len(), 30);
    brain.abort(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn voice_set_requires_audio_capability() {
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    voice_set(&mut client, true).await;
    let event = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap();
    assert!(matches!(event, Event::Message(e) if e.r#ref.as_deref() == Some("voice-set") && matches!(e.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, .. }))));
    server.shutdown().await;
}

#[tokio::test]
async fn refused_voice_set_replies_with_ref() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let mut envelope = Envelope::new("refused", "control", None, Message::ControlVoiceSet(nova_proto::ControlVoiceSet { speak: true }));
    envelope.crit = Some(vec!["future_field".into()]);
    client.send(&envelope).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected error") };
    assert_eq!(reply.r#ref.as_deref(), Some("refused"));
    assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, r#ref: Some(ref r), .. }) if r == "refused"));
    tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn unknown_speak_cancel_replies_not_found_with_ref() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    client.send(&Envelope::new("unknown", "control", None, Message::ControlSpeakCancel(nova_proto::ControlSpeakCancel { stream_id: 999 }))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected error") };
    assert_eq!(reply.r#ref.as_deref(), Some("unknown"));
    assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::NotFound, r#ref: Some(ref r), .. }) if r == "unknown"));
    tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn speak_done_clears_active_stream() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let brain = spoken_test_brain(&server);
    voice_set(&mut client, true).await; send_turn(&mut client, "done", None).await;
    spoken_final(&mut client).await; let sid = spoken_start(&mut client).await;
    client.send(&Envelope::new("done", "control", None, Message::ControlSpeakDone(nova_proto::ControlSpeakDone { stream_id: sid }))).await.unwrap();
    client.send(&Envelope::new("cancel-done", "control", None, Message::ControlSpeakCancel(nova_proto::ControlSpeakCancel { stream_id: sid }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async { loop { match client.next().await.unwrap() {
        Event::Message(e) if matches!(e.message, Message::ControlSpeakEnd(_)) => panic!("unexpected end"),
        Event::Message(e) if e.r#ref.as_deref() == Some("cancel-done") => { assert!(matches!(e.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::NotFound, .. }))); break; },
        _ => {}
    } } }).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(300), async { loop { if let Event::Message(e) = client.next().await.unwrap() { assert!(!matches!(e.message, Message::ControlSpeakEnd(_)), "unexpected end"); } } }).await.is_err());
    brain.abort(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn voice_off_cancels_active_speech() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let brain = spoken_test_brain(&server);
    voice_set(&mut client, true).await; send_turn(&mut client, "off-active", None).await;
    spoken_final(&mut client).await; let sid = spoken_start(&mut client).await;
    voice_set(&mut client, false).await;
    tokio::time::timeout(Duration::from_secs(3), async { loop { if let Event::Message(e) = client.next().await.unwrap() { if let Message::ControlSpeakEnd(end) = e.message { assert_eq!(end.stream_id, sid); assert_eq!(end.reason.as_deref(), Some("cancelled")); break; } } } }).await.unwrap();
    brain.abort(); tts.abort(); server.shutdown().await;
}

#[tokio::test]
async fn minor_eight_voice_set_is_unsupported() {
    let (port, tts) = fake_tts().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, 8).await;
    let brain = spoken_test_brain(&server);
    voice_set(&mut client, true).await;
    let event = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap();
    assert!(matches!(event, Event::Message(e) if e.r#ref.as_deref() == Some("voice-set") && matches!(e.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, .. }))));
    send_turn(&mut client, "old-client", None).await; spoken_final(&mut client).await;
    assert!(tokio::time::timeout(Duration::from_millis(300), async { loop { match client.next().await.unwrap() { Event::Frame(_) => panic!("unexpected frame"), Event::Message(e) if matches!(e.message, Message::ControlSpeakStart(_)) => panic!("unexpected speech"), _ => {} } } }).await.is_err());
    brain.abort(); tts.abort(); server.shutdown().await;
}

async fn fake_stt() -> (u16, tokio::task::JoinHandle<()>) { fake_stt_text("hola".into()).await }

async fn fake_stt_text(text: String) -> (u16, tokio::task::JoinHandle<()>) {
    let (port, _, task) = fake_stt_record(text).await;
    (port, task)
}

async fn fake_stt_record(text: String) -> (
    u16,
    tokio::sync::mpsc::UnboundedReceiver<serde_json::Value>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let text = text.clone();
            let tx = tx.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut reader = BufReader::new(read);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap() == 0 { break; }
                    let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                    if event["type"] == "transcribe" {
                        let _ = tx.send(event["data"].clone());
                    }
                    let length = event["payload_length"].as_u64().unwrap_or(0) as usize;
                    let mut payload = vec![0; length];
                    reader.read_exact(&mut payload).await.unwrap();
                    if event["type"] == "audio-stop" {
                        let data = serde_json::to_vec(&serde_json::json!({"text": text})).unwrap();
                        write.write_all(format!("{{\"type\":\"transcript\",\"data_length\":{}}}\n", data.len()).as_bytes()).await.unwrap();
                        write.write_all(&data).await.unwrap();
                        break;
                    }
                }
            });
        }
    });
    (port, rx, task)
}

async fn gated_stt() -> (u16, tokio::sync::mpsc::UnboundedReceiver<()>, std::sync::Arc<tokio::sync::Notify>, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (started_tx, started_rx) = tokio::sync::mpsc::unbounded_channel();
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let task_release = release.clone();
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let tx = started_tx.clone(); let release = task_release.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split(); let mut reader = BufReader::new(read);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap() == 0 { break; }
                    let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                    let mut payload = vec![0; event["payload_length"].as_u64().unwrap_or(0) as usize];
                    reader.read_exact(&mut payload).await.unwrap();
                    if event["type"] == "audio-stop" {
                        let _ = tx.send(()); release.notified().await;
                        let _ = write.write_all(b"{\"type\":\"transcript\",\"data\":{\"text\":\"hola\"}}\n").await;
                        break;
                    }
                }
            });
        }
    });
    (port, started_rx, release, task)
}

async fn listen_start(client: &mut nova_link::Session, id: &str) {
    client.send(&Envelope::new(id, "control", None, Message::ControlListenStart(nova_proto::ControlListenStart { format: "pcm16".into(), rate: 16000, channels: 1, max_ms: None, wake: false }))).await.unwrap();
}

#[tokio::test]
async fn wake_listen_rejects_family_speech_and_allows_next_listen() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn history(
        client: &mut nova_link::Session,
        lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        writer: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        id: &str,
    ) -> serde_json::Value {
        let request = Message::ControlConversationHistory(nova_proto::ControlConversationHistory {});
        client.send(&Envelope::new(id, "control", None, request)).await.unwrap();
        for (kind, data) in [
            ("get_state", serde_json::json!({"sessionId": "active-id", "isStreaming": false})),
            ("get_messages", serde_json::json!({"messages": [
                {"role": "user", "content": [{"type": "text", "text": "earlier"}]}
            ]})),
        ] {
            let line = tokio::time::timeout(Duration::from_secs(3), lines.next_line())
                .await.unwrap().unwrap().unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["type"], kind);
            let response = serde_json::json!({
                "type": "response", "id": request["id"], "success": true, "data": data
            });
            writer.write_all(format!("{response}\n").as_bytes()).await.unwrap();
        }
        loop {
            let Event::Message(reply) = next_reply(client).await else { continue };
            if reply.r#ref.as_deref() == Some(id) {
                let Message::ControlConversationHistoryResult(result) = reply.message else {
                    panic!("expected history: {:?}", reply.message);
                };
                return serde_json::to_value(result).unwrap();
            }
        }
    }

    let (port, fake) = fake_stt_text("Maple, te quiero mucho".into()).await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::PROTOCOL_MINOR).await;
    let (brain, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(read, write));
    let (read, mut write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read).lines();
    let before = history(&mut client, &mut lines, &mut write, "history-before").await;
    client.send(&Envelope::new("wake", "control", None,
        Message::ControlListenStart(nova_proto::ControlListenStart {
            format: "pcm16".into(), rate: 16000, channels: 1, max_ms: None, wake: true,
        }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected accept") };
    let Message::ControlListenAccept(accept) = reply.message else { panic!("expected accept") };
    voice_frame(&mut client, accept.stream_id, 0, true, 640).await;
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client))
        .await.unwrap() else { panic!("expected cancellation") };
    assert_eq!(reply.r#ref.as_deref(), Some("wake"));
    assert!(matches!(reply.message, Message::ControlListenEnd(end)
        if end.stream_id == accept.stream_id && end.reason == nova_proto::ControlListenEndReason::Cancelled));
    assert!(tokio::time::timeout(Duration::from_millis(250), lines.next_line()).await.is_err());
    let after = history(&mut client, &mut lines, &mut write, "history-after").await;
    assert_eq!(before, after);
    let next = accept_listen(&mut client, "normal").await;
    voice_frame(&mut client, next, 0, true, 640).await;
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client))
        .await.unwrap() else { panic!("expected transcript") };
    assert!(matches!(reply.message, Message::ControlTranscript(transcript)
        if transcript.text == "Maple, te quiero mucho"));
    fake.abort();
    server.shutdown().await;
}

async fn wake_test_start(client: &mut nova_link::Session, id: &str, max_ms: Option<u32>) -> u32 {
    let start = nova_proto::ControlListenStart {
        format: "pcm16".into(),
        rate: 16000,
        channels: 1,
        max_ms,
        wake: true,
    };
    let request = Envelope::new(id, "control", None, Message::ControlListenStart(start));
    client.send(&request).await.unwrap();
    loop {
        let Event::Message(reply) = next_reply(client).await else { continue };
        if reply.r#ref.as_deref() == Some(id) {
            let Message::ControlListenAccept(accept) = reply.message else {
                panic!("expected accept: {:?}", reply.message);
            };
            return accept.stream_id;
        }
    }
}

#[tokio::test]
async fn wake_test_diagnostics_outcomes() {
    const CHILD: &str = "NOVA_TEST_WAKE_DIAGNOSTICS";
    if let Ok(outcome) = std::env::var(CHILD) {
        let text = if outcome == "confirmed" { "Oye Nova Magnet" } else { "Maple Nora" };
        let (port, fake) = fake_stt_text(text.into()).await;
        let (_tmp, _store, server, mut client) = chat_fixture_esp(port, 16).await;
        let stream = wake_test_start(&mut client, "wake", None).await;
        if outcome == "cancelled_by_device" {
            voice_frame(&mut client, stream, 0, false, 640).await;
            let cancel = nova_proto::ControlListenCancel { stream_id: stream };
            let request = Envelope::new("cancel", "control", None, Message::ControlListenCancel(cancel));
            client.send(&request).await.unwrap();
        } else {
            if outcome == "stt_error" {
                fake.abort();
            }
            let size = if outcome == "empty_transcript" { 0 } else { 640 };
            voice_frame(&mut client, stream, 0, true, size).await;
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let Event::Message(reply) = next_reply(&mut client).await else { continue };
                match reply.message {
                    Message::ControlTranscript(_) if outcome == "confirmed" => break,
                    Message::ControlListenEnd(end)
                        if end.reason == nova_proto::ControlListenEndReason::Cancelled
                            || end.reason == nova_proto::ControlListenEndReason::Error => break,
                    _ => {},
                }
            }
        }).await.unwrap();
        tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
        }).await.unwrap();
        fake.abort();
        server.shutdown().await;
        return;
    }
    for outcome in ["confirmed", "not_confirmed", "empty_transcript", "stt_error",
        "cancelled_by_device"] {
        use std::io::{BufRead, Write};
        use std::process::Stdio;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "wake_test_diagnostics_outcomes", "--nocapture"])
            .env(CHILD, outcome).stdin(Stdio::piped()).stderr(Stdio::piped())
            .stdout(Stdio::null()).spawn().unwrap();
        let (seen, received) = std::sync::mpsc::channel();
        let stderr = child.stderr.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut output = String::new();
            for line in std::io::BufReader::new(stderr).lines() {
                let line = line.unwrap();
                if line.starts_with("wake node=") { let _ = seen.send(()); }
                output.push_str(&line);
                output.push('\n');
            }
            output
        });
        let observed = received.recv_timeout(Duration::from_secs(5));
        writeln!(child.stdin.take().unwrap()).unwrap();
        let status = child.wait().unwrap();
        let stderr = reader.join().unwrap();
        assert!(status.success(), "{outcome}: {stderr}");
        assert!(observed.is_ok(), "timed out waiting for {outcome}: {stderr}");
        let lines: Vec<_> = stderr.lines().filter(|line| line.starts_with("wake node=")).collect();
        assert_eq!(lines.len(), 1, "{outcome}: {stderr}");
        let line = lines[0];
        assert!(line.contains(&format!("outcome={outcome}")), "{line}");
        let (ms, words, index, similarity) = match outcome {
            "confirmed" => (20, 3, "0", "none"),
            "not_confirmed" => (20, 2, "none", "near"),
            "empty_transcript" => (0, 0, "none", "none"),
            "stt_error" | "cancelled_by_device" => (20, 0, "none", "none"),
            _ => unreachable!(),
        };
        let expected = format!("wake node=\"control\" stream=1 outcome={outcome} \
            audio_ms={ms} peak=0 rms=0 preroll_peak=0 preroll_rms=0 \
            words={words} word_index={index} similarity={similarity}");
        assert_eq!(line, expected);
        println!("{line}");
        assert!(!line.contains("Maple"));
        assert!(!line.contains("Magnet"));
    }
}

#[tokio::test]
async fn wake_test_transcript_and_brain() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    for (minor, wake, input, expected) in [
        (16, true, "Oye Nova, enciende la luz", "enciende la luz"),
        (16, false, "Maple, te quiero mucho", "Maple, te quiero mucho"),
        (15, true, "Maple, te quiero mucho", "Maple, te quiero mucho"),
    ] {
        let (port, fake) = fake_stt_text(input.into()).await;
        let (_tmp, _store, server, mut client) = chat_fixture_esp(port, minor).await;
        let (brain, peer) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(read, write));
        let mut lines = BufReader::new(peer).lines();
        let stream = if wake {
            wake_test_start(&mut client, "listen", None).await
        } else {
            accept_listen(&mut client, "listen").await
        };
        voice_frame(&mut client, stream, 0, true, 640).await;
        let Event::Message(reply) = next_reply(&mut client).await else { panic!("transcript") };
        assert!(matches!(reply.message, Message::ControlTranscript(t) if t.text == expected));
        let line = tokio::time::timeout(Duration::from_secs(3), lines.next_line())
            .await.unwrap().unwrap().unwrap();
        let prompt: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert!(prompt["message"].as_str().unwrap().starts_with(&format!("{expected}\n\n[Nota interna de Nova] Ahora: ")));
        fake.abort();
        server.shutdown().await;
    }
}

#[tokio::test]
async fn wake_test_language_and_empty_transcript() {
    for (wake, text, language) in [
        (true, "Oye Nova", Some("es")),
        (false, "", Some("es")),
    ] {
        let (port, mut requests, fake) = fake_stt_record(text.into()).await;
        let (_tmp, _store, server, mut client) = chat_fixture_esp(port, 16).await;
        let stream = if wake {
            wake_test_start(&mut client, "listen", None).await
        } else {
            accept_listen(&mut client, "listen").await
        };
        voice_frame(&mut client, stream, 0, true, 640).await;
        let data = tokio::time::timeout(Duration::from_secs(3), requests.recv())
            .await.unwrap().unwrap();
        assert_eq!(data.get("language").and_then(|v| v.as_str()), language);
        let Event::Message(reply) = next_reply(&mut client).await else { panic!("transcript") };
        assert_eq!(reply.r#ref.as_deref(), Some("listen"));
        assert!(matches!(reply.message, Message::ControlTranscript(t)
            if t.stream_id == stream && t.text.is_empty() && t.final_));
        no_voice_events(&mut client).await;
        fake.abort();
        server.shutdown().await;
    }
}

#[tokio::test]
async fn wake_test_notification_speech_does_not_answer() {
    let (port, text, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut client) = chat_fixture_esp(port, 16).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", 16).await;
    let event = nova_proto::AttentionEvent { question: None,
        session: "question".into(),
        kind: nova_proto::AttentionKind::NeedsYou,
        title: "session".into(),
        cwd: "/tmp".into(),
        since: 1,
        detail: Some("question".into()),
        question_id: Some("q".into()),
        options: Some(vec!["yes".into(), "no".into()]),
        update_only: false,
    };
    node.send(&Envelope::new("ask", "node", None, Message::AttentionEvent(event)))
        .await.unwrap();
    let _ = client.next().await.unwrap();
    let id = store.list_attention(true).unwrap()[0].id;
    voice_set(&mut client, true).await;
    notification_say(&mut client, &text, "dime las notificaciones", "entry").await;
    let _ = notification_spoken(&mut client).await;
    *text.lock().unwrap() = "sí".into();
    let stream = wake_test_start(&mut client, "wake", None).await;
    voice_frame(&mut client, stream, 0, true, 640).await;
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected end") };
    assert!(matches!(reply.message, Message::ControlListenEnd(end)
        if end.reason == nova_proto::ControlListenEndReason::Cancelled));
    assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    assert!(tokio::time::timeout(Duration::from_millis(250), node.next()).await.is_err());
    no_voice_events(&mut client).await;
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn wake_test_limit_then_cancelled() {
    let (port, fake) = fake_stt_text("Maple, te quiero mucho".into()).await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, 16).await;
    let stream = wake_test_start(&mut client, "wake-limit", Some(1000)).await;
    voice_frame(&mut client, stream, 0, false, 640).await;
    for reason in [nova_proto::ControlListenEndReason::Limit,
        nova_proto::ControlListenEndReason::Cancelled] {
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3),
            next_reply(&mut client)).await.unwrap() else { panic!("expected end") };
        assert!(matches!(reply.message, Message::ControlListenEnd(end)
            if end.stream_id == stream && end.reason == reason));
    }
    no_voice_events(&mut client).await;
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn wake_test_client_cancel_does_not_affect_next_listen() {
    let (port, fake) = fake_stt_text("Maple, te quiero mucho".into()).await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, 16).await;
    let stream = wake_test_start(&mut client, "wake", None).await;
    let cancel = nova_proto::ControlListenCancel { stream_id: stream };
    client.send(&Envelope::new("cancel", "control", None, Message::ControlListenCancel(cancel)))
        .await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected end") };
    assert!(matches!(reply.message, Message::ControlListenEnd(end)
        if end.reason == nova_proto::ControlListenEndReason::Cancelled));
    let stream = accept_listen(&mut client, "normal").await;
    voice_frame(&mut client, stream, 0, true, 640).await;
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("transcript") };
    assert!(matches!(reply.message, Message::ControlTranscript(t) if t.text == "Maple, te quiero mucho"));
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn esp_start_cancel_and_restart_preserves_stream_lifecycle() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let first = accept_listen(&mut client, "first").await;
    client.send(&Envelope::new("cancel", "control", None, Message::ControlListenCancel(nova_proto::ControlListenCancel { stream_id: first }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected end") };
    assert_eq!(reply.r#ref.as_deref(), Some("cancel"));
    assert!(matches!(reply.message, Message::ControlListenEnd(e) if e.stream_id == first && e.reason == nova_proto::ControlListenEndReason::Cancelled));
    assert!(accept_listen(&mut client, "next").await > first);
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_pending_probe_rejects_rapid_starts_immediately() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    server.set_stt_probe_delay_for_test(Duration::from_secs(2));
    listen_start(&mut client, "first").await;
    for i in 1..20 { listen_start(&mut client, &format!("extra-{i}")).await; }
    for i in 1..20 {
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(1), next_reply(&mut client)).await.expect("immediate busy") else { panic!("expected busy") };
        assert_eq!(reply.r#ref.as_deref(), Some(format!("extra-{i}").as_str()));
        assert!(matches!(reply.message, Message::ControlListenReject(nova_proto::ControlListenReject { reason: nova_proto::ControlListenRejectReason::Busy })));
    }
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected accept") };
    assert_eq!(reply.r#ref.as_deref(), Some("first"));
    assert!(matches!(reply.message, Message::ControlListenAccept(_)));
    client.send(&Envelope::new("alive", "control", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected alive reply") };
    assert_eq!(reply.r#ref.as_deref(), Some("alive"));
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_pending_probe_cancel_success_and_failure() {
    for success in [true, false] {
        let (port, mut fake) = fake_stt().await;
        if !success { fake.abort(); let _ = (&mut fake).await; }
        let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
        server.set_stt_probe_delay_for_test(Duration::from_millis(600));
        listen_start(&mut client, "first").await;
        client.send(&Envelope::new("cancel", "control", None, Message::ControlListenCancel(nova_proto::ControlListenCancel { stream_id: 1 }))).await.unwrap();
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(2), next_reply(&mut client)).await.unwrap() else { panic!("expected start reply") };
        assert_eq!(reply.r#ref.as_deref(), Some("first"));
        if success {
            assert!(matches!(reply.message, Message::ControlListenAccept(a) if a.stream_id == 1));
            let Event::Message(end) = next_reply(&mut client).await else { panic!("expected end") };
            assert_eq!(end.r#ref.as_deref(), Some("cancel"));
            assert!(matches!(end.message, Message::ControlListenEnd(e) if e.stream_id == 1 && e.reason == nova_proto::ControlListenEndReason::Cancelled));
        } else {
            assert!(matches!(reply.message, Message::ControlListenReject(nova_proto::ControlListenReject { reason: nova_proto::ControlListenRejectReason::SttUnavailable })));
        }
        assert!(tokio::time::timeout(Duration::from_millis(150), next_reply(&mut client)).await.is_err(), "unexpected end or other reply");
        client.send(&Envelope::new("again", "control", None, Message::ControlListenCancel(nova_proto::ControlListenCancel { stream_id: 1 }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected not found") };
        assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::NotFound));
        if success { fake.abort(); }
        server.shutdown().await;
    }
}

#[tokio::test]
async fn esp_transcription_busy_logs_stream_and_elapsed() {
    const CHILD: &str = "NOVA_TEST_STT_BUSY_LOG_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "esp_transcription_busy_logs_stream_and_elapsed", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed: {stderr}");
        assert!(stderr.lines().any(|line| line.contains("control control:") && line.contains("stream 1") && line.contains("transcription") && line.contains("busy") && line.contains("elapsed")), "missing busy diagnostic: {stderr}");
        return;
    }
    let (port, mut started, _release, fake) = gated_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let stream = accept_listen(&mut client, "first").await;
    voice_frame(&mut client, stream, 0, true, 640).await;
    tokio::time::timeout(Duration::from_secs(3), started.recv()).await.unwrap().unwrap();
    listen_start(&mut client, "busy").await;
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected busy") };
    assert_eq!(reply.r#ref.as_deref(), Some("busy"));
    assert!(matches!(reply.message, Message::ControlListenReject(nova_proto::ControlListenReject { reason: nova_proto::ControlListenRejectReason::Busy })));
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn terminal_pending_attention_is_spoken_without_details() {
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    node.send(&Envelope::new("ask", "node", None, Message::AttentionEvent(
        nova_proto::AttentionEvent { question: None,
            session: "question".into(), kind: nova_proto::AttentionKind::NeedsYou,
            title: "private title".into(), cwd: "/tmp".into(), since: 1,
            detail: Some("private detail".into()), question_id: Some("q".into()),
            options: Some(vec!["yes".into()]), update_only: false,
        },
    ))).await.unwrap();
    let start = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Event::Message(e) = terminal.next().await.unwrap() {
                if let Message::ControlSpeakStart(start) = e.message { break start; }
            }
        }
    }).await.expect("pending notice");
    assert_eq!(start.turn_id, 0);
    assert_eq!(start.text, "Tienes una notificación pendiente en el móvil para revisar.");
    fake.abort();
    server.shutdown().await;
}

async fn terminal_question(node: &mut nova_link::Session, session: &str) {
    node.send(&Envelope::new(session, "node", None, Message::AttentionEvent(
        nova_proto::AttentionEvent { question: None,
            session: session.into(), kind: nova_proto::AttentionKind::NeedsYou,
            title: "private".into(), cwd: "/tmp".into(), since: 1,
            detail: Some("private".into()), question_id: Some(session.into()),
            options: Some(vec!["yes".into()]), update_only: false,
        },
    ))).await.unwrap();
}

async fn terminal_quiet(client: &mut nova_link::Session, on: bool) {
    let request = nova_proto::ControlQuietSetManual {
        targets: vec![nova_proto::QuietTarget::All], on,
    };
    client.send(&Envelope::new("quiet-change", "control", None,
        Message::ControlQuietSetManual(request))).await.unwrap();
    loop {
        if let Event::Message(reply) = client.next().await.unwrap() {
            if reply.r#ref.as_deref() == Some("quiet-change") {
                assert!(matches!(reply.message, Message::ControlQuietResult(ref r) if r.ok));
                break;
            }
        }
    }
}

async fn terminal_next_speech(client: &mut nova_link::Session) -> nova_proto::ControlSpeakStart {
    loop {
        if let Event::Message(event) = client.next().await.unwrap() {
            if let Message::ControlSpeakStart(start) = event.message { return start; }
        }
    }
}

async fn terminal_gated_tts() -> (
    u16,
    tokio::sync::mpsc::UnboundedReceiver<()>,
    Arc<tokio::sync::Semaphore>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (observed, requests) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let gate = release.clone();
    let fake = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let observed = observed.clone();
            let gate = gate.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                let Ok(Some(line)) = lines.next_line().await else { return };
                let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                if event["type"] != "synthesize" { return; }
                let _ = observed.send(());
                gate.acquire().await.unwrap().forget();
                let _ = write.write_all(concat!(
                    "{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n",
                    "{\"type\":\"audio-chunk\",\"payload_length\":640}\n",
                ).as_bytes()).await;
                let _ = write.write_all(&[0; 640]).await;
                let _ = write.write_all(b"{\"type\":\"audio-stop\"}\n").await;
            });
        }
    });
    (port, requests, release, fake)
}

#[tokio::test]
async fn terminal_quiet_during_synthesis_defers_notice() {
    let (port, mut requests, release, fake) = terminal_gated_tts().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node",
        nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    terminal_question(&mut node, "one").await;
    tokio::time::timeout(Duration::from_secs(8), requests.recv()).await.unwrap().unwrap();
    terminal_quiet(&mut terminal, true).await;
    release.add_permits(1);
    assert!(tokio::time::timeout(Duration::from_secs(2), terminal_next_speech(&mut terminal))
        .await.is_err(), "notice started during quiet");
    terminal_quiet(&mut terminal, false).await;
    release.add_permits(1);
    let speech = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(speech.text, "Tienes una notificación pendiente en el móvil para revisar.");
    assert!(tokio::time::timeout(Duration::from_secs(2), terminal_next_speech(&mut terminal))
        .await.is_err());
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_resolved_during_synthesis_is_silent() {
    let (port, mut requests, release, fake) = terminal_gated_tts().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node",
        nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    terminal_question(&mut node, "one").await;
    tokio::time::timeout(Duration::from_secs(8), requests.recv()).await.unwrap().unwrap();
    node.send(&Envelope::new("clear", "node", None, Message::AttentionEvent(
        nova_proto::AttentionEvent { question: None,
            session: "one".into(), kind: nova_proto::AttentionKind::Cleared,
            title: "".into(), cwd: "/tmp".into(), since: 2, detail: None,
            question_id: None, options: None, update_only: false,
        },
    ))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !store.list_attention(true).unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    release.add_permits(1);
    assert!(tokio::time::timeout(Duration::from_secs(2), terminal_next_speech(&mut terminal))
        .await.is_err());
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_voice_disabled_during_synthesis_retries_without_delay() {
    let (port, mut requests, release, fake) = terminal_gated_tts().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node",
        nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    terminal_question(&mut node, "one").await;
    tokio::time::timeout(Duration::from_secs(8), requests.recv()).await.unwrap().unwrap();
    voice_set(&mut terminal, false).await;
    voice_set(&mut terminal, true).await;
    tokio::time::timeout(Duration::from_secs(3), requests.recv()).await.unwrap().unwrap();
    release.add_permits(2);
    let speech = tokio::time::timeout(Duration::from_secs(3), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(speech.text, "Tienes una notificación pendiente en el móvil para revisar.");
    assert!(tokio::time::timeout(Duration::from_secs(2), terminal_next_speech(&mut terminal))
        .await.is_err());
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_new_event_does_not_shorten_retry() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (attempts, mut received) = tokio::sync::mpsc::unbounded_channel();
    let fake = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let attempts = attempts.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stream).lines();
                let Ok(Some(line)) = lines.next_line().await else { return };
                let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                if event["type"] == "synthesize" {
                    let _ = attempts.send(tokio::time::Instant::now());
                }
            });
        }
    });
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node",
        nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    terminal_question(&mut node, "one").await;
    let first = tokio::time::timeout(Duration::from_secs(8), received.recv())
        .await.unwrap().unwrap();
    terminal_question(&mut node, "two").await;
    let second = tokio::time::timeout(Duration::from_secs(8), received.recv())
        .await.unwrap().unwrap();
    assert!(second.duration_since(first) >= Duration::from_secs(5));
    assert!(tokio::time::timeout(Duration::from_millis(100), terminal_next_speech(&mut terminal))
        .await.is_err());
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_quiet_holds_and_groups_pending_questions() {
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    terminal_quiet(&mut terminal, true).await;
    terminal_question(&mut node, "one").await;
    terminal_question(&mut node, "two").await;
    assert!(tokio::time::timeout(Duration::from_secs(4), terminal_next_speech(&mut terminal))
        .await.is_err());
    terminal_quiet(&mut terminal, false).await;
    let speech = tokio::time::timeout(Duration::from_secs(5), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(speech.turn_id, 0);
    assert_eq!(speech.text, "Tienes 2 notificaciones pendientes en el móvil para revisar.");
    assert!(tokio::time::timeout(Duration::from_secs(2), terminal_next_speech(&mut terminal))
        .await.is_err());
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_each_board_receives_notice_but_desktop_does_not() {
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut first) = chat_fixture_terminal(port).await;
    let mut second = named_control_connect(&tmp, &store, &server, "second",
        nova_proto::PROTOCOL_MINOR, true, "esp32").await;
    let mut desktop = named_control_connect(&tmp, &store, &server, "pc",
        nova_proto::PROTOCOL_MINOR, true, "linux").await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut first, true).await;
    for (client, id) in [(&mut second, "second"), (&mut desktop, "pc")] {
        client.send(&Envelope::new("voice-set", id, None,
            Message::ControlVoiceSet(nova_proto::ControlVoiceSet { speak: true }))).await.unwrap();
    }
    terminal_question(&mut node, "one").await;
    for client in [&mut first, &mut second] {
        let speech = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(client))
            .await.unwrap();
        assert_eq!(speech.turn_id, 0);
        assert_eq!(speech.text, "Tienes una notificación pendiente en el móvil para revisar.");
    }
    assert!(tokio::time::timeout(Duration::from_secs(2), terminal_next_speech(&mut desktop))
        .await.is_err());
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_resolved_before_delay_is_not_spoken() {
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    terminal_question(&mut node, "quick").await;
    node.send(&Envelope::new("clear", "node", None, Message::AttentionEvent(
        nova_proto::AttentionEvent { question: None,
            session: "quick".into(), kind: nova_proto::AttentionKind::Cleared,
            title: "".into(), cwd: "/tmp".into(), since: 2, detail: None,
            question_id: None, options: None, update_only: false,
        },
    ))).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(5), terminal_next_speech(&mut terminal))
        .await.is_err());
    assert!(store.list_attention(true).unwrap().is_empty());
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_notice_during_own_pending_turn() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    let (brain, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(read, write));
    let (read, _write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read).lines();
    voice_set(&mut terminal, true).await;
    send_turn(&mut terminal, "wait for approval", None).await;
    assert!(lines.next_line().await.unwrap().is_some());
    terminal_question(&mut node, "one").await;
    let speech = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(speech.turn_id, 0);
    assert_eq!(speech.text, "Tienes una notificación pendiente en el móvil para revisar.");
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_reused_row_announces_new_question() {
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    terminal_question(&mut node, "one").await;
    let first = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(first.turn_id, 0);
    let id = store.list_attention(true).unwrap()[0].id;
    node.send(&Envelope::new("again", "node", None, Message::AttentionEvent(
        nova_proto::AttentionEvent { question: None,
            session: "one".into(), kind: nova_proto::AttentionKind::NeedsYou,
            title: "private".into(), cwd: "/tmp".into(), since: 2,
            detail: Some("private".into()), question_id: Some("second".into()),
            options: Some(vec!["yes".into()]), update_only: false,
        },
    ))).await.unwrap();
    let second = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(second.text, first.text);
    assert_eq!(store.list_attention(true).unwrap()[0].id, id);
    fake.abort();
    server.shutdown().await;
}

async fn reconnect_notice_terminal(
    tmp: &tempfile::TempDir, store: &Store, server: &serve::ServeHandle,
) -> nova_link::Session {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "control", nova_pki::Role::Control, now)
        .unwrap();
    store.insert_certificate(&Certificate {
        serial: cert.serial.clone(), node_id: "control".into(), role: Role::Control,
        fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now),
        not_before: cert.not_before, not_after: cert.not_after, revoked_at: None,
        revoke_reason: None,
    }).unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls),
        nova_link::Config::new("control"));
    let hello = Hello {
        node_id: "control".into(), client_version: "1".into(), protocol_version: 1,
        os: "esp32".into(), child_nodes: vec![], protocol_minor: nova_proto::PROTOCOL_MINOR,
        app: Some("control".into()), capabilities: Some(Capabilities {
            audio_out: Some(nova_proto::AudioOut {
                codecs: vec!["pcm16".into()], sample_rates: vec![16000], channels: 1,
            }), ..Default::default()
        }),
    };
    dial.connect(&hello, Some(1)).await.unwrap().0
}

#[tokio::test]
async fn terminal_notice_reconnect_and_restart_preserve_started_only() {
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    let _stream = accept_listen(&mut terminal, "listen-before-notice").await;
    terminal_question(&mut node, "one").await;
    assert!(tokio::time::timeout(Duration::from_secs(4), terminal_next_speech(&mut terminal))
        .await.is_err());
    assert_eq!(store.get_setting("terminal.notices.control").unwrap().as_deref(), Some("[]"));
    drop(terminal);
    let mut terminal = reconnect_notice_terminal(&tmp, &store, &server).await;
    voice_set(&mut terminal, true).await;
    let speech = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(speech.text, "Tienes una notificación pendiente en el móvil para revisar.");
    drop(terminal);
    let mut terminal = reconnect_notice_terminal(&tmp, &store, &server).await;
    voice_set(&mut terminal, true).await;
    assert!(tokio::time::timeout(Duration::from_secs(4), terminal_next_speech(&mut terminal))
        .await.is_err());
    drop(terminal);
    server.shutdown().await;
    let server = serve::start(Config { state_dir: tmp.path().join("state"),
        listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut terminal = reconnect_notice_terminal(&tmp, &store, &server).await;
    voice_set(&mut terminal, true).await;
    assert!(tokio::time::timeout(Duration::from_secs(4), terminal_next_speech(&mut terminal))
        .await.is_err());
    let mut node = add_attention_test_node(&tmp, &store, &server, "node-new",
        nova_proto::PROTOCOL_MINOR).await;
    node.send(&Envelope::new("second", "node-new", None, Message::AttentionEvent(
        nova_proto::AttentionEvent { question: None,
            session: "second".into(), kind: nova_proto::AttentionKind::NeedsYou,
            title: "private".into(), cwd: "/tmp".into(), since: 2,
            detail: None, question_id: Some("q2".into()), options: None, update_only: false,
        },
    ))).await.unwrap();
    let speech = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(speech.text, "Tienes una notificación pendiente en el móvil para revisar.");
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_shutdown_after_speech_started_does_not_repeat() {
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node",
        nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    terminal_question(&mut node, "one").await;
    tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    server.shutdown().await;
    let server = serve::start(Config { state_dir: tmp.path().join("state"),
        listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut terminal = reconnect_notice_terminal(&tmp, &store, &server).await;
    voice_set(&mut terminal, true).await;
    assert!(tokio::time::timeout(Duration::from_secs(5), terminal_next_speech(&mut terminal))
        .await.is_err());
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_quiet_old_pending_survives_reconnect_and_restart() {
    for restart in [false, true] {
        let (port, _, fake) = notification_speech_fixture().await;
        let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
        let mut node = add_attention_test_node(&tmp, &store, &server, "node",
            nova_proto::PROTOCOL_MINOR).await;
        terminal_quiet(&mut terminal, true).await;
        voice_set(&mut terminal, true).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if store.get_setting("terminal.notices.control").unwrap().is_some() { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(store.get_setting("terminal.notices.control").unwrap().as_deref(), Some("[]"));
        terminal_question(&mut node, "held").await;
        let mut item = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(item) = store.list_attention(true).unwrap().into_iter().next() {
                    break item;
                }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        item.updated_at = chrono::Utc::now().timestamp() - 601;
        store.upsert_attention(&item).unwrap();
        drop(terminal);
        let server = if restart {
            server.shutdown().await;
            serve::start(Config { state_dir: tmp.path().join("state"),
                listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap()
        } else {
            server
        };
        let mut terminal = reconnect_notice_terminal(&tmp, &store, &server).await;
        voice_set(&mut terminal, true).await;
        terminal_quiet(&mut terminal, false).await;
        let speech = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
            .await.unwrap();
        assert_eq!(speech.turn_id, 0);
        assert_eq!(speech.text, "Tienes una notificación pendiente en el móvil para revisar.");
        assert!(tokio::time::timeout(Duration::from_secs(2), terminal_next_speech(&mut terminal))
            .await.is_err());
        fake.abort();
        server.shutdown().await;
    }
}

#[tokio::test]
async fn terminal_notice_during_real_desktop_approval() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use serde_json::{json, Value};
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR, true).await;
    let mut approver = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control-b", "1").unwrap();
    store.set_setting("approvals.device.control", "0").unwrap();
    let (brain, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(read, write));
    let (read, mut write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read).lines();
    voice_set(&mut terminal, true).await;
    send_turn(&mut terminal, "desktop-origin", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let open = tokio::spawn(async move {
        let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        stream.write_all(format!("{}\n", json!({"id":1,"op":"desktop","action":"open",
            "node":"node"})).as_bytes()).await.unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).await.unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    });
    let request_id = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Event::Message(event) = approver.next().await.unwrap() {
                if let Message::ControlDesktopRequest(request) = event.message {
                    break request.request_id;
                }
            }
        }
    }).await.unwrap();
    let notice = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(notice.turn_id, 0);
    assert_eq!(notice.text, "Tienes una notificación pendiente en el móvil para revisar.");
    assert!(!open.is_finished());
    approver.send(&Envelope::new("answer", "control-b", None,
        Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer {
            request_id, accept: true,
        }))).await.unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(event) = node.next().await.unwrap() {
                if matches!(event.message, Message::DesktopOpen(_)) { break event; }
            }
        }
    }).await.unwrap();
    let Message::DesktopOpen(request) = event.message else { unreachable!() };
    node.send(&Envelope::new("open-ok", "node", Some(event.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: request.session, ok: true,
        }))).await.unwrap();
    assert_eq!(open.await.unwrap()["ok"], true);
    write.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],
        "success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
    let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    write.write_all(format!("{}\n", json!({"type":"response","id":last["id"],
        "success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(event) = terminal.next().await.unwrap() {
                if let Message::ControlTextReply(reply) = event.message {
                    if reply.kind == nova_proto::ControlTextReplyKind::Final {
                        assert_eq!(reply.text.as_deref(), Some("done"));
                        break;
                    }
                }
            }
        }
    }).await.unwrap();
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_quiet_pending_notice_does_not_block_scheduled_reminder() {
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    let stream = accept_listen(&mut terminal, "listen").await;
    terminal_question(&mut node, "one").await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    terminal_quiet(&mut terminal, true).await;
    terminal.send(&Envelope::new("cancel", "control", None,
        Message::ControlListenCancel(nova_proto::ControlListenCancel { stream_id: stream })))
        .await.unwrap();
    let brain = spoken_test_brain(&server);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    store.create_scheduled_task(&nova_core::storage::ScheduledTask {
        id: "reminder".into(), name: "reminder".into(), instruction: "recordar".into(),
        cron: "0 7 * * *".into(), enabled: true, deliver_ntfy: false,
        deliver_voice_device: Some("control".into()), voice_targets: vec![], deliver_conversation: false,
        created_at: now, updated_at: now, last_run_at: None, next_run_at: None,
    }).unwrap();
    terminal.send(&Envelope::new("run-reminder", "control", None,
        Message::ControlScheduleRunNow(nova_proto::ControlScheduleId {
            id: "reminder".into(),
        }))).await.unwrap();
    let reminder = tokio::time::timeout(Duration::from_secs(10), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(reminder.text, "hola");
    assert_eq!(reminder.turn_id, 0);
    terminal_quiet(&mut terminal, false).await;
    let notice = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(notice.text, "Tienes una notificación pendiente en el móvil para revisar.");
    assert!(tokio::time::timeout(Duration::from_secs(2), terminal_next_speech(&mut terminal))
        .await.is_err());
    brain.abort();
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_stalled_notice_yields_to_scheduled_reminder() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (observed, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let fake = tokio::spawn(async move {
        let mut first = true;
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let stalled = first;
            first = false;
            let observed = observed.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                if lines.next_line().await.unwrap().is_none() { return; }
                let _ = observed.send(());
                if stalled { std::future::pending::<()>().await; }
                let _ = write.write_all(b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n{\"type\":\"audio-chunk\",\"payload_length\":640}\n").await;
                let _ = write.write_all(&[0; 640]).await;
                let _ = write.write_all(b"{\"type\":\"audio-stop\"}\n").await;
            });
        }
    });
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    let brain = spoken_test_brain(&server);
    voice_set(&mut terminal, true).await;
    terminal_question(&mut node, "one").await;
    tokio::time::timeout(Duration::from_secs(8), requests.recv()).await.unwrap().unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    store.create_scheduled_task(&nova_core::storage::ScheduledTask {
        id: "reminder".into(), name: "reminder".into(), instruction: "recordar".into(),
        cron: "0 7 * * *".into(), enabled: true, deliver_ntfy: false,
        deliver_voice_device: Some("control".into()), voice_targets: vec![], deliver_conversation: false,
        created_at: now, updated_at: now, last_run_at: None, next_run_at: None,
    }).unwrap();
    terminal.send(&Envelope::new("run-reminder", "control", None,
        Message::ControlScheduleRunNow(nova_proto::ControlScheduleId {
            id: "reminder".into(),
        }))).await.unwrap();
    let reminder = tokio::time::timeout(Duration::from_secs(5), terminal_next_speech(&mut terminal))
        .await.expect("stalled notice blocked reminder");
    assert_eq!(reminder.text, "hola");
    let notice = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(notice.text, "Tienes una notificación pendiente en el móvil para revisar.");
    brain.abort();
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_voice_notice_waits_for_listening_to_end() {
    let (port, _, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    let stream = accept_listen(&mut terminal, "listen").await;
    terminal_question(&mut node, "one").await;
    assert!(tokio::time::timeout(Duration::from_secs(4), terminal_next_speech(&mut terminal))
        .await.is_err());
    terminal.send(&Envelope::new("cancel", "control", None,
        Message::ControlListenCancel(nova_proto::ControlListenCancel { stream_id: stream })))
        .await.unwrap();
    let notice = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(notice.turn_id, 0);
    assert_eq!(notice.text, "Tienes una notificación pendiente en el móvil para revisar.");
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_voice_notice_waits_for_reply_speech() {
    let (port, fake) = fake_tts().await;
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    terminal_question(&mut node, "one").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let brain = spoken_test_brain(&server);
    send_turn(&mut terminal, "hello", None).await;
    let reply = tokio::time::timeout(Duration::from_secs(5), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(reply.turn_id, 1);
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Event::Message(event) = terminal.next().await.unwrap() {
                match event.message {
                    Message::ControlSpeakStart(s) => panic!("speech overlapped: {s:?}"),
                    Message::ControlSpeakEnd(end) if end.stream_id == reply.stream_id => break,
                    _ => {},
                }
            }
        }
    }).await.unwrap();
    let notice = tokio::time::timeout(Duration::from_secs(8), terminal_next_speech(&mut terminal))
        .await.unwrap();
    assert_eq!(notice.turn_id, 0);
    assert_eq!(notice.text, "Tienes una notificación pendiente en el móvil para revisar.");
    brain.abort();
    fake.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_notice_retries_failed_synthesis_with_backoff() {
    const CHILD: &str = "NOVA_TEST_TERMINAL_NOTICE_BACKOFF";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "terminal_notice_retries_failed_synthesis_with_backoff", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        for delay in [5, 15, 60] {
            assert!(stderr.contains(&format!("terminal notice control: 1 pending, retry in {delay}s")));
        }
        assert!(!stderr.contains("private"));
        return;
    }
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let healthy = Arc::new(AtomicBool::new(false));
    let ready = healthy.clone();
    let (attempts, mut received) = tokio::sync::mpsc::unbounded_channel();
    let fake = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let attempts = attempts.clone();
            let ready = ready.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                let Ok(Some(line)) = lines.next_line().await else { return };
                let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                if event["type"] != "synthesize" { return; }
                let _ = attempts.send(tokio::time::Instant::now());
                if !ready.load(Ordering::SeqCst) { return; }
                let _ = write.write_all(b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n{\"type\":\"audio-chunk\",\"payload_length\":640}\n").await;
                let _ = write.write_all(&[0; 640]).await;
                let _ = write.write_all(b"{\"type\":\"audio-stop\"}\n").await;
            });
        }
    });
    let (tmp, store, server, mut terminal) = chat_fixture_terminal(port).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut terminal, true).await;
    terminal_question(&mut node, "one").await;
    loop {
        if let Event::Message(event) = terminal.next().await.unwrap() {
            if matches!(event.message, Message::ControlAttentionChanged(_)) { break; }
        }
    }
    let brain = spoken_test_brain(&server);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    store.create_scheduled_task(&nova_core::storage::ScheduledTask {
        id: "backoff-reminder".into(), name: "reminder".into(), instruction: "recordar".into(),
        cron: "0 7 * * *".into(), enabled: true, deliver_ntfy: false,
        deliver_voice_device: Some("control".into()), voice_targets: vec![], deliver_conversation: false,
        created_at: now, updated_at: now, last_run_at: None, next_run_at: None,
    }).unwrap();
    let (commands, mut command_rx) = tokio::sync::mpsc::unbounded_channel::<Envelope>();
    let (speech_tx, mut speech_rx) = tokio::sync::mpsc::unbounded_channel();
    let terminal_reader = tokio::spawn(async move {
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    if terminal.send_heartbeat(0).await.is_err() { break; }
                }
                Some(command) = command_rx.recv() => {
                    if terminal.send(&command).await.is_err() { break; }
                }
                event = terminal.next() => match event {
                    Ok(Event::Message(event)) => {
                        if let Message::ControlSpeakStart(speech) = event.message {
                            let _ = speech_tx.send(speech);
                        }
                    }
                    Ok(Event::Offline) | Err(_) => break,
                    _ => {},
                }
            }
        }
    });
    let node_reader = tokio::spawn(async move {
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        loop {
            tokio::select! {
                _ = heartbeat.tick() => if node.send_heartbeat(0).await.is_err() { break },
                event = node.next() => if matches!(event, Ok(Event::Offline) | Err(_)) { break },
            }
        }
    });
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    let first = tokio::time::timeout(Duration::from_secs(3), received.recv())
        .await.unwrap().unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(1), speech_rx.recv())
        .await.is_err(), "failed synthesis must not start speech");
    for _ in 0..24 {
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    let mut times = vec![first];
    while let Ok(at) = received.try_recv() { times.push(at); }
    assert_eq!(times.len(), 3, "attempts in the first 30 seconds: {times:?}");
    assert!(times[1] >= times[0] + Duration::from_secs(5));
    assert!(times[2] >= times[1] + Duration::from_secs(15));
    healthy.store(true, Ordering::SeqCst);
    commands.send(Envelope::new("run-backoff-reminder", "control", None,
        Message::ControlScheduleRunNow(nova_proto::ControlScheduleId {
            id: "backoff-reminder".into(),
        }))).unwrap();
    let reminder = tokio::time::timeout(Duration::from_secs(10), speech_rx.recv())
        .await.unwrap().unwrap();
    assert_eq!(reminder.text, "hola");
    assert_eq!(reminder.turn_id, 0);
    for on in [true, false] {
        commands.send(Envelope::new(format!("quiet-{on}"), "control", None,
            Message::ControlQuietSetManual(nova_proto::ControlQuietSetManual {
                targets: vec![nova_proto::QuietTarget::All], on,
            }))).unwrap();
    }
    let before = times[2] + Duration::from_secs(59);
    while tokio::time::Instant::now() < before {
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    assert!(speech_rx.try_recv().is_err(), "quiet changes shortened retry backoff");
    for _ in 0..3 {
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    let speech = tokio::time::timeout(Duration::from_secs(10), speech_rx.recv())
        .await.unwrap().unwrap();
    assert_eq!(speech.turn_id, 0);
    assert_eq!(speech.text, "Tienes una notificación pendiente en el móvil para revisar.");
    let mut later = Vec::new();
    while let Ok(at) = received.try_recv() { later.push(at); }
    assert!(later.last().is_some_and(|at| *at >= times[2] + Duration::from_secs(60)));
    assert!(tokio::time::timeout(Duration::from_secs(10), speech_rx.recv())
        .await.is_err());
    terminal_reader.abort();
    node_reader.abort();
    brain.abort();
    fake.abort();
    server.shutdown().await;
}

async fn notification_speech_fixture() -> (u16, Arc<std::sync::Mutex<String>>, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let text = Arc::new(std::sync::Mutex::new(String::new()));
    let current = text.clone();
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let current = current.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut reader = BufReader::new(read);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 { return; }
                    let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                    let mut payload = vec![0; event["payload_length"].as_u64().unwrap_or(0) as usize];
                    if reader.read_exact(&mut payload).await.is_err() { return; }
                    if event["type"] == "audio-stop" {
                        let text = current.lock().unwrap().clone();
                        let data = serde_json::to_vec(&serde_json::json!({"text":text})).unwrap();
                        let _ = write.write_all(format!("{{\"type\":\"transcript\",\"data_length\":{}}}\n", data.len()).as_bytes()).await;
                        let _ = write.write_all(&data).await;
                        return;
                    }
                    if event["type"] == "synthesize" {
                        let _ = write.write_all(b"{\"type\":\"audio-start\",\"data\":{\"rate\":16000,\"width\":2,\"channels\":1}}\n{\"type\":\"audio-chunk\",\"payload_length\":64000}\n").await;
                        let _ = write.write_all(&vec![0; 64000]).await;
                        let _ = write.write_all(b"{\"type\":\"audio-stop\"}\n").await;
                        return;
                    }
                }
            });
        }
    });
    (port, text, task)
}

fn notification_buffers() -> &'static std::sync::Mutex<std::collections::HashMap<usize, std::collections::VecDeque<String>>> {
    static BUFFERS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<usize, std::collections::VecDeque<String>>>> = std::sync::OnceLock::new();
    BUFFERS.get_or_init(Default::default)
}
fn notification_buffer_speech(buffer: &mut std::collections::VecDeque<String>, text: String) { buffer.push_back(text); }

#[test]
fn notification_say_buffers_speech_in_order() {
    let mut buffer = std::collections::VecDeque::new();
    notification_buffer_speech(&mut buffer, "first".into());
    notification_buffer_speech(&mut buffer, "second".into());
    assert_eq!(buffer.pop_front().as_deref(), Some("first"));
    assert_eq!(buffer.pop_front().as_deref(), Some("second"));
}

async fn notification_say(client: &mut nova_link::Session, current: &std::sync::Mutex<String>, text: &str, id: &str) {
    *current.lock().unwrap() = text.into();
    listen_start(client, id).await;
    let stream = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(reply) = client.next().await.unwrap() {
                match reply.message {
                    Message::ControlListenAccept(accept) if reply.r#ref.as_deref() == Some(id) => break accept.stream_id,
                    Message::ControlTranscript(ref transcript) if transcript.final_ && transcript.text.is_empty() => {},
                    Message::ControlTranscript(_) | Message::ControlTurnEvent(_) | Message::ControlTextReply(_) => panic!("notification entered conversation: {:?}", reply.message),
                    Message::ControlListenReject(reason) => panic!("listen rejected: {reason:?}"),
                    Message::ControlSpeakStart(speech) => {
                        let key = client as *const nova_link::Session as usize;
                        notification_buffer_speech(notification_buffers().lock().unwrap().entry(key).or_default(), speech.text);
                    },
                    _ => {}
                }
            }
        }
    }).await.unwrap();
    voice_frame(client, stream, 0, true, 640).await;
}

async fn notification_spoken(client: &mut nova_link::Session) -> String {
    let key = client as *const nova_link::Session as usize;
    if let Some(text) = notification_buffers().lock().unwrap().get_mut(&key).and_then(|queue| queue.pop_front()) { return text; }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(e) = client.next().await.unwrap() {
                match e.message {
                    Message::ControlTranscript(ref transcript) if transcript.final_ && transcript.text.is_empty() => {},
                    Message::ControlTranscript(_) | Message::ControlTurnEvent(_) | Message::ControlTextReply(_) => panic!("notification entered conversation: {:?}", e.message),
                    Message::ControlSpeakStart(s) => return s.text,
                    _ => {}
                }
            }
        }
    }).await.expect("notification speech")
}

#[tokio::test]
async fn notification_voice_cannot_answer_secret_proposal() {
    let (port,text,fake)=notification_speech_fixture().await;
    let (tmp,store,server,mut client)=chat_fixture_esp(port,nova_proto::PROTOCOL_MINOR).await;
    let _trusted = trusted_brain_turn(&server, &tmp.path().join("state")).await;
    let dir=tmp.path().join("state"); let vault=nova_core::secret_store::SecretStore::new(&store,&dir); vault.create("TOKEN","private-value",vec![],"test",1).unwrap();
    let proposal=desktop_call(&dir.join("brain/ipc/operator.sock"),serde_json::json!({"id":1,"op":"secret.propose","kind":"destination","secret":"TOKEN","destination":"https://example.com","purpose":"Acceso"})).await;
    let id=proposal["attention_id"].as_i64().unwrap();
    voice_set(&mut client,true).await; notification_say(&mut client,&text,"dime las notificaciones","entry").await; let _=notification_spoken(&mut client).await;
    for (phrase,reference) in [("permitir","voice-permit"),("uno","voice-one")] {
        notification_say(&mut client,&text,phrase,reference).await;
        let spoken=notification_spoken(&mut client).await; assert!(spoken.contains("Las propuestas de secretos se aprueban en la pantalla de Control"),"{spoken}");
        assert!(store.get_attention(id).unwrap().resolved_at.is_none()); assert!(vault.get("TOKEN").unwrap().destinations.is_empty());
    }
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn approvals_voice_refuses_terminal_answer_and_keeps_item_pending() {
    let (port, text, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut client) = chat_fixture_esp(port, nova_proto::PROTOCOL_MINOR).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    store.set_setting("approvals.device.control", "0").unwrap();
    node.send(&Envelope::new("ask", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"question".into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since:1, detail:Some("question".into()), question_id:Some("q".into()), options:Some(vec!["yes".into(), "no".into()]), update_only:false }))).await.unwrap();
    let _ = client.next().await.unwrap();
    let id = store.list_attention(true).unwrap()[0].id;
    voice_set(&mut client, true).await;
    notification_say(&mut client, &text, "dime las notificaciones", "entry").await;
    let _ = notification_spoken(&mut client).await;
    notification_say(&mut client, &text, "yes", "answer").await;
    assert_eq!(notification_spoken(&mut client).await, "Apruébalo en el móvil o en el PC");
    assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    assert!(tokio::time::timeout(Duration::from_millis(150), node.next()).await.is_err());
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn notification_voice_control_confirm_and_failure() {
    let (port, text, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut client) = chat_fixture_esp(port, nova_proto::PROTOCOL_MINOR).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    for (session, question, since) in [("first", "q1", 1), ("second", "q2", 2)] {
        node.send(&Envelope::new(format!("ask-{session}"), "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:session.into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since, detail:Some(format!("question {question}")), question_id:Some(question.into()), options:Some(vec!["yes".into(), "no".into()]), update_only:false }))).await.unwrap();
        let _ = client.next().await.unwrap();
    }
    voice_set(&mut client, true).await;
    notification_say(&mut client, &text, "dime las notificaciones", "entry").await;
    let spoken = notification_spoken(&mut client).await;
    let items = store.list_attention(true).unwrap();
    assert!(spoken.contains(&items[0].session));
    notification_say(&mut client, &text, "la dos", "first-answer").await;
    let Event::Message(read) = node.next().await.unwrap() else { panic!("read") };
    let Message::SessionRead(r) = &read.message else { panic!("read") };
    let question = items.iter().find(|i| i.session == r.session).unwrap().question_id.clone().unwrap();
    node.send(&Envelope::new("read", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![serde_json::json!({"id":question})] }))).await.unwrap();
    let Event::Message(answer) = node.next().await.unwrap() else { panic!("answer") };
    assert_eq!(serde_json::to_value(&answer.message).unwrap()["payload"]["value"], "no");
    node.send(&Envelope::new("verified", "node", Some(answer.id), Message::SessionAnswerVerifiedResult(nova_proto::SessionAnswerResult { ok:true }))).await.unwrap();
    assert!(notification_spoken(&mut client).await.contains("respondida"));
    assert_eq!(store.list_attention(true).unwrap().len(), 1);
    notification_say(&mut client, &text, "yes", "second-answer").await;
    let Event::Message(read) = node.next().await.unwrap() else { panic!("read") };
    let question = store.list_attention(true).unwrap()[0].question_id.clone().unwrap();
    node.send(&Envelope::new("read2", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![serde_json::json!({"id":question})] }))).await.unwrap();
    let Event::Message(answer) = node.next().await.unwrap() else { panic!("answer") };
    node.send(&Envelope::new("rejected", "node", Some(answer.id), Message::SessionAnswerVerifiedResult(nova_proto::SessionAnswerResult { ok:false }))).await.unwrap();
    assert!(notification_spoken(&mut client).await.to_lowercase().contains("no se pudo"));
    assert_eq!(store.list_attention(true).unwrap().len(), 1);
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn notification_voice_vale_dismisses_and_broadcasts() {
    let (port, text, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut client) = chat_fixture_esp(port, nova_proto::PROTOCOL_MINOR).await;
    let mut observer = second_control(&tmp, &store, &server).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    node.send(&Envelope::new("finished", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"done".into(), kind:nova_proto::AttentionKind::Finished, title:"task".into(), cwd:"/tmp".into(), since:1, detail:Some("task terminó".into()), question_id:None, options:None, update_only:false }))).await.unwrap();
    let _ = client.next().await.unwrap();
    let _ = observer.next().await.unwrap();
    let id = store.list_attention(true).unwrap()[0].id;
    voice_set(&mut client, true).await;
    notification_say(&mut client, &text, "dime las notificaciones", "entry").await;
    assert!(notification_spoken(&mut client).await.contains("task terminó"));
    notification_say(&mut client, &text, "vale", "seen").await;
    let changed = tokio::time::timeout(Duration::from_secs(5), async { loop { if let Event::Message(e) = observer.next().await.unwrap() { if let Message::ControlAttentionChanged(c) = e.message { break c; } } } }).await.unwrap();
    assert_eq!(changed.resolved_ids, vec![id]);
    assert_eq!(changed.counts.attention, 0);
    assert_eq!(store.get_attention(id).unwrap().resolution.as_deref(), Some("dismissed"));
    assert!(notification_spoken(&mut client).await.contains("vista"));
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn notification_voice_skip_exit_preserves_pending() {
    let (port, text, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut client) = chat_fixture_esp(port, nova_proto::PROTOCOL_MINOR).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    for (session, since) in [("first", 1), ("second", 2)] {
        node.send(&Envelope::new(format!("ask-{session}"), "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:session.into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since, detail:Some(format!("question {session}")), question_id:Some("q".into()), options:None, update_only:false }))).await.unwrap();
        let _ = client.next().await.unwrap();
    }
    let items = store.list_attention(true).unwrap();
    voice_set(&mut client, true).await;
    notification_say(&mut client, &text, "read my notifications", "entry").await;
    assert!(notification_spoken(&mut client).await.contains(&items[0].session));
    notification_say(&mut client, &text, "next", "skip").await;
    assert!(notification_spoken(&mut client).await.contains(&items[1].session));
    notification_say(&mut client, &text, "exit", "exit").await;
    assert!(notification_spoken(&mut client).await.contains("Leaving"));
    assert_eq!(store.list_attention(true).unwrap().len(), 2);
    assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err());
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn notification_voice_withdrawn_interrupts_reading() {
    notification_voice_withdrawn_fixture(false).await;
}

#[tokio::test]
async fn full_priority_withdrawal_delivers_end_and_next_speech_without_wakeup() {
    notification_voice_withdrawn_fixture(true).await;
}

async fn notification_voice_withdrawn_fixture(fill: bool) {
    let (port, text, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut client) = chat_fixture_esp(port, nova_proto::PROTOCOL_MINOR).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    for (session, since) in [("first", 1), ("second", 2)] {
        node.send(&Envelope::new(format!("ask-{session}"), "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:session.into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since, detail:Some(format!("question {session}")), question_id:Some("q".into()), options:None, update_only:false }))).await.unwrap();
        let _ = client.next().await.unwrap();
    }
    let items = store.list_attention(true).unwrap();
    voice_set(&mut client, true).await;
    notification_say(&mut client, &text, "dime las notificaciones", "entry").await;
    assert!(notification_spoken(&mut client).await.contains(&items[0].session));
    let pending = fill.then(|| server.fill_priority_on_withdrawal_for_test("control"));
    node.send(&Envelope::new("clear", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:items[0].session.clone(), kind:nova_proto::AttentionKind::Cleared, title:"".into(), cwd:"/tmp".into(), since:3, detail:None, question_id:None, options:None, update_only:false }))).await.unwrap();
    let mut interrupted = false;
    let next = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Event::Message(e) = client.next().await.unwrap() {
                match e.message {
                    Message::ControlSpeakEnd(end) if end.reason.as_deref() == Some("superseded") => interrupted = true,
                    Message::ControlSpeakStart(s) => break s.text,
                    Message::ControlTranscript(ref transcript) if transcript.final_ && transcript.text.is_empty() => {},
                    Message::ControlTranscript(_) | Message::ControlTurnEvent(_) | Message::ControlTextReply(_) => panic!("conversation polluted"),
                    _ => {}
                }
            }
        }
    }).await.unwrap();
    assert!(interrupted, "withdrawn speech must be interrupted");
    assert!(next.contains(&items[1].session));
    if let Some(pending) = pending { assert!(pending.load(std::sync::atomic::Ordering::SeqCst), "test must exercise a full priority queue"); }
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn notification_voice_late_answer_after_restart_is_ignored() {
    let (port, text, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut client) = chat_fixture_esp(port, nova_proto::PROTOCOL_MINOR).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    node.send(&Envelope::new("ask", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"first".into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since:1, detail:Some("question".into()), question_id:Some("q".into()), options:Some(vec!["yes".into()]), update_only:false }))).await.unwrap();
    let _ = client.next().await.unwrap();
    voice_set(&mut client, true).await;
    notification_say(&mut client, &text, "dime las notificaciones", "entry").await;
    assert!(notification_spoken(&mut client).await.contains("question"));
    notification_say(&mut client, &text, "yes", "answer").await;
    let Event::Message(read) = node.next().await.unwrap() else { panic!("read") };
    notification_say(&mut client, &text, "salir", "exit").await;
    assert!(notification_spoken(&mut client).await.contains("Salgo"));
    notification_say(&mut client, &text, "dime las notificaciones", "restart").await;
    assert!(notification_spoken(&mut client).await.contains("question"));
    notification_say(&mut client, &text, "yes", "new-answer").await;
    node.send(&Envelope::new("read", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![serde_json::json!({"id":"q"})] }))).await.unwrap();
    let Event::Message(answer) = node.next().await.unwrap() else { panic!("answer") };
    node.send(&Envelope::new("failed", "node", Some(answer.id), Message::SessionAnswerVerifiedResult(nova_proto::SessionAnswerResult { ok:false }))).await.unwrap();
    let Event::Message(second_read) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("second read") };
    assert!(matches!(second_read.message, Message::SessionRead(_)));
    assert!(tokio::time::timeout(Duration::from_millis(300), async {
        loop { if let Event::Message(e) = client.next().await.unwrap() { match e.message {
            Message::ControlSpeakStart(s) => panic!("late result spoken: {}", s.text),
            Message::ControlTranscript(ref transcript) if transcript.final_ && transcript.text.is_empty() => {},
            Message::ControlTranscript(_) | Message::ControlTurnEvent(_) | Message::ControlTextReply(_) => panic!("conversation polluted"), _ => {}
        } } }
    }).await.is_err());
    assert_eq!(store.list_attention(true).unwrap().len(), 1);
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn notification_voice_lagged_list_error_keeps_connection() {
    let (port, text, fake) = notification_speech_fixture().await;
    let (tmp, store, server, mut client) = chat_fixture_esp(port, nova_proto::PROTOCOL_MINOR).await;
    let mut node = add_attention_test_node(&tmp, &store, &server, "node", nova_proto::PROTOCOL_MINOR).await;
    node.send(&Envelope::new("ask", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"s".into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since:1, detail:Some("question".into()), question_id:Some("q".into()), options:None, update_only:false }))).await.unwrap();
    let _ = client.next().await.unwrap();
    voice_set(&mut client, true).await;
    notification_say(&mut client, &text, "dime las notificaciones", "entry").await;
    assert!(notification_spoken(&mut client).await.contains("question"));
    server.inject_attention_lag_for_test("control", true);
    assert!(notification_spoken(&mut client).await.contains("No se pudieron consultar las notificaciones"));
    client.send(&Envelope::new("alive", "control", None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(3), client.next()).await.unwrap().unwrap();
        if let Event::Message(reply) = event { if reply.r#ref.as_deref() == Some("alive") { assert!(matches!(reply.message, Message::ControlAttentionListResult(_))); break; } }
    }
    notification_say(&mut client, &text, "hello normally", "after-failure").await;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop { if let Event::Message(reply) = client.next().await.unwrap() {
            if let Message::ControlTranscript(transcript) = reply.message {
                if reply.r#ref.as_deref() == Some("after-failure") { assert_eq!(transcript.text, "hello normally"); break; }
                assert!(transcript.text.is_empty());
            }
        } }
    }).await.unwrap();
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn notification_voice_empty_is_private() {
    let (port, fake) = fake_stt_text("dime las notificaciones".into()).await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::PROTOCOL_MINOR).await;
    voice_set(&mut client, true).await;
    let stream = accept_listen(&mut client, "notification-listen").await;
    voice_frame(&mut client, stream, 0, true, 640).await;
    let (speech, acknowledged) = tokio::time::timeout(Duration::from_secs(5), async {
        let mut speech = None;
        let mut acknowledged = false;
        loop {
            if let Event::Message(e) = client.next().await.unwrap() {
                match e.message {
                    Message::ControlTranscript(t) => { assert_eq!(e.r#ref.as_deref(), Some("notification-listen")); assert_eq!(t.stream_id, stream); assert!(t.final_ && t.text.is_empty()); acknowledged = true; },
                    Message::ControlTurnEvent(_) | Message::ControlTextReply(_) => panic!("notification entered conversation: {:?}", e.message),
                    Message::ControlSpeakStart(s) => speech = Some(s.text),
                    _ => {}
                }
                if acknowledged && speech.is_some() { break (speech.unwrap(), acknowledged); }
            }
        }
    }).await.expect("notification completion and speech");
    assert!(acknowledged && speech.to_lowercase().contains("no tienes notificaciones pendientes"));
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_listen_transcript_and_turn() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    listen_start(&mut client, "listen").await;
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected accept") };
    assert_eq!(reply.r#ref.as_deref(), Some("listen"));
    let Message::ControlListenAccept(accept) = reply.message else { panic!("expected accept: {:?}", reply.message) };
    assert_eq!((accept.codec.as_str(), accept.sample_rate, accept.frame_ms, accept.max_secs), ("pcm16", 16000, 20, 30));
    for seq in 0..3 {
        client.send_frame(&nova_proto::Frame { kind: nova_proto::FrameKind::Audio, stream_id: accept.stream_id, seq, last: seq == 2, payload: vec![0; 640] }).await.unwrap();
    }
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected transcript") };
    assert!(matches!(reply.message, Message::ControlTranscript(t) if t.stream_id == accept.stream_id && t.text == "hola" && t.final_));
    let event = turn_event(&mut client, nova_proto::ControlTurnEventKind::User).await;
    assert_eq!(event.text.as_deref(), Some("hola"));
    fake.abort();
    server.shutdown().await;
}

async fn accept_listen(client: &mut nova_link::Session, id: &str) -> u32 {
    listen_start(client, id).await;
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(client)).await.unwrap() else { panic!("expected accept") };
    assert_eq!(reply.r#ref.as_deref(), Some(id));
    let Message::ControlListenAccept(accept) = reply.message else { panic!("expected accept: {:?}", reply.message) };
    accept.stream_id
}

async fn voice_frame(client: &mut nova_link::Session, stream_id: u32, seq: u32, last: bool, len: usize) {
    client.send_frame(&nova_proto::Frame { kind: nova_proto::FrameKind::Audio, stream_id, seq, last, payload: vec![0; len] }).await.unwrap();
}

async fn no_voice_events(client: &mut nova_link::Session) {
    assert!(tokio::time::timeout(Duration::from_millis(250), async {
        loop {
            match client.next().await.unwrap() {
                Event::Message(e) if matches!(e.message, Message::ControlTranscript(_) | Message::ControlTurnEvent(_)) => panic!("unexpected voice event: {:?}", e.message),
                _ => {},
            }
        }
    }).await.is_err());
}

#[tokio::test]
async fn esp_transcription_busy_and_disconnect_discards_turn() {
    let (port, mut started, release, fake) = gated_stt().await;
    let (tmp, store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let mut observer = second_control(&tmp, &store, &server).await;
    let stream = accept_listen(&mut client, "first").await;
    voice_frame(&mut client, stream, 0, true, 640).await;
    tokio::time::timeout(Duration::from_secs(3), started.recv()).await.unwrap().unwrap();
    listen_start(&mut client, "second").await;
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected busy") };
    assert_eq!(reply.r#ref.as_deref(), Some("second"));
    assert!(matches!(reply.message, Message::ControlListenReject(nova_proto::ControlListenReject { reason: nova_proto::ControlListenRejectReason::Busy })));
    drop(client);
    tokio::time::sleep(Duration::from_millis(300)).await;
    release.notify_one();
    no_voice_events(&mut observer).await;
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_hung_transcription_ends_with_error() {
    let (port, mut started, _release, fake) = gated_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let stream = accept_listen(&mut client, "hung").await;
    voice_frame(&mut client, stream, 0, true, 640).await;
    tokio::time::timeout(Duration::from_secs(3), started.recv()).await.unwrap().unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(18), async {
        loop {
            if let Event::Message(reply) = client.next().await.unwrap() {
                if matches!(reply.message, Message::ControlListenEnd(_)) { break reply; }
            }
        }
    }).await.expect("bounded STT");
    assert_eq!(reply.r#ref.as_deref(), Some("hung"));
    assert!(matches!(reply.message, Message::ControlListenEnd(end) if end.stream_id == stream && end.reason == nova_proto::ControlListenEndReason::Error));
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_busy_and_unsupported_precede_stt_probe() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let stream = accept_listen(&mut client, "first").await;
    fake.abort();
    let _ = fake.await;
    listen_start(&mut client, "busy").await;
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected busy") };
    assert_eq!(reply.r#ref.as_deref(), Some("busy"));
    assert!(matches!(reply.message, Message::ControlListenReject(nova_proto::ControlListenReject { reason: nova_proto::ControlListenRejectReason::Busy })));
    client.send(&Envelope::new("cancel", "control", None, Message::ControlListenCancel(nova_proto::ControlListenCancel { stream_id: stream }))).await.unwrap();
    let _ = next_reply(&mut client).await;
    client.send(&Envelope::new("unsupported", "control", None, Message::ControlListenStart(nova_proto::ControlListenStart { format: "pcm16".into(), rate: 8000, channels: 1, max_ms: None, wake: false }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected unsupported") };
    assert_eq!(reply.r#ref.as_deref(), Some("unsupported"));
    assert!(matches!(reply.message, Message::ControlListenReject(nova_proto::ControlListenReject { reason: nova_proto::ControlListenRejectReason::Unsupported })));
    server.shutdown().await;
}

#[tokio::test]
async fn esp_listen_stt_unavailable() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    listen_start(&mut client, "unavailable").await;
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected reject") };
    assert_eq!(reply.r#ref.as_deref(), Some("unavailable"));
    assert!(matches!(reply.message, Message::ControlListenReject(nova_proto::ControlListenReject { reason: nova_proto::ControlListenRejectReason::SttUnavailable })));
    no_voice_events(&mut client).await;
    server.shutdown().await;
}

#[tokio::test]
async fn esp_listen_busy_and_cancel() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let stream_id = accept_listen(&mut client, "first").await;
    voice_frame(&mut client, stream_id, 0, false, 640).await;
    listen_start(&mut client, "second").await;
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected busy") };
    assert_eq!(reply.r#ref.as_deref(), Some("second"));
    assert!(matches!(reply.message, Message::ControlListenReject(nova_proto::ControlListenReject { reason: nova_proto::ControlListenRejectReason::Busy })));
    client.send(&Envelope::new("cancel", "control", None, Message::ControlListenCancel(nova_proto::ControlListenCancel { stream_id }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected end") };
    assert!(matches!(reply.message, Message::ControlListenEnd(end) if end.stream_id == stream_id && end.reason == nova_proto::ControlListenEndReason::Cancelled));
    no_voice_events(&mut client).await;
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_empty_deadline_sends_limit_and_empty_transcript() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    client.send(&Envelope::new("deadline-empty", "control", None, Message::ControlListenStart(nova_proto::ControlListenStart { format: "pcm16".into(), rate: 16000, channels: 1, max_ms: Some(1000), wake: false }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected accept") };
    let Message::ControlListenAccept(accept) = reply.message else { panic!("expected accept") };
    let mut end = false; let mut transcript = false;
    tokio::time::timeout(Duration::from_secs(4), async {
        while !(end && transcript) {
            if let Event::Message(reply) = client.next().await.unwrap() {
                match reply.message {
                    Message::ControlListenEnd(e) if e.stream_id == accept.stream_id && e.reason == nova_proto::ControlListenEndReason::Limit => end = true,
                    Message::ControlTranscript(t) if t.stream_id == accept.stream_id && t.text.is_empty() && t.final_ => transcript = true,
                    Message::ControlTurnEvent(_) => panic!("empty audio enqueued a turn"),
                    _ => {},
                }
            }
        }
    }).await.expect("empty deadline");
    no_voice_events(&mut client).await;
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_transcription_failure_ends_with_error() {
    let (port, fake) = fake_stt_text("x".repeat(65_536)).await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let stream = accept_listen(&mut client, "failure").await;
    voice_frame(&mut client, stream, 0, true, 640).await;
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected error end") };
    assert_eq!(reply.r#ref.as_deref(), Some("failure"));
    assert!(matches!(reply.message, Message::ControlListenEnd(e) if e.stream_id == stream && e.reason == nova_proto::ControlListenEndReason::Error));
    no_voice_events(&mut client).await;
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_enqueue_error_follows_transcript() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (port, fake_stt) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake_brain = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        std::future::pending::<()>().await;
    });
    send_turn(&mut client, "running", None).await;
    turn_event(&mut client, nova_proto::ControlTurnEventKind::Started).await;
    for i in 0..32 { send_turn(&mut client, &format!("queued-{i}"), None).await; turn_event(&mut client, nova_proto::ControlTurnEventKind::Queued).await; }
    let stream = accept_listen(&mut client, "voice").await;
    voice_frame(&mut client, stream, 0, true, 640).await;
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected transcript") };
    assert!(matches!(reply.message, Message::ControlTranscript(t) if t.stream_id == stream && t.text == "hola"));
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected error") };
    assert_eq!(reply.r#ref.as_deref(), Some(format!("voice-{stream}").as_str()));
    assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Busy && e.message == "chat queue full (max 32 queued turns)"));
    fake_stt.abort(); fake_brain.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_transcript_is_utf8_bounded_for_client_and_turn() {
    let input = format!("{}é終", "a".repeat(nova_proto::MAX_CONTROL_TEXT_BYTES - 1));
    let (port, fake) = fake_stt_text(input).await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let stream = accept_listen(&mut client, "long").await;
    voice_frame(&mut client, stream, 0, true, 640).await;
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected transcript") };
    let Message::ControlTranscript(transcript) = reply.message else { panic!("expected transcript") };
    assert_eq!(transcript.text, "a".repeat(nova_proto::MAX_CONTROL_TEXT_BYTES - 1));
    let event = turn_event(&mut client, nova_proto::ControlTurnEventKind::User).await;
    assert_eq!(event.text.as_deref(), Some(transcript.text.as_str()));
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_cancel_errors_have_refs_and_preserve_stream() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let stream = accept_listen(&mut client, "first").await;
    for (id, target, code) in [("invalid", 0, nova_proto::ErrorCode::Invalid), ("missing", stream + 1, nova_proto::ErrorCode::NotFound)] {
        client.send(&Envelope::new(id, "control", None, Message::ControlListenCancel(nova_proto::ControlListenCancel { stream_id: target }))).await.unwrap();
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(2), next_reply(&mut client)).await.expect("cancel error") else { panic!("expected error") };
        assert_eq!(reply.r#ref.as_deref(), Some(id));
        assert!(matches!(reply.message, Message::Error(e) if e.code == code && e.r#ref.as_deref() == Some(id)));
    }
    voice_frame(&mut client, stream, 0, true, 640).await;
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected transcript") };
    assert!(matches!(reply.message, Message::ControlTranscript(t) if t.stream_id == stream && t.text == "hola"));
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_listen_audio_limit() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let stream_id = accept_listen(&mut client, "limit").await;
    for seq in 0..=1500 { voice_frame(&mut client, stream_id, seq, false, 640).await; }
    for seq in 1501..1611 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        voice_frame(&mut client, stream_id, seq, false, 640).await;
    }
    let mut end = false; let mut transcript = false; let mut user = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !(end && transcript && user) {
            let Event::Message(reply) = client.next().await.unwrap() else { panic!("expected message") };
            match reply.message {
                Message::ControlListenEnd(e) if e.stream_id == stream_id && e.reason == nova_proto::ControlListenEndReason::Limit => end = true,
                Message::ControlTranscript(t) if t.stream_id == stream_id && t.text == "hola" && t.final_ => transcript = true,
                Message::ControlTurnEvent(e) if e.kind == nova_proto::ControlTurnEventKind::User && e.text.as_deref() == Some("hola") => user = true,
                _ => {},
            }
        }
    }).await.expect("limit, transcript and turn");
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_listen_deadline_transcribes_buffered_audio() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    client.send(&Envelope::new("deadline", "control", None, Message::ControlListenStart(nova_proto::ControlListenStart { format: "pcm16".into(), rate: 16000, channels: 1, max_ms: Some(1000), wake: false }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected accept") };
    let Message::ControlListenAccept(accept) = reply.message else { panic!("expected accept") };
    voice_frame(&mut client, accept.stream_id, 0, false, 640).await;
    let mut end = false; let mut transcript = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !(end && transcript) {
            let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected message") };
            match reply.message {
                Message::ControlListenEnd(e) if e.stream_id == accept.stream_id && e.reason == nova_proto::ControlListenEndReason::Limit => end = true,
                Message::ControlTranscript(t) if t.stream_id == accept.stream_id && t.text == "hola" && t.final_ => transcript = true,
                _ => {},
            }
        }
    }).await.expect("deadline limit and transcript");
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_listen_bad_frames_disconnect() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let stream_id = accept_listen(&mut client, "bad").await;
    for _ in 0..100 { voice_frame(&mut client, stream_id + 1, 0, false, 640).await; }
    let closed = tokio::time::timeout(Duration::from_secs(5), async { loop { match client.next().await { Err(_) | Ok(Event::Offline) => break, _ => {} } } }).await;
    assert!(closed.is_ok(), "connection remained open");
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn minor_eight_does_not_handle_listen() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, 8).await;
    listen_start(&mut client, "old").await;
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected error") };
    assert_eq!(reply.r#ref.as_deref(), Some("old"));
    assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, .. })));
    for seq in 0..120 { voice_frame(&mut client, 1, seq, seq == 119, 640).await; }
    no_voice_events(&mut client).await;
    client.send(&Envelope::new("alive", "control", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("expected reply") };
    assert_eq!(reply.r#ref.as_deref(), Some("alive"));
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_disconnect_discards_utterance() {
    let (port, fake) = fake_stt().await;
    let (tmp, store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let mut observer = second_control(&tmp, &store, &server).await;
    let stream_id = accept_listen(&mut client, "partial").await;
    voice_frame(&mut client, stream_id, 0, false, 640).await;
    drop(client);
    no_voice_events(&mut observer).await;
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn esp_empty_audio_transcript_without_turn() {
    let (port, fake) = fake_stt().await;
    let (_tmp, _store, server, mut client) = chat_fixture_esp(port, nova_proto::VOICE_MINOR).await;
    let stream_id = accept_listen(&mut client, "empty").await;
    voice_frame(&mut client, stream_id, 0, true, 0).await;
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected transcript") };
    assert!(matches!(reply.message, Message::ControlTranscript(t) if t.stream_id == stream_id && t.text.is_empty() && t.final_));
    no_voice_events(&mut client).await;
    fake.abort(); server.shutdown().await;
}

async fn session_fixture() -> (
    tempfile::TempDir,
    Store,
    serve::ServeHandle,
    nova_link::Session,
    nova_link::Session,
) {
    session_fixture_with_idle(Duration::from_secs(3600)).await
}

async fn session_fixture_with_idle(
    idle: Duration,
) -> (
    tempfile::TempDir,
    Store,
    serve::ServeHandle,
    nova_link::Session,
    nova_link::Session,
) {
    session_fixture_with_minor(idle, nova_proto::PROTOCOL_MINOR).await
}

async fn session_fixture_with_minor(idle: Duration, minor: u64) -> (
    tempfile::TempDir, Store, serve::ServeHandle, nova_link::Session, nova_link::Session,
) {
    session_fixture_with_screen(idle, minor, false).await
}

async fn session_fixture_screen() -> (tempfile::TempDir, Store, serve::ServeHandle, nova_link::Session, nova_link::Session) {
    session_fixture_with_screen(Duration::from_secs(3600), nova_proto::PROTOCOL_MINOR, true).await
}

async fn session_fixture_with_screen(idle: Duration, minor: u64, screen: bool) -> (
    tempfile::TempDir, Store, serve::ServeHandle, nova_link::Session, nova_link::Session,
) {
    session_fixture_prepared(idle, minor, screen, |_| {}).await
}

async fn session_fixture_prepared(idle: Duration, minor: u64, screen: bool,
    prepare: impl FnOnce(&std::path::Path)) -> (
    tempfile::TempDir, Store, serve::ServeHandle, nova_link::Session, nova_link::Session,
) {
    let (tmp, store, server, control) = chat_fixture_prepared(idle, minor, prepare).await;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca
        .issue_client(&key.csr_der().unwrap(), "node", nova_pki::Role::Node, now)
        .unwrap();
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
            bound_at: now,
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
            bundle_sent_at: Some(now),
            not_before: cert.not_before,
            not_after: cert.not_after,
            revoked_at: None,
            revoke_reason: None,
        })
        .unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(
        server.local_addr.to_string(),
        "127.0.0.1",
        Arc::new(tls),
        nova_link::Config::new("node"),
    );
    let hello = Hello {
        node_id: "node".into(),
        client_version: "1".into(),
        protocol_version: 1,
        os: "linux".into(),

        child_nodes: vec![],
        protocol_minor: nova_proto::PROTOCOL_MINOR,
        app: None,
        capabilities: screen.then(|| Capabilities {
            screen: Some(nova_proto::Screen { width: 3440, height: 1440, ..Default::default() }),
            ..Default::default()
        }),
    };
    let (node, _) = dial.connect(&hello, Some(1)).await.unwrap();
    while store.get_node("node").unwrap().status != NodeStatus::Online {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    (tmp, store, server, control, node)
}

#[tokio::test]
async fn control_email_delivery_failure_is_reported() {
    use nova_core::daemon::email_ops::{self, NetworkFactory};
    use serde_json::json;
    let (tmp, store, server, mut control, _node) = session_fixture().await;
    let dir = tmp.path().join("state");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let account = email_ops::request(&store, &dir, &NetworkFactory, &json!({"action":"accounts_create","name":"Mail","address":"a@b","imap_host":"127.0.0.1","imap_port":1,"imap_tls":"tls","smtp_host":"127.0.0.1","smtp_port":1,"smtp_tls":"tls","username":"a","password":"secret","can_send":true}), "control:test", now).await;
    assert_eq!(account["ok"], true, "{account}");
    let pending = email_ops::request(&store, &dir, &NetworkFactory, &json!({"action":"send_request","account_id":account["account"]["id"],"to":["to@example.com"],"subject":"Hello","body":"Body"}), "mcp", now).await;
    assert_eq!(pending["ok"], false, "{pending}");
    assert!(pending["error"]["message"].as_str().unwrap().starts_with("No se"));
    assert!(store.list_attention(true).unwrap().is_empty());
    let _ = &mut control;
    server.shutdown().await;
}

#[tokio::test]
async fn control_email_password_presence_comes_from_storage() {
    use serde_json::json;
    use nova_proto::{ControlEmailAccounts, ControlEmailUpsert};
    let (tmp, store, server, mut control, _node) = session_fixture().await;
    let fields = json!({"name":"Mail","address":"a@b","imap_host":"127.0.0.1","imap_port":1,"imap_tls":"tls","smtp_host":"127.0.0.1","smtp_port":1,"smtp_tls":"tls","username":"a","can_send":true});
    async fn call(control: &mut nova_link::Session, id: &str, message: Message) -> nova_proto::ControlEmailResult {
        control.send(&Envelope::new(id, "control", None, message)).await.unwrap();
        loop {
            if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(8), control.next()).await.unwrap().unwrap() {
                if e.r#ref.as_deref() == Some(id) {
                    let Message::ControlEmailResult(result) = e.message else { panic!("unexpected reply") };
                    return result;
                }
            }
        }
    }
    let before = store.list_audit().unwrap().len();
    for (id, password) in [("missing", None), ("null", Some(json!(null))), ("empty", Some(json!("")))] {
        let mut account = fields.clone();
        if let Some(password) = password { account["password"] = password; }
        let result = call(&mut control, id, Message::ControlEmailUpsert(ControlEmailUpsert { account })).await;
        assert!(!result.ok);
        assert_eq!(result.error.unwrap().message, "Falta la contraseña de aplicación.");
        assert_eq!(store.list_audit().unwrap().len(), before);
        assert!(call(&mut control, "empty-list", Message::ControlEmailAccounts(ControlEmailAccounts {})).await.accounts.unwrap().is_empty());
    }
    let mut account = fields;
    account["password"] = json!("secret");
    let created = call(&mut control, "create-password", Message::ControlEmailUpsert(ControlEmailUpsert { account })).await;
    assert!(created.ok);
    let created_account = created.account.unwrap();
    assert_eq!(serde_json::to_value(&created_account).unwrap()["can_delete"], false);
    let id = created_account.id;
    let listed = call(&mut control, "list-password", Message::ControlEmailAccounts(ControlEmailAccounts {})).await;
    assert!(listed.accounts.unwrap()[0].has_password);
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    db.execute("UPDATE email_accounts SET password_sealed='' WHERE id=?1", [&id]).unwrap();
    let listed = call(&mut control, "list-no-password", Message::ControlEmailAccounts(ControlEmailAccounts {})).await;
    assert!(!listed.accounts.unwrap()[0].has_password);
    server.shutdown().await;
}

#[tokio::test]
async fn control_secrets_sessions_broadcast_and_privacy() {
    use nova_proto::*;
    use serde_json::json;
    async fn call(s: &mut nova_link::Session, id: &str, msg: Message) -> (ControlSecretResult, Vec<ControlSecretChanged>) {
        s.send(&Envelope::new(id,"control",None,msg)).await.unwrap();
        let mut changes=vec![];
        loop { if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(8),s.next()).await.unwrap().unwrap() {
            assert!(!serde_json::to_string(&e).unwrap().contains("private-value"));
            if let Message::ControlSecretChanged(c)=&e.message { changes.push(c.clone()); }
            if e.r#ref.as_deref()==Some(id) { let Message::ControlSecretResult(r)=e.message else { panic!("unexpected reply") }; return (r,changes); }
        } }
    }
    async fn changed(s: &mut nova_link::Session) -> ControlSecretChanged {
        loop { if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(8),s.next()).await.unwrap().unwrap() {
            assert!(!serde_json::to_string(&e).unwrap().contains("private-value"));
            if let Message::ControlSecretChanged(c)=e.message { return c; }
        } }
    }
    let (tmp,store,server,mut a,mut node)=session_fixture().await;
    let mut b=second_control(&tmp,&store,&server).await;
    let mut old=named_control_with_minor(&tmp,&store,&server,"control-old",12).await;
    let upsert=|create,value:Option<&str>| Message::ControlSecretUpsert(ControlSecretUpsert { create,name:"TOKEN".into(),value:value.map(str::to_owned),destinations:vec!["https://example.com".into()] });
    let (created,changes)=call(&mut a,"create",upsert(true,Some("private-value"))).await;
    assert!(created.ok, "{:?}",created.error); assert_eq!(changes.len(),1); assert_eq!(changed(&mut b).await.secrets.len(),1);
    let (listed,changes)=call(&mut a,"list",Message::ControlSecretList(ControlSecretList {})).await; assert!(listed.ok); assert_eq!(listed.secrets.unwrap()[0].name,"TOKEN"); assert!(changes.is_empty());
    let (updated,changes)=call(&mut a,"replace",upsert(false,None)).await; assert!(updated.ok); assert_eq!(changes.len(),1); changed(&mut b).await;
    assert_eq!(nova_core::secret_store::SecretStore::new(&store,&tmp.path().join("state")).open("TOKEN").unwrap().1.expose(),"private-value");
    let (bad,changes)=call(&mut a,"duplicate",upsert(true,Some("private-value"))).await; assert!(!bad.ok); assert!(changes.is_empty());
    assert!(tokio::time::timeout(Duration::from_millis(100),b.next()).await.is_err());
    a.send(&Envelope::new("mcp-create","control",None,Message::ControlMcpUpsert(ControlMcpUpsert { server:json!({"name":"server","kind":"remote","url":"https://example.com/mcp","headers":{"Authorization":"Bearer ${secret:TOKEN}"}}) }))).await.unwrap();
    let mut got_secret=false; let mut mcp_id=None; let mut got_mcp_change=false;
    while mcp_id.is_none() || !got_secret || !got_mcp_change { if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(8),a.next()).await.unwrap().unwrap() { match e.message {
        Message::ControlMcpResult(r) if e.r#ref.as_deref()==Some("mcp-create") => { let server=r.server.unwrap(); assert_eq!(server.headers[0].refs,["TOKEN"]); mcp_id=Some(server.id); },
        Message::ControlMcpChanged(c) => { assert_eq!(c.servers[0].headers[0].refs,["TOKEN"]); got_mcp_change=true; },
        Message::ControlSecretChanged(c) => { assert_eq!(c.secrets[0].used_by,["server"]); got_secret=true; }, _=>{} } } }
    assert_eq!(changed(&mut b).await.secrets[0].used_by,["server"]);
    let delete=|| Message::ControlSecretDelete(ControlSecretDelete{name:"TOKEN".into()});
    let (bad,changes)=call(&mut a,"in-use",delete()).await; assert!(!bad.ok); assert!(bad.error.unwrap().message.contains("server")); assert!(changes.is_empty());
    a.send(&Envelope::new("mcp-delete","control",None,Message::ControlMcpDelete(ControlMcpId{id:mcp_id.unwrap()}))).await.unwrap();
    loop { if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(8),a.next()).await.unwrap().unwrap() { if e.r#ref.as_deref()==Some("mcp-delete") { break; } } }
    assert!(changed(&mut b).await.secrets[0].used_by.is_empty());
    let (deleted,changes)=call(&mut a,"delete",delete()).await; assert!(deleted.ok); assert_eq!(changes.len(),1); assert!(changed(&mut b).await.secrets.is_empty());
    old.send(&Envelope::new("old-alive","control-old",None,Message::ControlAttentionList(ControlAttentionList{all:None}))).await.unwrap();
    loop { if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(8),old.next()).await.unwrap().unwrap() { assert!(!matches!(e.message, Message::ControlSecretChanged(_))); if e.r#ref.as_deref()==Some("old-alive") { break; } } }
    assert!(matches!(node.send(&Envelope::new("node-secret","node",None,Message::ControlSecretList(ControlSecretList{}))).await, Err(nova_link::LinkError::AclDenied(_))));
    let audit=store.list_audit().unwrap(); for action in ["secret.create","secret.update","secret.delete"] { assert!(audit.iter().any(|e|e.action==action && e.actor=="control:control")); } assert!(!format!("{audit:?}").contains("private-value"));
    server.shutdown().await;
}

#[tokio::test]
async fn control_mcp_crud_privacy_and_remote_test() {
    use nova_proto::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn call(control: &mut nova_link::Session, id: &str, message: Message) -> (ControlMcpResult, Vec<ControlMcpChanged>) {
        control.send(&Envelope::new(id, "control", None, message)).await.unwrap();
        let mut changes = vec![];
        loop {
            if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(8), control.next()).await.unwrap().unwrap() {
                if let Message::ControlMcpChanged(change) = &e.message { changes.push(change.clone()); }
                if e.r#ref.as_deref() == Some(id) {
                    let Message::ControlMcpResult(result) = e.message else { panic!("unexpected MCP reply: {:?}", e.message) };
                    return (result, changes);
                }
            }
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fake = tokio::spawn(async move {
        for step in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            loop {
                let mut buf = [0; 4096]; let n = socket.read(&mut buf).await.unwrap(); assert!(n > 0); data.extend_from_slice(&buf[..n]);
                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&data[..pos]).to_lowercase();
                    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap();
                    if data.len() < pos + 4 + len { continue; }
                    assert!(head.contains("authorization: header-secret"));
                    let request: serde_json::Value = serde_json::from_slice(&data[pos+4..pos+4+len]).unwrap();
                    let body = match step {
                        0 => { assert_eq!(request["method"], "initialize"); json!({"jsonrpc":"2.0","id":request["id"],"result":{}}).to_string() },
                        1 => { assert_eq!(request["method"], "notifications/initialized"); String::new() },
                        _ => { assert_eq!(request["method"], "tools/list"); json!({"jsonrpc":"2.0","id":request["id"],"result":{"tools":[{"name":"remote","description":"ok"}]}}).to_string() },
                    };
                    let status = if step == 1 { "202 Accepted" } else { "200 OK" };
                    socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                    break;
                }
            }
        }
    });
    let (_tmp, store, server, mut control, _node) = session_fixture().await;
    let (empty, _) = call(&mut control, "mcp-empty", Message::ControlMcpList(ControlMcpList {})).await;
    assert!(empty.ok && empty.servers.unwrap().is_empty());
    let local = json!({"name":"local","kind":"local","command":"tool","env":{"TOKEN":"env-secret"},"headers":{"X-Secret":"header-secret"}});
    let (created, changes) = call(&mut control, "mcp-create", Message::ControlMcpUpsert(ControlMcpUpsert { server: local })).await;
    assert!(created.ok, "{:?}", created.error);
    assert!(!serde_json::to_string(&created).unwrap().contains("env-secret"));
    assert!(!serde_json::to_string(&changes).unwrap().contains("env-secret"));
    let local = created.server.unwrap(); assert!(local.env[0].has_value); assert_eq!(changes.last().unwrap().servers, vec![local.clone()]);
    let (updated, changes) = call(&mut control, "mcp-update", Message::ControlMcpUpsert(ControlMcpUpsert { server: json!({"id":local.id,"description":"updated","env":{"TOKEN":null}}) })).await;
    assert!(updated.ok, "{:?}", updated.error);
    let local = updated.server.unwrap(); assert_eq!(local.description, "updated"); assert!(local.env[0].has_value);
    assert_eq!(changes.last().unwrap().servers, vec![local.clone()]);
    let (updated, _) = call(&mut control, "mcp-update-omitted", Message::ControlMcpUpsert(ControlMcpUpsert { server: json!({"id":local.id,"description":"omitted"}) })).await;
    assert!(updated.ok, "{:?}", updated.error);
    let local = updated.server.unwrap();
    let resolved = nova_core::storage::McpStore::new(&store, &_tmp.path().join("state")).resolved(&local.id).unwrap();
    assert_eq!(resolved.env["TOKEN"], "env-secret"); assert_eq!(resolved.headers["X-Secret"], "header-secret");
    let (listed, _) = call(&mut control, "mcp-list", Message::ControlMcpList(ControlMcpList {})).await;
    assert!(listed.ok); assert!(!serde_json::to_string(&listed).unwrap().contains("env-secret")); assert_eq!(listed.servers.unwrap(), vec![local.clone()]);
    let audit_before = store.list_audit().unwrap().len();
    let (invalid, changes) = call(&mut control, "mcp-invalid", Message::ControlMcpUpsert(ControlMcpUpsert { server: json!({"name":"nova","kind":"local","command":"tool"}) })).await;
    assert!(!invalid.ok); assert_eq!(invalid.error.unwrap().message, "Ese nombre está reservado"); assert!(changes.is_empty());
    assert_eq!(store.list_audit().unwrap().len(), audit_before);
    let (unchanged, _) = call(&mut control, "mcp-unchanged", Message::ControlMcpList(ControlMcpList {})).await;
    assert_eq!(unchanged.servers.unwrap(), vec![local.clone()]);
    let (remote, _) = call(&mut control, "mcp-remote", Message::ControlMcpUpsert(ControlMcpUpsert { server: json!({"name":"remote","kind":"remote","url":format!("http://localhost:{}/mcp",addr.port()),"headers":{"Authorization":"header-secret"}}) })).await;
    assert!(remote.ok, "{:?}", remote.error); assert!(!serde_json::to_string(&remote).unwrap().contains("header-secret"));
    let remote_id = remote.server.unwrap().id;
    let (tested, _) = call(&mut control, "mcp-test", Message::ControlMcpTest(ControlMcpId { id:remote_id })).await;
    assert!(tested.ok, "{:?}", tested.error); assert_eq!(serde_json::to_value(tested.tools.unwrap()).unwrap(), json!([{"name":"remote","description":"ok"}]));
    fake.await.unwrap();
    let (deleted, changes) = call(&mut control, "mcp-delete", Message::ControlMcpDelete(ControlMcpId { id:local.id })).await;
    assert!(deleted.ok); assert_eq!(changes.last().unwrap().servers.len(), 1);
    let (listed, _) = call(&mut control, "mcp-final", Message::ControlMcpList(ControlMcpList {})).await;
    assert_eq!(listed.servers.unwrap().len(), 1);
    let audit = store.list_audit().unwrap();
    for action in ["mcp.upsert", "mcp.delete", "mcp.test"] { assert!(audit.iter().any(|e| e.actor == "control:control" && e.action == action), "{action}"); }
    assert!(!format!("{audit:?}").contains("env-secret")); assert!(!format!("{audit:?}").contains("header-secret"));
    server.shutdown().await;
}

#[tokio::test]
async fn control_email_accounts_crud_and_privacy() {
    use nova_proto::*;
    use serde_json::json;
    async fn call(control: &mut nova_link::Session, id: &str, message: Message) -> (ControlEmailResult, Vec<ControlEmailChanged>) {
        control.send(&Envelope::new(id, "control", None, message)).await.unwrap();
        let mut changes = vec![];
        loop {
            if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(8), control.next()).await.unwrap().unwrap() {
                if let Message::ControlEmailChanged(change) = &e.message { changes.push(change.clone()); }
                if e.r#ref.as_deref() == Some(id) {
                    let Message::ControlEmailResult(result) = e.message else { panic!("unexpected email reply: {:?}", e.message) };
                    return (result, changes);
                }
            }
        }
    }
    let (_tmp, store, server, mut control, _node) = session_fixture().await;
    let (list, _) = call(&mut control, "email-list", Message::ControlEmailAccounts(ControlEmailAccounts {})).await;
    assert!(list.ok && list.accounts.unwrap().is_empty());
    let (created, changes) = call(&mut control, "email-create", Message::ControlEmailUpsert(ControlEmailUpsert { account:json!({"name":"Mail","address":"a@b","imap_host":"127.0.0.1","imap_port":1,"imap_tls":"tls","smtp_host":"127.0.0.1","smtp_port":1,"smtp_tls":"tls","username":"a","password":"secret-password","can_read":true,"can_send":false,"can_reply":true,"can_delete":true}) })).await;
    assert!(created.ok, "{:?}", created.error);
    assert!(!serde_json::to_string(&created).unwrap().contains("secret-password"));
    let account = created.account.unwrap();
    assert!(account.has_password);
    assert_eq!(serde_json::to_value(&account).unwrap()["can_delete"], true);
    assert_eq!(changes.last().unwrap().accounts, vec![account.clone()]);
    assert!(!serde_json::to_string(&changes).unwrap().contains("password\":\""));
    let id = account.id;
    let (listed, _) = call(&mut control, "email-list2", Message::ControlEmailAccounts(ControlEmailAccounts {})).await;
    let wire = serde_json::to_value(&listed).unwrap();
    assert_eq!(wire["accounts"][0]["has_password"], true);
    assert_eq!(wire["accounts"][0]["can_delete"], true);
    assert!(wire["accounts"][0].get("password").is_none());
    let (updated, _) = call(&mut control, "email-update", Message::ControlEmailUpsert(ControlEmailUpsert { account:json!({"id":id,"name":"Updated","can_delete":false}) })).await;
    let updated = updated.account.unwrap();
    assert_eq!(updated.name, "Updated"); assert!(updated.has_password);
    assert_eq!(serde_json::to_value(&updated).unwrap()["can_delete"], false);
    let audit_before = store.list_audit().unwrap().len();
    let (invalid, changes) = call(&mut control, "email-invalid", Message::ControlEmailUpsert(ControlEmailUpsert { account:json!({"id":id,"imap_port":0}) })).await;
    assert!(!invalid.ok); assert_eq!(invalid.error.unwrap().code, "invalid"); assert!(changes.is_empty());
    let (unchanged, _) = call(&mut control, "email-unchanged", Message::ControlEmailAccounts(ControlEmailAccounts {})).await;
    assert_eq!(unchanged.accounts.unwrap(), vec![updated]);
    assert_eq!(store.list_audit().unwrap().len(), audit_before);
    let (tested, _) = call(&mut control, "email-test", Message::ControlEmailTest(ControlEmailId { id:id.clone() })).await;
    assert!(!tested.ok); let error = tested.error.unwrap(); assert_eq!(error.code, "invalid"); assert_eq!(error.message, "No se puede conectar con el servidor");
    let (deleted, changes) = call(&mut control, "email-delete", Message::ControlEmailDelete(ControlEmailId { id:id.clone() })).await;
    assert!(deleted.ok, "{:?}", deleted.error);
    assert!(deleted.error.is_none());
    assert!(changes.last().unwrap().accounts.is_empty());
    let (list, _) = call(&mut control, "email-list3", Message::ControlEmailAccounts(ControlEmailAccounts {})).await;
    assert!(list.accounts.unwrap().is_empty());
    let audit = store.list_audit().unwrap();
    for action in ["email.accounts_create", "email.accounts_update", "email.accounts_delete"] {
        assert!(audit.iter().any(|entry| entry.actor == "control:control" && entry.action == action));
    }
    assert!(!format!("{audit:?}").contains("secret-password"));
    server.shutdown().await;
}

#[tokio::test]
async fn control_schedule_crud_runs_and_pushes() {
    use nova_proto::*;
    use serde_json::json;
    async fn call(control: &mut nova_link::Session, id: &str, message: Message) -> ControlScheduleResult {
        control.send(&Envelope::new(id, "control", None, message)).await.unwrap();
        loop {
            if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(8), control.next()).await.unwrap().unwrap() {
                if e.r#ref.as_deref() == Some(id) {
                    let Message::ControlScheduleResult(result) = e.message else { panic!("unexpected schedule reply: {:?}", e.message) };
                    return result;
                }
            }
        }
    }
    tokio::time::timeout(Duration::from_secs(25), async {
        let (_tmp, store, server, mut control, _node) = session_fixture().await;
        let list = call(&mut control, "list", Message::ControlScheduleList(ControlScheduleList {})).await;
        assert!(list.ok && list.tasks.unwrap().is_empty());
        let created = call(&mut control, "create", Message::ControlScheduleUpsert(ControlScheduleUpsert { task:json!({"name":"Noticias","instruction":"Busca","cron":"0 7 * * *","enabled":false,"deliver":{"ntfy":false,"voice_device":null,"conversation":false}}) })).await;
        let task = created.task.unwrap();
        assert!(!task.enabled && task.next_run_at.is_none() && task.last_run.is_none());
        let id = task.id;
        let push = loop { if let Event::Message(e) = control.next().await.unwrap() { if let Message::ControlScheduleChanged(change) = e.message { if change.tasks.iter().any(|t| t.id == id) { break change; } } } };
        assert_eq!(push.tasks[0].name, "Noticias");
        let invalid = call(&mut control, "invalid", Message::ControlScheduleUpsert(ControlScheduleUpsert { task:json!({"id":id,"cron":"bad"}) })).await;
        assert!(!invalid.ok); assert_eq!(invalid.error.unwrap().code, "invalid");
        assert_eq!(store.get_scheduled_task(&id).unwrap().cron, "0 7 * * *");
        let updated = call(&mut control, "update", Message::ControlScheduleUpsert(ControlScheduleUpsert { task:json!({"id":id,"name":"Resumen","deliver":{"voice_device":"control"}}) })).await;
        assert!(updated.ok, "{:?}", updated.error);
        let updated = updated.task.unwrap();
        assert_eq!(updated.deliver.voice_device.as_deref(), Some("control"));
        let audit_before = store.list_audit().unwrap().len();
        let invalid = call(&mut control, "invalid-device", Message::ControlScheduleUpsert(ControlScheduleUpsert { task:json!({"id":id,"name":"Changed","deliver":{"voice_device":"iphone"}}) })).await;
        assert!(!invalid.ok); assert_eq!(invalid.error.unwrap().code, "invalid");
        let unchanged = call(&mut control, "unchanged-device", Message::ControlScheduleList(ControlScheduleList {})).await;
        assert!(unchanged.ok);
        assert_eq!(serde_json::to_value(unchanged.tasks.unwrap()).unwrap(), json!([updated]));
        assert_eq!(store.list_audit().unwrap().len(), audit_before);
        let disabled = call(&mut control, "disabled-run", Message::ControlScheduleRunNow(ControlScheduleId { id:id.clone() })).await;
        assert_eq!(disabled.error.unwrap().code, "invalid");
        let enabled = call(&mut control, "enable", Message::ControlScheduleEnable(ControlScheduleEnable { id:id.clone(), enabled:true })).await;
        assert!(enabled.task.unwrap().enabled);
        assert!(call(&mut control, "run", Message::ControlScheduleRunNow(ControlScheduleId { id:id.clone() })).await.ok);
        loop {
            if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(12), control.next()).await.unwrap().unwrap() {
                if let Message::ControlScheduleChanged(change) = e.message {
                    if change.tasks.iter().any(|t| t.id == id && t.last_run.as_ref().is_some_and(|r| r.finished_at.is_some())) { break; }
                }
            }
        }
        let runs = call(&mut control, "runs", Message::ControlScheduleRuns(ControlScheduleRuns { id:id.clone(), limit:Some(1) })).await.runs.unwrap();
        assert_eq!(runs.len(), 1); assert!(runs[0].finished_at.is_some());
        let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 + 60;
        store.insert_scheduled_run(&nova_core::storage::ScheduledRun { id:"large".into(), task_id:id.clone(), due_at:at, started_at:at, finished_at:Some(at), status:"ok".into(), delayed:true, output:Some("é".repeat(10000)), error:None }).unwrap();
        let runs = call(&mut control, "capped", Message::ControlScheduleRuns(ControlScheduleRuns { id:id.clone(), limit:Some(1) })).await.runs.unwrap();
        assert_eq!(runs[0].output.as_ref().unwrap().len(), 16 * 1024);
        let list = call(&mut control, "last", Message::ControlScheduleList(ControlScheduleList {})).await;
        let last = list.tasks.unwrap().remove(0).last_run.unwrap();
        assert!(last.delayed); assert_eq!(last.status, "ok"); assert_eq!(last.summary.unwrap().chars().count(), 300);
        assert!(call(&mut control, "delete", Message::ControlScheduleDelete(ControlScheduleId { id:id.clone() })).await.ok);
        assert!(store.get_scheduled_task(&id).is_err());
        for action in ["schedule.create", "schedule.update", "schedule.set_enabled", "schedule.run_now", "schedule.delete"] {
            assert!(store.list_audit().unwrap().iter().any(|entry| entry.actor == "control:control" && entry.action == action), "{action}");
        }
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn pending_non_chat_id_rejects_chat_and_non_chat_duplicates() {
    let (_tmp, _store, server, mut control, mut node) = session_fixture().await;
    let list = || Envelope::new("same", "control", None, Message::ControlSessionList(nova_proto::ControlSessionList { node: "node".into() }));
    control.send(&list()).await.unwrap();
    let Event::Message(request) = node.next().await.unwrap() else { panic!("expected node request") };
    for duplicate in [list(), Envelope::new("same", "control", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "hello".into(), timeout_secs: None }))] {
        control.send(&duplicate).await.unwrap();
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(2), control.next()).await.unwrap().unwrap() else { panic!("expected duplicate rejection") };
        assert_eq!(reply.r#ref.as_deref(), Some("same"));
        assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Invalid, ref message, .. }) if message == "duplicate in-flight request id"));
    }
    node.send(&Envelope::new("node-reply", "node", Some(request.id), Message::SessionListResult(nova_proto::SessionListResult { sessions: vec![] }))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(2), control.next()).await.unwrap().unwrap() else { panic!("expected result") };
    assert!(matches!(reply.message, Message::ControlSessionListResult(_)));
    control.send(&list()).await.unwrap();
    let Event::Message(request) = tokio::time::timeout(Duration::from_secs(2), node.next()).await.unwrap().unwrap() else { panic!("id should be reusable") };
    assert!(matches!(request.message, Message::SessionList(_)));
    drop(node); server.shutdown().await;
}

#[tokio::test]
async fn desktop_untrusted_turn_requests_notice_and_ticket() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut control, mut node) = session_fixture_screen().await;
    let mut approver = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control", "1").unwrap();
    store.set_setting("approvals.device.control-b", "1").unwrap();
    server.set_desktop_expiry_for_test(Duration::from_secs(1800), Duration::from_millis(25));
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, mut writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "desktop-origin", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(prompt["type"], "prompt");
    store.set_setting("approvals.device.control", "0").unwrap();
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let invented = desktop_call(&socket, json!({"id":2,"op":"desktop","action":"act",
        "node":"node","token":"invented","request":{"type":"desktop.type",
        "payload":{"text":"hi"}}})).await;
    assert_eq!(invented["error"]["code"], "forbidden");
    let open_socket = socket.clone();
    let opened = tokio::spawn(async move {
        desktop_call(&open_socket, json!({"id":1,"op":"desktop","action":"open",
            "node":"node","controller":"test"})).await
    });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(item) = store.list_attention(true).unwrap().into_iter()
                .find(|item| item.title == "Control remoto solicitado")
            {
                let detail = item.detail.as_deref().unwrap();
                assert!(detail.starts_with("Pedido desde "));
                assert!(detail.contains("«desktop-origin»"));
                break item.session.strip_prefix("nova.desktop:").unwrap().parse::<u64>().unwrap();
            }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert!(!opened.is_finished());
    control.send(&Envelope::new("terminal-answer", "control", None,
        Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer {
            request_id, accept: true,
        }))).await.unwrap();
    let refusal = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(reply) = control.next().await.unwrap() {
                if reply.r#ref.as_deref() == Some("terminal-answer") { break reply; }
            }
        }
    }).await.unwrap();
    assert!(matches!(refusal.message, Message::Error(ref error)
        if error.message == "Apruébalo en el móvil o en el PC"));
    assert!(!opened.is_finished());
    approver.send(&Envelope::new("answer", "control-b", None,
        Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer {
            request_id, accept: true,
        }))).await.unwrap();
    let envelope = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = node.next().await.unwrap() {
                if matches!(envelope.message, Message::DesktopOpen(_)) { break envelope; }
            }
        }
    }).await.unwrap();
    let Message::DesktopOpen(open) = envelope.message else { unreachable!() };
    node.send(&Envelope::new("open-ok", "node", Some(envelope.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: open.session.clone(), ok: true,
        }))).await.unwrap();
    let response = tokio::time::timeout(Duration::from_secs(3), opened).await.unwrap().unwrap();
    assert_eq!(response["ok"], true, "{response}");
    let token = response["token"].as_str().unwrap().to_owned();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let act_socket = socket.clone();
    let act_token = token.clone();
    let act = tokio::spawn(async move {
        desktop_call(&act_socket, json!({"id":3,"op":"desktop","action":"act",
            "node":"node","token":act_token,"request":{"type":"desktop.type",
            "payload":{"text":"hi"}}})).await
    });
    let envelope = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = node.next().await.unwrap() {
                if matches!(envelope.message, Message::DesktopType(_)) { break envelope; }
            }
        }
    }).await.unwrap();
    node.send(&Envelope::new("act-ok", "node", Some(envelope.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: open.session.clone(), ok: true,
        }))).await.unwrap();
    assert_eq!(act.await.unwrap()["ok"], true);
    for action in ["desktop.request", "desktop.act"] {
        assert!(store.list_audit().unwrap().iter().any(|entry| {
            entry.action == action && serde_json::from_str::<Value>(&entry.params_json)
                .unwrap()["origin"] == "control"
        }));
    }
    writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],
        "success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
    let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    writer.write_all(format!("{}\n", json!({"type":"response","id":last["id"],
        "success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    let close = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = node.next().await.unwrap() {
                if matches!(envelope.message, Message::DesktopClose(_)) { break envelope; }
            }
        }
    }).await.unwrap();
    let Message::DesktopClose(close_message) = close.message else { unreachable!() };
    assert_eq!(close_message.session, open.session);
    node.send(&Envelope::new("close-ok", "node", Some(close.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: close_message.session, ok: true,
        }))).await.unwrap();
    let refused = desktop_call(&socket, json!({"id":4,"op":"desktop","action":"act",
        "node":"node","token":token,"request":{"type":"desktop.type",
        "payload":{"text":"hi"}}})).await;
    assert_eq!(refused["error"]["code"], "forbidden");
    let late = desktop_call(&socket, json!({"id":5,"op":"desktop","action":"open",
        "node":"node"})).await;
    assert_eq!(late["error"]["code"], "forbidden");
    assert!(store.list_attention(true).unwrap().iter()
        .all(|item| item.title != "Control remoto solicitado"));
    assert!(store.list_audit().unwrap().iter().any(|entry| {
        entry.action == "desktop.close" && serde_json::from_str::<Value>(&entry.params_json)
            .unwrap()["reason"] == "turn_ended"
    }));
    send_turn(&mut control, "desktop-again", None).await;
    let next: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(next["type"], "prompt");
    let open_socket = socket.clone();
    let opened = tokio::spawn(async move {
        desktop_call(&open_socket, json!({"id":6,"op":"desktop","action":"open",
            "node":"node","controller":"test"})).await
    });
    let envelope = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = node.next().await.unwrap() {
                if matches!(envelope.message, Message::DesktopOpen(_)) { break envelope; }
            }
        }
    }).await.unwrap();
    assert!(store.list_attention(true).unwrap().iter()
        .all(|item| item.title != "Control remoto solicitado"));
    let Message::DesktopOpen(second) = envelope.message else { unreachable!() };
    node.send(&Envelope::new("second-open-ok", "node", Some(envelope.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: second.session.clone(), ok: true,
        }))).await.unwrap();
    let response = tokio::time::timeout(Duration::from_secs(3), opened).await.unwrap().unwrap();
    let second_token = response["token"].as_str().unwrap().to_owned();
    let act_socket = socket.clone();
    let act = tokio::spawn(async move {
        desktop_call(&act_socket, json!({"id":7,"op":"desktop","action":"act",
            "node":"node","token":second_token,"request":{"type":"desktop.type",
            "payload":{"text":"hi"}}})).await
    });
    let envelope = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = node.next().await.unwrap() {
                if matches!(envelope.message, Message::DesktopType(_)) { break envelope; }
            }
        }
    }).await.unwrap();
    node.send(&Envelope::new("second-act-ok", "node", Some(envelope.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: second.session, ok: true,
        }))).await.unwrap();
    assert_eq!(act.await.unwrap()["ok"], true);
    let full = tmp.path().join("state/operator.sock");
    for action in ["deny", "allow"] {
        let response = desktop_call(&full, json!({"id":8,"op":"approvals",
            "action":action,"node":"control-b"})).await;
        assert_eq!(response["ok"], true, "{response}");
    }
    writer.write_all(format!("{}\n", json!({"type":"response","id":next["id"],
        "success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
    let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    writer.write_all(format!("{}\n", json!({"type":"response","id":last["id"],
        "success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    let close = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = node.next().await.unwrap() {
                if matches!(envelope.message, Message::DesktopClose(_)) { break envelope; }
            }
        }
    }).await.unwrap();
    let Message::DesktopClose(close_message) = close.message else { unreachable!() };
    node.send(&Envelope::new("second-close-ok", "node", Some(close.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: close_message.session, ok: true,
        }))).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    tokio::time::resume();
    send_turn(&mut control, "desktop-after-deny", None).await;
    assert!(lines.next_line().await.unwrap().is_some());
    let open_socket = socket.clone();
    let mut pending = tokio::spawn(async move {
        desktop_call(&open_socket, json!({"id":9,"op":"desktop","action":"open",
            "node":"node"})).await
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter()
                .any(|item| item.title == "Control remoto solicitado") { break; }
            if pending.is_finished() { panic!("third open: {:?}", (&mut pending).await); }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    pending.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_untrusted_queued_denial_reaches_wait() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    let mut approver = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control", "0").unwrap();
    store.set_setting("approvals.device.control-b", "1").unwrap();
    let full = tmp.path().join("state/operator.sock");
    let first_path = full.clone();
    let first = tokio::spawn(async move {
        desktop_call(&first_path, json!({"id":1,"op":"desktop","action":"open",
            "node":"node"})).await
    });
    let first_id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let list = desktop_call(&full, json!({"id":1,"op":"desktop","action":"list"})).await;
            if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "queued-desktop", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(prompt["type"], "prompt");
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let queued = desktop_call(&socket, json!({"id":2,"op":"desktop","action":"open",
        "node":"node","controller":"queued"})).await;
    let ticket = queued["ticket"].as_str().unwrap();
    assert_eq!(queued["queued"], true);
    assert_eq!(desktop_call(&full, json!({"id":3,"op":"desktop","action":"answer",
        "request_id":first_id,"accept":false})).await["ok"], true);
    assert_eq!(first.await.unwrap()["error"]["code"], "denied");
    let promoted = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(item) = store.list_attention(true).unwrap().into_iter().find(|item| {
                item.detail.as_deref().is_some_and(|s| s.contains("«queued-desktop»"))
            }) {
                break item.session.strip_prefix("nova.desktop:").unwrap().parse::<u64>().unwrap();
            }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    approver.send(&Envelope::new("deny", "control-b", None,
        Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer {
            request_id: promoted, accept: false,
        }))).await.unwrap();
    let waited = tokio::time::timeout(Duration::from_secs(3), desktop_call(&socket,
        json!({"id":4,"op":"desktop","action":"wait","ticket":ticket}))).await.unwrap();
    assert_eq!(waited["error"]["code"], "denied");
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_queued_grant_is_bound_to_its_turn() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut control, mut node) = session_fixture_screen().await;
    let mut approver = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control", "0").unwrap();
    store.set_setting("approvals.device.control-b", "1").unwrap();
    let full = tmp.path().join("state/operator.sock");
    let first_path = full.clone();
    let first = tokio::spawn(async move {
        desktop_call(&first_path, json!({"id":1,"op":"desktop","action":"open",
            "node":"node"})).await
    });
    let first_id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let list = desktop_call(&full, json!({"id":1,"op":"desktop","action":"list"})).await;
            if let Some(id) = list["pending"][0]["request_id"].as_u64() { break id; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, mut writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "queued-grant", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let queued = desktop_call(&socket, json!({"id":2,"op":"desktop","action":"open",
        "node":"node"})).await;
    let ticket = queued["ticket"].as_str().unwrap().to_owned();
    assert_eq!(desktop_call(&full, json!({"id":3,"op":"desktop","action":"answer",
        "request_id":first_id,"accept":false})).await["ok"], true);
    assert_eq!(first.await.unwrap()["error"]["code"], "denied");
    let promoted = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(item) = store.list_attention(true).unwrap().into_iter().find(|item| {
                item.detail.as_deref().is_some_and(|s| s.contains("«queued-grant»"))
            }) {
                break item.session.strip_prefix("nova.desktop:").unwrap().parse::<u64>().unwrap();
            }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    approver.send(&Envelope::new("approve-queued", "control-b", None,
        Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer {
            request_id: promoted, accept: true,
        }))).await.unwrap();
    let envelope = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = node.next().await.unwrap() {
                if matches!(envelope.message, Message::DesktopOpen(_)) { break envelope; }
            }
        }
    }).await.unwrap();
    let Message::DesktopOpen(open) = envelope.message else { unreachable!() };
    node.send(&Envelope::new("open-ok", "node", Some(envelope.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: open.session.clone(), ok: true,
        }))).await.unwrap();
    let waited = desktop_call(&socket, json!({"id":4,"op":"desktop","action":"wait",
        "ticket":ticket})).await;
    let token = waited["token"].as_str().unwrap().to_owned();
    let queued = desktop_call(&socket, json!({"id":5,"op":"desktop","action":"open",
        "node":"node"})).await;
    let old_ticket = queued["ticket"].as_str().unwrap().to_owned();
    let act_socket = socket.clone();
    let act_token = token.clone();
    let act = tokio::spawn(async move {
        desktop_call(&act_socket, json!({"id":6,"op":"desktop","action":"act",
            "node":"node","token":act_token,"request":{"type":"desktop.type",
            "payload":{"text":"hi"}}})).await
    });
    let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next())
        .await.unwrap().unwrap() else { panic!("expected action") };
    assert!(matches!(envelope.message, Message::DesktopType(_)));
    node.send(&Envelope::new("act-ok", "node", Some(envelope.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: open.session.clone(), ok: true,
        }))).await.unwrap();
    assert_eq!(act.await.unwrap()["ok"], true);
    writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],
        "success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
    let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    writer.write_all(format!("{}\n", json!({"type":"response","id":last["id"],
        "success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next())
        .await.unwrap().unwrap() else { panic!("expected close") };
    let Message::DesktopClose(close) = envelope.message else { panic!("expected close") };
    node.send(&Envelope::new("close-ok", "node", Some(envelope.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: close.session, ok: true,
        }))).await.unwrap();
    let late = desktop_call(&socket, json!({"id":9,"op":"desktop","action":"open",
        "node":"node"})).await;
    assert_eq!(late["error"]["code"], "forbidden");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    tokio::time::resume();
    send_turn(&mut control, "later-turn", None).await;
    assert!(lines.next_line().await.unwrap().is_some());
    let own_socket = socket.clone();
    let own_open = tokio::spawn(async move {
        desktop_call(&own_socket, json!({"id":10,"op":"desktop","action":"open",
            "node":"node"})).await
    });
    let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next())
        .await.unwrap().unwrap() else { panic!("expected standing open") };
    assert!(matches!(envelope.message, Message::DesktopOpen(_)));
    let own_queue = desktop_call(&socket, json!({"id":12,"op":"desktop","action":"open",
        "node":"node"})).await;
    assert_eq!(own_queue["ok"], true);
    assert_eq!(own_queue["queued"], true);
    let wait = desktop_call(&socket, json!({"id":7,"op":"desktop","action":"wait",
        "ticket":old_ticket})).await;
    assert_eq!(wait["error"]["code"], "forbidden");
    let act = desktop_call(&socket, json!({"id":8,"op":"desktop","action":"act",
        "node":"node","token":token,"request":{"type":"desktop.type",
        "payload":{"text":"hi"}}})).await;
    assert_eq!(act["error"]["code"], "forbidden");
    own_open.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_permission_survives_disconnect_but_not_screen_loss_or_stop() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};

    tokio::time::timeout(Duration::from_secs(30), async {
        let (tmp, store, server, mut control) = chat_fixture().await;
        store.set_setting("approvals.device.control", "1").unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_client(&key.csr_der().unwrap(), "screen", nova_pki::Role::Node, now)
            .unwrap();
        store.insert_node(&Node {
            id: "screen".into(), display_name: "screen".into(), parent_id: None,
            os: "linux".into(), user: "u".into(), host: "h".into(),
            fingerprint: key.spki_fingerprint(), role: Role::Node, status: NodeStatus::Offline,
            bound_at: now, last_seen: None, client_version: None, inventory_json: None,
        }).unwrap();
        store.insert_certificate(&Certificate {
            serial: cert.serial.clone(), node_id: "screen".into(), role: Role::Node,
            fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now),
            not_before: cert.not_before, not_after: cert.not_after,
            revoked_at: None, revoke_reason: None,
        }).unwrap();
        let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls),
            nova_link::Config::new("screen"));
        let hello = |screen: bool| Hello {
            node_id: "screen".into(), client_version: "1".into(), protocol_version: 1,
            os: "linux".into(), child_nodes: vec![], protocol_minor: nova_proto::PROTOCOL_MINOR,
            app: None, capabilities: screen.then(|| Capabilities {
                screen: Some(nova_proto::Screen { width: 640, height: 480, ..Default::default() }),
                ..Default::default()
            }),
        };
        let (mut node, _) = dial.connect(&hello(true), Some(1)).await.unwrap();
        let (stream, fake) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
        let (reader, _writer) = tokio::io::split(fake);
        let mut lines = BufReader::new(reader).lines();
        send_turn(&mut control, "desktop-permission-reconnect", None).await;
        let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let socket = tmp.path().join("state/brain/ipc/operator.sock");
        let operator = tmp.path().join("state/operator.sock");
        let open = |socket: std::path::PathBuf| tokio::spawn(async move {
            desktop_call(&socket, json!({"id":1,"op":"desktop","action":"open",
                "node":"screen"})).await
        });
        let answer = |operator: std::path::PathBuf, request_id| async move {
            desktop_call(&operator, json!({"id":2,"op":"desktop","action":"answer",
                "request_id":request_id,"accept":true})).await
        };
        async fn pending(control: &mut nova_link::Session) -> u64 {
            loop {
                if let Event::Message(e) = control.next().await.unwrap() {
                    if let Message::ControlDesktopRequest(request) = e.message {
                        return request.request_id;
                    }
                }
            }
        }
        async fn acknowledge(node: &mut nova_link::Session) {
            loop {
                if let Event::Message(e) = node.next().await.unwrap() {
                    if let Message::DesktopOpen(open) = e.message {
                        node.send(&Envelope::new("open-ok", "screen", Some(e.id),
                            Message::DesktopResult(nova_proto::DesktopResult {
                                session: open.session, ok: true,
                            }))).await.unwrap();
                        return;
                    }
                }
            }
        }
        let first = open(socket.clone());
        let request = pending(&mut control).await;
        assert_eq!(answer(operator.clone(), request).await["ok"], true);
        acknowledge(&mut node).await;
        let first = first.await.unwrap();
        assert_eq!(first["ok"], true, "{first}");
        let token = first["token"].as_str().unwrap();
        let queued = desktop_call(&socket, json!({"id":11,"op":"desktop","action":"open",
            "node":"screen"})).await;
        let ticket = queued["ticket"].as_str().unwrap().to_owned();
        let (headless, _) = dial.connect(&hello(false), Some(1)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if matches!(node.next().await, Err(_) | Ok(Event::Offline)) { break; }
            }
        }).await.unwrap();
        let list = desktop_call(&operator, json!({"id":12,"op":"desktop","action":"list"})).await;
        assert!(list["sessions"].as_array().unwrap().is_empty(), "{list}");
        assert_eq!(list["queue"][0]["position"], 1, "{list}");
        assert!(store.list_audit().unwrap().iter().any(|entry| entry.action == "desktop.close"
            && serde_json::from_str::<Value>(&entry.params_json).unwrap()["reason"]
                == "disconnected"));
        let act = desktop_call(&operator, json!({"id":13,"op":"desktop","action":"act",
            "node":"screen","token":token,"request":{"type":"desktop.type",
            "payload":{"text":"stale"}}})).await;
        assert_eq!(act["ok"], false, "{act}");
        drop(node);
        drop(headless);
        while store.get_node("screen").unwrap().status != NodeStatus::Offline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (mut node, _) = dial.connect(&hello(true), Some(1)).await.unwrap();
        let request = pending(&mut control).await;
        assert_eq!(answer(operator.clone(), request).await["ok"], true);
        acknowledge(&mut node).await;
        let granted = desktop_call(&socket, json!({"id":14,"op":"desktop","action":"wait",
            "ticket":ticket})).await;
        assert_eq!(granted["ok"], true, "{granted}");
        let list = desktop_call(&operator, json!({"id":15,"op":"desktop","action":"list"})).await;
        assert_eq!(list["sessions"].as_array().unwrap().len(), 1, "{list}");
        drop(node);
        while store.get_node("screen").unwrap().status != NodeStatus::Offline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let list = desktop_call(&operator, json!({"id":3,"op":"desktop","action":"list"})).await;
        assert!(list["sessions"].as_array().unwrap().is_empty());
        let (mut node, _) = dial.connect(&hello(true), Some(1)).await.unwrap();
        let second = open(socket.clone());
        acknowledge(&mut node).await;
        let second = second.await.unwrap();
        assert_eq!(second["ok"], true, "{second}");
        let queued = desktop_call(&operator, json!({"id":5,"op":"desktop","action":"open",
            "node":"screen"})).await;
        assert_eq!(queued["position"], 1);
        let ticket = queued["ticket"].as_str().unwrap().to_owned();
        drop(node);
        while store.get_node("screen").unwrap().status != NodeStatus::Offline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let list = desktop_call(&operator, json!({"id":6,"op":"desktop","action":"list"})).await;
        assert!(list["sessions"].as_array().unwrap().is_empty());
        assert_eq!(list["queue"][0]["position"], 1);
        let (headless, _) = dial.connect(&hello(false), Some(1)).await.unwrap();
        while store.get_node("screen").unwrap().status != NodeStatus::Online {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let list = desktop_call(&operator, json!({"id":16,"op":"desktop","action":"list"})).await;
        assert_eq!(list["queue"][0]["position"], 1, "{list}");
        drop(headless);
        while store.get_node("screen").unwrap().status != NodeStatus::Offline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(desktop_call(&operator, json!({"id":7,"op":"desktop","action":"stop",
            "node":"screen"})).await["ok"], true);
        let cancelled = desktop_call(&operator, json!({"id":8,"op":"desktop","action":"wait",
            "ticket":ticket})).await;
        assert_eq!(cancelled["error"]["code"], "cancelled", "{cancelled}");
        let (node, _) = dial.connect(&hello(false), Some(1)).await.unwrap();
        while store.get_node("screen").unwrap().status != NodeStatus::Online {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(node);
        while store.get_node("screen").unwrap().status != NodeStatus::Offline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (mut node, _) = dial.connect(&hello(true), Some(1)).await.unwrap();
        let third = open(socket.clone());
        let request = pending(&mut control).await;
        assert_eq!(answer(operator.clone(), request).await["ok"], true);
        acknowledge(&mut node).await;
        assert_eq!(third.await.unwrap()["ok"], true);
        assert_eq!(desktop_call(&operator, json!({"id":4,"op":"desktop","action":"stop",
            "node":"screen"})).await["ok"], true);
        let fourth = open(socket.clone());
        let request = pending(&mut control).await;
        assert_eq!(answer(operator.clone(), request).await["ok"], true);
        acknowledge(&mut node).await;
        assert_eq!(fourth.await.unwrap()["ok"], true);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn desktop_trust_withdrawal_cancels_pending() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    store.set_setting("approvals.device.control", "1").unwrap();
    server.set_desktop_expiry_for_test(Duration::from_secs(1800), Duration::from_secs(60));
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "trusted-desktop", None).await;
    let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let opened = tokio::spawn(async move {
        desktop_call(&socket, json!({"id":1,"op":"desktop","action":"open",
            "node":"node"})).await
    });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = control.next().await.unwrap() {
                if let Message::ControlDesktopRequest(request) = envelope.message {
                    break request.request_id;
                }
            }
        }
    }).await.unwrap();
    store.set_setting("approvals.device.control", "0").unwrap();
    let operator = tmp.path().join("state/operator.sock");
    let answer = desktop_call(&operator, json!({"id":2,"op":"desktop","action":"answer",
        "request_id":request_id,"accept":true})).await;
    assert_eq!(answer["error"]["code"], "no_request");
    assert!(opened.await.unwrap()["ok"] != true);
    assert!(store.list_attention(true).unwrap().is_empty());
    server.shutdown().await;
}
#[tokio::test]
async fn desktop_trust_withdrawal_closes_active_session() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (tmp, store, server, mut control, mut node) = session_fixture_screen().await;
    store.set_setting("approvals.device.control", "1").unwrap();
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "trusted-desktop", None).await;
    let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let opened = tokio::spawn(async move {
        desktop_call(&socket, json!({"id":1,"op":"desktop","action":"open",
            "node":"node"})).await
    });
    let request_id = loop {
        let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next())
            .await.unwrap().unwrap() else { continue };
        if let Message::ControlDesktopRequest(r) = e.message { break r.request_id; }
    };
    control.send(&Envelope::new("answer", "control", None,
        Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer { request_id, accept: true })))
        .await.unwrap();
    let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), node.next())
        .await.unwrap().unwrap() else { panic!("expected open") };
    let Message::DesktopOpen(open) = e.message else { panic!("expected open") };
    node.send(&Envelope::new("open-ok", "node", Some(e.id),
        Message::DesktopResult(nova_proto::DesktopResult { session: open.session.clone(), ok: true })))
        .await.unwrap();
    assert_eq!(opened.await.unwrap()["ok"], true);
    store.set_setting("approvals.device.control", "0").unwrap();
    server.set_desktop_expiry_for_test(Duration::from_secs(1800), Duration::from_millis(25));
    let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), node.next())
        .await.unwrap().unwrap() else { panic!("expected close") };
    assert!(matches!(e.message, Message::DesktopClose(ref c) if c.session == open.session));
    assert!(store.list_audit().unwrap().iter().any(|entry| {
        entry.action == "desktop.close" && entry.params_json.contains("trust_withdrawn")
    }));
    let list = desktop_call(&tmp.path().join("state/operator.sock"), json!({"id":2,
        "op":"desktop","action":"list"})).await;
    assert_eq!(list["sessions"].as_array().unwrap().len(), 0);
    server.shutdown().await;
}
#[tokio::test]
async fn desktop_trusted_session_survives_turn_end_and_tick() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut control, mut node) = session_fixture_screen().await;
    store.set_setting("approvals.device.control", "1").unwrap();
    server.set_desktop_expiry_for_test(Duration::from_secs(1800), Duration::from_millis(25));
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, mut writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "trusted-desktop", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let open_socket = socket.clone();
    let opened = tokio::spawn(async move {
        desktop_call(&open_socket, json!({"id":1,"op":"desktop","action":"open",
            "node":"node"})).await
    });
    let request_id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = control.next().await.unwrap() {
                if let Message::ControlDesktopRequest(request) = envelope.message {
                    break request.request_id;
                }
            }
        }
    }).await.unwrap();
    control.send(&Envelope::new("answer-trusted", "control", None,
        Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer {
            request_id, accept: true,
        }))).await.unwrap();
    let envelope = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = node.next().await.unwrap() {
                if matches!(envelope.message, Message::DesktopOpen(_)) { break envelope; }
            }
        }
    }).await.unwrap();
    let Message::DesktopOpen(open) = envelope.message else { unreachable!() };
    node.send(&Envelope::new("open-ok", "node", Some(envelope.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: open.session.clone(), ok: true,
        }))).await.unwrap();
    let token = opened.await.unwrap()["token"].as_str().unwrap().to_owned();
    writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],
        "success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
    let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    writer.write_all(format!("{}\n", json!({"type":"response","id":last["id"],
        "success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    loop {
        if let Event::Message(reply) = next_reply(&mut control).await {
            if matches!(reply.message, Message::ControlTextReply(ref r)
                if r.text.as_deref() == Some("done")) { break; }
        }
    }
    assert!(tokio::time::timeout(Duration::from_millis(150), node.next()).await.is_err());
    let full = tmp.path().join("state/operator.sock");
    let act = tokio::spawn(async move {
        desktop_call(&full, json!({"id":2,"op":"desktop","action":"act","node":"node",
            "token":token,"request":{"type":"desktop.type","payload":{"text":"hi"}}}))
            .await
    });
    let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(3), node.next())
        .await.unwrap().unwrap() else { panic!("expected action") };
    assert!(matches!(envelope.message, Message::DesktopType(_)));
    node.send(&Envelope::new("act-ok", "node", Some(envelope.id),
        Message::DesktopResult(nova_proto::DesktopResult {
            session: open.session, ok: true,
        }))).await.unwrap();
    assert_eq!(act.await.unwrap()["ok"], true);
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_tick_cancels_orphan_after_brain_replacement() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    store.set_setting("approvals.device.control", "0").unwrap();
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "orphan-desktop", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(prompt["type"], "prompt");
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let opened = tokio::spawn(async move {
        desktop_call(&socket, json!({"id":1,"op":"desktop","action":"open",
            "node":"node"})).await
    });
    let attention = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(item) = store.list_attention(true).unwrap().into_iter()
                .find(|item| item.title == "Control remoto solicitado") {
                break item.id;
            }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let (_other_tmp, _other_store, other_server, mut other_control, _other_node) =
        session_fixture_screen().await;
    let (other_stream, other_fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(other_stream);
    other_server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(other_fake);
    let mut other_lines = BufReader::new(reader).lines();
    send_turn(&mut other_control, "other-core", None).await;
    assert!(other_lines.next_line().await.unwrap().is_some());
    server.set_desktop_expiry_for_test(Duration::from_secs(1800), Duration::from_millis(25));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!opened.is_finished());
    assert!(store.get_attention(attention).unwrap().resolved_at.is_none());
    let (replacement, _fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(replacement);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let response = tokio::time::timeout(Duration::from_secs(3), opened).await.unwrap().unwrap();
    assert_eq!(response["error"]["code"], "cancelled");
    assert!(store.get_attention(attention).unwrap().resolved_at.is_some());
    other_server.shutdown().await;
    server.shutdown().await;
}

#[tokio::test]
async fn desktop_untrusted_cancel_resolves_pending_notice() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    store.set_setting("approvals.device.control", "0").unwrap();
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, mut writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "pending-desktop", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],
        "success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let opened = tokio::spawn(async move {
        desktop_call(&socket, json!({"id":1,"op":"desktop","action":"open",
            "node":"node"})).await
    });
    let attention = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(item) = store.list_attention(true).unwrap().into_iter()
                .find(|item| item.title == "Control remoto solicitado") {
                break item.id;
            }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let cancel = nova_proto::decode_frame(&json!({"v":1,"id":"cancel","node":"control",
        "type":"control.text.cancel","payload":{"ref":"pending-desktop"}}).to_string())
        .unwrap();
    control.send(&cancel).await.unwrap();
    let response = tokio::time::timeout(Duration::from_secs(3), opened).await.unwrap().unwrap();
    assert_eq!(response["error"]["code"], "cancelled");
    assert!(store.get_attention(attention).unwrap().resolved_at.is_some());
    server.shutdown().await;
}

#[tokio::test]
async fn pending_schedule_action_approval() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (tmp, store, server, mut control, _node) = session_fixture_screen().await;
    store.set_setting("approvals.device.control", "0").unwrap();
    let mut approver = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control-b", "1").unwrap();
    let dir = tmp.path().join("state");
    nova_core::secret_store::SecretStore::new(&store, &dir)
        .create("TEST", "private-value", vec![], "test", 1).unwrap();
    let created = desktop_call(&dir.join("operator.sock"), json!({"id":1,"op":"schedule",
        "action":"create","name":"Informe","instruction":"Trabaja","cron":"0 0 * * *"}))
        .await;
    let task = created["task"]["id"].as_str().unwrap().to_owned();
    let before = store.get_scheduled_task(&task).unwrap().next_run_at;
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "schedule-origin", None).await;
    let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let response = desktop_call(&dir.join("brain/ipc/operator.sock"), json!({"id":2,
        "op":"schedule","action":"run_now","task_id":task})).await;
    assert_eq!(response["pending_approval"], true);
    assert_eq!(store.get_scheduled_task(&task).unwrap().next_run_at, before);
    let edited_id = store.list_pending_actions().unwrap()[0].attention_id;
    let mut changed = store.get_scheduled_task(&task).unwrap();
    changed.instruction = "Cambió".into();
    store.update_scheduled_task(&changed).unwrap();
    approver.send(&Envelope::new("changed", "control-b", None,
        Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
            attention_id:edited_id, value:"Permitir".into(),
        }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter().any(|item|
                item.title == "No se pudo: Ejecutar ahora la tarea «Informe»"
                    && item.detail.as_deref() == Some(
                        "La tarea ha cambiado desde que se pidió; pídela otra vez.")) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(store.get_scheduled_task(&task).unwrap().next_run_at, before);
    let request = json!({"id":2,"op":"schedule","action":"run_now","task_id":task});
    let socket = dir.join("brain/ipc/operator.sock");
    assert_eq!(desktop_call(&socket, request.clone()).await["pending_approval"], true);
    let rejected_id = store.list_pending_actions().unwrap()[0].attention_id;
    approver.send(&Envelope::new("reject", "control-b", None,
        Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
            attention_id:rejected_id, value:"Rechazar".into(),
        }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !store.list_pending_actions().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(store.get_scheduled_task(&task).unwrap().next_run_at, before);
    assert_eq!(desktop_call(&socket, request).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    approver.send(&Envelope::new("allow", "control-b", None,
        Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
            attention_id:id, value:"Permitir".into(),
        }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter()
                .any(|item| item.title == "Hecho: Ejecutar ahora la tarea «Informe»") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if !store.list_scheduled_runs(&task, 10).unwrap().is_empty() { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn pending_file_action_send_and_fetch() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    use std::os::unix::fs::PermissionsExt;
    const CHILD: &str = "NOVA_PENDING_FILE_CONTROL_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let executable = tmp.path().join("control-test");
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        std::fs::write(tmp.path().join("nova"), "test executable placeholder").unwrap();
        let output = std::process::Command::new(executable)
            .args(["--exact", "pending_file_action_send_and_fetch", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr));
        return;
    }
    let (tmp, store, server, mut control, mut node) = session_fixture_prepared(
        Duration::from_secs(60), nova_proto::PROTOCOL_MINOR, true, |dir| {
            let env = nova_core::brain::BrainEnv::new(dir);
            std::fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
            std::fs::write(env.launcher(), "#!/bin/sh\nwhile IFS= read -r line; do :; done\n")
                .unwrap();
            std::fs::set_permissions(env.launcher(), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            let runtime = env.root.join(".gentle-shell/runtime/engram-test");
            std::fs::create_dir_all(&runtime).unwrap();
            std::fs::write(runtime.join("engram"), "").unwrap();
        }).await;
    let dir = tmp.path().join("state");
    let config = nova_core::brain::BrainEnv::new(&dir).root.join(".gentle-shell/agent/mcp.json");
    let token = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(bytes) = std::fs::read(&config) {
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                if let Some(token) = value["mcpServers"]["nova"]["env"]["NOVA_BRAIN_TOKEN"]
                    .as_str() {
                    break token.to_owned();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let work = dir.join("brain/root/work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("doc.txt"), b"hello").unwrap();
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "file-origin", None).await;
    let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    store.set_setting("approvals.device.control", "0").unwrap();
    let mut approver = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control-b", "1").unwrap();
    let socket = dir.join("brain/ipc/operator.sock");
    let send = json!({"id":1,"op":"file","action":"send","path":"doc.txt",
        "to":"control:control-b","brain_token":token});
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    let count = || db.query_row("SELECT count(*) FROM file_transfers", [], |r| r.get::<_, i64>(0))
        .unwrap();
    let answer = |id, value: &str| Envelope::new("answer", "control-b", None,
        Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
            attention_id:id, value:value.into(),
        }));
    let mut invalid = send.clone();
    invalid["expected_sha256"] = json!("fake");
    assert_eq!(desktop_call(&socket, invalid).await["error"]["message"],
        "Campo desconocido: expected_sha256");
    let mut missing = send.clone();
    missing["path"] = json!("missing.txt");
    assert_eq!(desktop_call(&socket, missing).await["ok"], false);
    assert!(store.list_pending_actions().unwrap().is_empty());
    assert_eq!(count(), 0);
    assert_eq!(desktop_call(&socket, send.clone()).await["pending_approval"], true);
    assert_eq!(count(), 0);
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    approver.send(&answer(id, "Rechazar")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !store.list_pending_actions().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(count(), 0);
    assert_eq!(desktop_call(&socket, send.clone()).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    std::fs::write(work.join("doc.txt"), b"changed").unwrap();
    approver.send(&answer(id, "Permitir")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter().any(|item| {
                item.title.starts_with("No se pudo: Enviar el archivo")
                    && item.detail.as_deref()
                        .is_some_and(|text| text.contains("El archivo ha cambiado"))
            }) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(count(), 0);
    std::fs::write(work.join("doc.txt"), b"hello").unwrap();
    assert_eq!(desktop_call(&socket, send).await["pending_approval"], true);
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    approver.send(&answer(id, "Permitir")).await.unwrap();
    let mut bytes = Vec::new();
    loop {
        let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(5), approver.next())
            .await.unwrap().unwrap() else { continue };
        let reply = match envelope.message {
            Message::FileOffer(o) => Message::FileAccept(nova_proto::FileAccept {
                transfer_id:o.transfer_id, offset:0 }),
            Message::FileChunk(c) => {
                bytes.extend(STANDARD.decode(&c.data).unwrap());
                Message::FileAck(nova_proto::FileAck { transfer_id:c.transfer_id,
                    offset:bytes.len() as u64 })
            },
            Message::FileDone(d) => Message::FileResult(nova_proto::FileResult {
                transfer_id:d.transfer_id, ok:true, path:Some("/inbox/doc.txt".into()),
                error:None }),
            _ => continue,
        };
        let done = matches!(reply, Message::FileResult(_));
        approver.send(&Envelope::new("reply", "control-b", Some(envelope.id), reply))
            .await.unwrap();
        if done { break; }
    }
    assert_eq!(bytes, b"hello");
    assert_eq!(count(), 1);
    assert!(store.list_attention(true).unwrap().iter()
        .any(|item| item.title.starts_with("Hecho: Enviar el archivo")));
    let fetch = json!({"id":2,"op":"file","action":"fetch","node":"node",
        "path":"/tmp/source.txt","to":"nova","brain_token":token});
    assert_eq!(desktop_call(&socket, fetch).await["pending_approval"], true);
    assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err());
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    approver.send(&answer(id, "Permitir")).await.unwrap();
    let Event::Message(request) = tokio::time::timeout(Duration::from_secs(3), node.next())
        .await.unwrap().unwrap() else { panic!("expected fetch") };
    assert!(matches!(request.message, Message::FileFetch(_)));
    server.shutdown().await;
}

#[tokio::test]
async fn pending_session_node_timeout_and_internal_are_unknown() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (tmp, store, server, mut control, mut node) = session_fixture_screen().await;
    store.set_setting("approvals.device.control", "0").unwrap();
    let mut approver = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control-b", "1").unwrap();
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "session-errors", None).await;
    let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    for (index, code) in ["timeout", "internal"].into_iter().enumerate() {
        let reply = desktop_call(&socket, json!({"id":1,"op":"session","action":"open",
            "node":"node","cwd":"/tmp","prompt":format!("test {index}")})).await;
        assert_eq!(reply["pending_approval"], true);
        let id = store.list_pending_actions().unwrap()[0].attention_id;
        approver.send(&Envelope::new("allow", "control-b", None,
            Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
                attention_id:id, value:"Permitir".into(),
            }))).await.unwrap();
        let Event::Message(request) = tokio::time::timeout(Duration::from_secs(3), node.next())
            .await.unwrap().unwrap() else { panic!("expected session open") };
        assert!(matches!(request.message, Message::SessionOpen(_)));
        let response = nova_proto::decode_frame(&json!({"v":1,"id":"error","node":"node",
            "type":"error","ref":request.id,"payload":{"code":code,"message":"falló"}})
            .to_string()).unwrap();
        node.send(&response).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if store.list_attention(true).unwrap().iter().any(|item|
                    item.session == format!("nova.action.outcome.{id}")
                    && item.title.starts_with("No se sabe si se completó:")) { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err());
    }
    server.shutdown().await;
}

#[tokio::test]
async fn pending_session_disconnect_after_dispatch_is_unknown() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (tmp, store, server, mut control, mut node) = session_fixture_screen().await;
    store.set_setting("approvals.device.control", "0").unwrap();
    let mut approver = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control-b", "1").unwrap();
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "session-disconnect", None).await;
    let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let reply = desktop_call(&socket, json!({"id":1,"op":"session","action":"open",
        "node":"node","cwd":"/tmp","prompt":"haz esto"})).await;
    assert_eq!(reply["pending_approval"], true);
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    let answer = |reference: &str| Envelope::new(reference, "control-b", None,
        Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
            attention_id:id, value:"Permitir".into(),
        }));
    approver.send(&answer("allow")).await.unwrap();
    let Event::Message(request) = tokio::time::timeout(Duration::from_secs(3), node.next())
        .await.unwrap().unwrap() else { panic!("expected session open") };
    assert!(matches!(request.message, Message::SessionOpen(_)));
    drop(node);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter()
                .any(|item| item.title == "No se sabe si se completó: Abrir un agente en node") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    approver.send(&answer("again")).await.unwrap();
    assert!(store.list_pending_actions().unwrap().is_empty());
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "action.unknown").count(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn pending_session_action_approval_dispatches_once() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (tmp, store, server, mut control, mut node) = session_fixture_screen().await;
    store.set_setting("approvals.device.control", "0").unwrap();
    let mut approver = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control-b", "1").unwrap();
    let dir = tmp.path().join("state");
    nova_core::secret_store::SecretStore::new(&store, &dir)
        .create("TEST", "private-value", vec![], "test", 1).unwrap();
    let (stream, fake) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, _writer) = tokio::io::split(fake);
    let mut lines = BufReader::new(reader).lines();
    send_turn(&mut control, "session-origin", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(prompt["type"], "prompt");
    let socket = dir.join("brain/ipc/operator.sock");
    let reply = desktop_call(&socket, json!({"id":1,"op":"session","action":"open",
        "node":"node","cwd":"/tmp","title":"Trabajo","prompt":"haz esto"})).await;
    assert_eq!(reply["pending_approval"], true);
    assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err());
    let id = store.list_pending_actions().unwrap()[0].attention_id;
    let answer = |reference: &str| Envelope::new(reference, "control-b", None,
        Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
            attention_id:id, value:"Permitir".into(),
        }));
    approver.send(&answer("allow")).await.unwrap();
    let Event::Message(request) = tokio::time::timeout(Duration::from_secs(3), node.next())
        .await.unwrap().unwrap() else { panic!("expected session open") };
    assert!(matches!(&request.message, Message::SessionOpen(open)
        if open.prompt.as_deref() == Some("haz esto")));
    node.send(&Envelope::new("session-result", "node", Some(request.id),
        Message::SessionOpenResult(nova_proto::SessionOpenResult { session:"s".into() })))
        .await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter()
                .any(|item| item.title == "Hecho: Abrir un agente en node") { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    approver.send(&answer("again")).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(150), node.next()).await.is_err());
    let make = |prompt: &str| json!({"id":2,"op":"session","action":"open",
        "node":"node","cwd":"/tmp","prompt":prompt});
    assert_eq!(desktop_call(&socket, make("rechazar")).await["pending_approval"], true);
    let rejected = store.list_pending_actions().unwrap()[0].attention_id;
    approver.send(&Envelope::new("reject", "control-b", None,
        Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
            attention_id:rejected, value:"Rechazar".into(),
        }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !store.list_pending_actions().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err());
    assert_eq!(desktop_call(&socket, make("sin conexión")).await["pending_approval"], true);
    let offline = store.list_pending_actions().unwrap()[0].attention_id;
    drop(node);
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.get_node("node").unwrap().status != NodeStatus::Offline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    approver.send(&Envelope::new("offline", "control-b", None,
        Message::ControlAttentionAnswer(nova_proto::ControlAttentionAnswer { following: vec![], values: None,
            attention_id:offline, value:"Permitir".into(),
        }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter().any(|item|
                item.title == "No se pudo: Abrir un agente en node"
                    && item.detail.as_deref() == Some("El equipo no está conectado")) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn unapproved_control_turn_refuses_brain_actions_and_allows_reads() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut control, mut node) = session_fixture().await;
        store.set_setting("approvals.device.control", "0").unwrap();
        let (stream, fake) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
        let (reader, _writer) = tokio::io::split(fake);
        let mut lines = BufReader::new(reader).lines();
        send_turn(&mut control, "unapproved-origin", None).await;
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(prompt["type"], "prompt");
        let socket = tmp.path().join("state/brain/ipc/operator.sock");
        let cases = [
            ("session", "answer", json!({"id":1,"op":"session","action":"answer",
                "node":"node","session":"s","question":"q"})),
            ("secret.propose", "", json!({"id":5,"op":"secret.propose","kind":"destination"})),
        ];
        for (op, action, request) in cases {
            let response = desktop_call(&socket, request.clone()).await;
            assert_eq!(response, json!({"id":request["id"],"ok":false,"error":{"code":"forbidden","message":"Desde este dispositivo no puedo hacer eso. Pídemelo desde el móvil o el PC."}}));
            let audit = store.list_audit().unwrap().last().unwrap().clone();
            assert_eq!(audit.actor, "mcp"); assert_eq!(audit.action, "action.refused"); assert_eq!(audit.outcome, "denied");
            assert_eq!(serde_json::from_str::<Value>(&audit.params_json).unwrap(), json!({"op":op,"action":if action.is_empty() { Value::Null } else { json!(action) },"origin":"control"}));
        }
        let file = desktop_call(&socket, json!({"id":3,"op":"file","action":"send"})).await;
        assert_eq!(file["error"]["message"], "Los archivos solo están disponibles para Nova");
        let email = desktop_call(&socket, json!({"id":2,"op":"email","action":"send_request"})).await;
        assert_eq!(email["error"]["message"], "El correo solo está disponible para Nova");
        assert!(store.list_pending_actions().unwrap().is_empty());
        assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err(), "refused action reached node");
        let list = tokio::spawn({ let socket = socket.clone(); async move { desktop_call(&socket, json!({"id":6,"op":"session","action":"list","node":"node"})).await } });
        let Event::Message(request) = node.next().await.unwrap() else { panic!("expected node request") };
        assert!(matches!(request.message, Message::SessionList(_)));
        node.send(&Envelope::new("list-reply", "node", Some(request.id), Message::SessionListResult(nova_proto::SessionListResult { sessions: vec![] }))).await.unwrap();
        assert_eq!(list.await.unwrap()["ok"], true);
        assert_eq!(desktop_call(&socket, json!({"id":7,"op":"style.set","avatar":"gentleman"})).await["ok"], true);
        assert!(desktop_call(&socket, json!({"id":8,"op":"schedule","action":"create","name":"test","instruction":"test","cron":"0 0 * * *"})).await["attention_id"].is_number());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn approving_control_turn_keeps_brain_socket_behaviour() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut control, mut node) = session_fixture().await;
        store.set_setting("approvals.device.control", "1").unwrap();
        let (stream, fake) = tokio::io::duplex(8192); let (reader, writer) = tokio::io::split(stream);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
        let (reader, _writer) = tokio::io::split(fake); let mut lines = BufReader::new(reader).lines();
        send_turn(&mut control, "approved-origin", None).await;
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap(); assert_eq!(prompt["type"], "prompt");
        let brain_socket = tmp.path().join("state/brain/ipc/operator.sock");
        let full_socket = tmp.path().join("state/operator.sock");
        let open = tokio::spawn({ let socket = brain_socket.clone(); async move { desktop_call(&socket, json!({"id":1,"op":"session","action":"open","node":"node","cwd":"/tmp","prompt":"hello"})).await } });
        let Event::Message(request) = node.next().await.unwrap() else { panic!("expected node request") };
        assert_eq!(request.message.type_name(), "session.open");
        let reply = nova_proto::decode_frame(&json!({"v":1,"id":"result","node":"node","type":"session.open.result","ref":request.id,"payload":{"session":"s"}}).to_string()).unwrap();
        node.send(&reply).await.unwrap(); assert_eq!(open.await.unwrap(), json!({"id":1,"ok":true,"result":{"session":"s"}}));
        for request in [json!({"id":2,"op":"email","action":"send_request","actor":"mcp"}), json!({"id":3,"op":"file","action":"send","actor":"mcp"}), json!({"id":4,"op":"desktop","action":"open","node":"missing","actor":"mcp"}), json!({"id":5,"op":"secret.propose","kind":"destination","actor":"mcp"})] {
            let brain = desktop_call(&brain_socket, request.clone()).await;
            assert_ne!(brain["error"]["message"], "Desde este dispositivo no puedo hacer eso. Pídemelo desde el móvil o el PC.", "{request}: {brain}");
            let full = desktop_call(&full_socket, request).await;
            assert_eq!(brain, full);
        }
        let created = desktop_call(&full_socket, json!({"id":9,"op":"schedule",
            "action":"create","name":"Directa","instruction":"Trabaja","cron":"0 0 * * *"}))
            .await;
        let task_id = created["task"]["id"].as_str().unwrap();
        let run = desktop_call(&brain_socket, json!({"id":10,"op":"schedule",
            "action":"run_now","task_id":task_id})).await;
        assert_eq!(run["ok"], true);
        assert!(run.get("pending_approval").is_none());
        assert!(store.list_pending_actions().unwrap().is_empty());
        assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "action.refused"));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn withdrawn_approval_refuses_session_during_turn() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut control, mut node) = session_fixture().await;
        store.set_setting("approvals.device.control", "1").unwrap();
        nova_core::secret_store::SecretStore::new(&store, &tmp.path().join("state"))
            .create("TEST", "private-value", vec![], "test", 1).unwrap();
        let (stream, fake) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
        let (reader, _writer) = tokio::io::split(fake);
        let mut lines = BufReader::new(reader).lines();
        send_turn(&mut control, "withdraw-origin", None).await;
        let prompt_line = lines.next_line().await.unwrap().unwrap();
        let prompt: Value = serde_json::from_str(&prompt_line).unwrap();
        assert_eq!(prompt["type"], "prompt");
        let socket = tmp.path().join("state/brain/ipc/operator.sock");
        let open = tokio::spawn({
            let socket = socket.clone();
            async move {
                desktop_call(&socket, json!({"id":1,"op":"session","action":"open",
                    "node":"node","cwd":"/tmp","prompt":"hello"})).await
            }
        });
        let Event::Message(request) = node.next().await.unwrap() else { panic!("expected open") };
        assert_eq!(request.message.type_name(), "session.open");
        let reply = nova_proto::decode_frame(&json!({"v":1,"id":"result","node":"node",
            "type":"session.open.result","ref":request.id,"payload":{"session":"s"}})
            .to_string()).unwrap();
        node.send(&reply).await.unwrap();
        assert_eq!(open.await.unwrap(), json!({"id":1,"ok":true,"result":{"session":"s"}}));
        let deny = desktop_call(&tmp.path().join("state/operator.sock"),
            json!({"id":2,"op":"approvals","action":"deny","node":"control"})).await;
        assert_eq!(deny["ok"], true);
        let response = tokio::time::timeout(Duration::from_secs(2), desktop_call(&socket,
            json!({"id":3,"op":"session","action":"open","node":"node",
                "cwd":"/tmp","prompt":"hello"}))).await.expect("refusal must be prompt");
        assert_eq!(response["pending_approval"], true);
        assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn scheduled_turn_holds_brain_session_open() {
    use serde_json::{json, Value}; use tokio::io::{AsyncBufReadExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, _control, mut node) = session_fixture().await;
        let (stream, fake) = tokio::io::duplex(8192); let (reader, writer) = tokio::io::split(stream);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
        let (reader, _writer) = tokio::io::split(fake); let mut lines = BufReader::new(reader).lines();
        let dir = tmp.path().join("state");
        nova_core::secret_store::SecretStore::new(&store, &dir)
            .create("TEST", "private-value", vec![], "test", 1).unwrap();
        let created = desktop_call(&dir.join("operator.sock"), json!({"id":1,"op":"schedule","action":"create","name":"test","instruction":"test","cron":"0 0 * * *"})).await;
        assert_eq!(created["ok"], true);
        assert_eq!(desktop_call(&dir.join("operator.sock"), json!({"id":2,"op":"schedule","action":"run_now","task_id":created["task"]["id"]})).await["ok"], true);
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap(); assert_eq!(prompt["type"], "prompt");
        let reply = desktop_call(&dir.join("brain/ipc/operator.sock"), json!({"id":3,"op":"session","action":"open","node":"node","cwd":"/tmp","prompt":"hello"})).await;
        assert_eq!(reply["pending_approval"], true);
        assert!(store.list_audit().unwrap().iter().any(|entry| entry.action == "action.held"));
        assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn operator_ask_turn_allows_brain_session_open() {
    use serde_json::{json, Value}; use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, _control, mut node) = session_fixture().await;
        let (stream, fake) = tokio::io::duplex(8192); let (reader, writer) = tokio::io::split(stream);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
        let (reader, _writer) = tokio::io::split(fake); let mut lines = BufReader::new(reader).lines();
        let dir = tmp.path().join("state");
        let mut ask = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
        ask.write_all(b"{\"id\":1,\"op\":\"brain.ask\",\"message\":\"hello\"}\n").await.unwrap();
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap(); assert_eq!(prompt["type"], "prompt");
        let open = tokio::spawn({ let socket = dir.join("brain/ipc/operator.sock"); async move { desktop_call(&socket, json!({"id":2,"op":"session","action":"open","node":"node","cwd":"/tmp","prompt":"hello"})).await } });
        let Event::Message(request) = node.next().await.unwrap() else { panic!("expected node request") }; assert_eq!(request.message.type_name(), "session.open");
        let reply = nova_proto::decode_frame(&json!({"v":1,"id":"result","node":"node","type":"session.open.result","ref":request.id,"payload":{"session":"s"}}).to_string()).unwrap();
        node.send(&reply).await.unwrap(); assert_eq!(open.await.unwrap(), json!({"id":2,"ok":true,"result":{"session":"s"}}));
        assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "action.refused"));
        drop(ask); server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn late_terminal_tool_call_stays_held_during_pc_turn_then_expires() {
    use serde_json::{json, Value}; use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut terminal, mut node) = session_fixture().await;
    let mut pc = second_control(&tmp, &store, &server).await;
    store.set_setting("approvals.device.control", "0").unwrap();
    store.set_setting("approvals.device.control-b", "1").unwrap();
    let (stream, fake) = tokio::io::duplex(8192); let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let (reader, mut writer) = tokio::io::split(fake); let mut lines = BufReader::new(reader).lines();
    tokio::time::pause();
    send_turn(&mut terminal, "terminal-origin", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
    let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    writer.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    loop { if let Event::Message(reply) = next_reply(&mut terminal).await { if matches!(reply.message, Message::ControlTextReply(ref r) if r.text.as_deref() == Some("done")) { break; } } }
    pc.send(&Envelope::new("pc-origin", "control-b", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "pc-origin".into(), timeout_secs: None }))).await.unwrap();
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap(); assert_eq!(prompt["type"], "prompt");
    let socket = tmp.path().join("state/brain/ipc/operator.sock");
    let make = |id| json!({"id":id,"op":"session","action":"open","node":"node","cwd":"/tmp","prompt":"hello"});
    let held = desktop_call(&socket, make(1)).await;
    assert_eq!(held["pending_approval"], true);
    assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err());
    let notices = store.list_attention(true).unwrap();
    assert!(notices.iter().any(|item| item.detail.as_deref().is_some_and(|detail|
        detail.contains("Pedido desde control"))), "{notices:?}");
    let refused = desktop_call(&socket, json!({"id":3,"op":"session","action":"answer",
        "node":"node","session":"s","question_id":"q","answer":"yes"})).await;
    assert_eq!(refused, json!({"id":3,"ok":false,"error":{"code":"forbidden",
        "message":"Desde este dispositivo no puedo hacer eso. Pídemelo desde el móvil o el PC."}}));
    let audit = store.list_audit().unwrap().last().unwrap().clone(); assert_eq!(serde_json::from_str::<Value>(&audit.params_json).unwrap()["origin"], "control");
    tokio::time::advance(Duration::from_secs(11)).await;
    let mut open = tokio::spawn({ let socket = socket.clone(); async move { desktop_call(&socket, make(2)).await } });
    let request = tokio::select! { result = &mut open => panic!("expected node request, got {:?}", result.unwrap()), event = node.next() => match event.unwrap() { Event::Message(request) => request, _ => panic!("expected node request") } };
    assert_eq!(request.message.type_name(), "session.open");
    let reply = nova_proto::decode_frame(&json!({"v":1,"id":"result","node":"node","type":"session.open.result","ref":request.id,"payload":{"session":"s"}}).to_string()).unwrap();
    node.send(&reply).await.unwrap(); assert_eq!(open.await.unwrap(), json!({"id":2,"ok":true,"result":{"session":"s"}}));
    server.shutdown().await;
}

#[tokio::test]
async fn control_sessions_success_and_unknown_node() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, mut control, mut node) = session_fixture().await;
        control
            .send(&Envelope::new(
                "session-list",
                "control",
                None,
                Message::ControlSessionList(nova_proto::ControlSessionList {
                    node: "node".into(),
                }),
            ))
            .await
            .unwrap();
        let Event::Message(request) = node.next().await.unwrap() else {
            panic!("expected node request")
        };
        assert!(matches!(request.message, Message::SessionList(_)));
        node.send(&Envelope::new(
            "node-reply",
            "node",
            Some(request.id),
            Message::SessionListResult(nova_proto::SessionListResult {
                sessions: vec![nova_proto::SessionInfo {
                    id: "s".into(),
                    title: "title".into(),
                    cwd: "/tmp".into(),
                    state: "idle".into(),
                    since: serde_json::json!(42),
                }],
            }),
        ))
        .await
        .unwrap();
        let Event::Message(reply) = control.next().await.unwrap() else {
            panic!("expected session reply")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("session-list"));
        let Message::ControlSessionListResult(result) = reply.message else {
            panic!("expected session list")
        };
        assert_eq!(result.sessions.len(), 1);
        assert_eq!(result.sessions[0].id, "s");
        assert!(store
            .list_audit()
            .unwrap()
            .iter()
            .any(|e| e.actor == "control:control"
                && e.action == "task.dispatched"
                && e.outcome == "ok"
                && e.target_node.as_deref() == Some("node")));
        control
            .send(&Envelope::new(
                "missing",
                "control",
                None,
                Message::ControlSessionList(nova_proto::ControlSessionList {
                    node: "missing".into(),
                }),
            ))
            .await
            .unwrap();
        let Event::Message(reply) = control.next().await.unwrap() else {
            panic!("expected error")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("missing"));
        let Message::Error(error) = reply.message else {
            panic!("expected error")
        };
        assert_eq!(error.code, nova_proto::ErrorCode::NotFound);
        assert_eq!(error.message, "node not found: missing");
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn control_limits_inflight_requests_and_releases_slots() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, _store, server, mut control, mut node) = session_fixture().await;
        for i in 0..5 {
            control
                .send(&Envelope::new(
                    format!("slow-{i}"),
                    "control",
                    None,
                    Message::ControlSessionList(nova_proto::ControlSessionList {
                        node: "node".into(),
                    }),
                ))
                .await
                .unwrap();
        }
        let mut requests = Vec::new();
        for _ in 0..4 {
            let Event::Message(request) = node.next().await.unwrap() else {
                panic!("expected request")
            };
            assert!(matches!(request.message, Message::SessionList(_)));
            requests.push(request.id);
        }
        let Event::Message(busy) = tokio::time::timeout(Duration::from_secs(2), control.next())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("expected busy")
        };
        assert_eq!(busy.r#ref.as_deref(), Some("slow-4"));
        assert!(matches!(
            busy.message,
            Message::Error(nova_proto::ErrorPayload {
                code: nova_proto::ErrorCode::Busy,
                ..
            })
        ));
        for id in requests {
            node.send(&Envelope::new(
                format!("reply-{id}"),
                "node",
                Some(id),
                Message::SessionListResult(nova_proto::SessionListResult { sessions: vec![] }),
            ))
            .await
            .unwrap();
        }
        let mut refs = std::collections::HashSet::new();
        for _ in 0..4 {
            let Event::Message(reply) = control.next().await.unwrap() else {
                panic!("expected result")
            };
            assert!(matches!(
                reply.message,
                Message::ControlSessionListResult(_)
            ));
            refs.insert(reply.r#ref.unwrap());
        }
        assert_eq!(refs.len(), 4);
        control
            .send(&Envelope::new(
                "after",
                "control",
                None,
                Message::ControlAttentionList(ControlAttentionList { all: None }),
            ))
            .await
            .unwrap();
        let Event::Message(reply) = control.next().await.unwrap() else {
            panic!("expected result")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("after"));
        assert!(matches!(
            reply.message,
            Message::ControlAttentionListResult(_)
        ));
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn control_session_action_roundtrips() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, _store, server, mut control, mut node) = session_fixture().await;
        let cases = [
            ("open", serde_json::json!({"node":"node","cwd":"/tmp","title":"title","prompt":"hello"}), serde_json::json!({"cwd":"/tmp","title":"title","prompt":"hello"}), serde_json::json!({"session":"s"})),
            ("send", serde_json::json!({"node":"node","session":"s","message":"hello"}), serde_json::json!({"session":"s","message":"hello"}), serde_json::json!({"accepted":true})),
            ("read", serde_json::json!({"node":"node","session":"s","since_seq":1,"max":5}), serde_json::json!({"session":"s","since_seq":1,"max":5}), serde_json::json!({"state":"idle","seq":2,"records":[],"questions":[]})),
            ("answer", serde_json::json!({"node":"node","session":"s","question":"q","confirmed":true}), serde_json::json!({"session":"s","question":"q","confirmed":true}), serde_json::json!({"ok":true})),
            ("close", serde_json::json!({"node":"node","session":"s"}), serde_json::json!({"session":"s"}), serde_json::json!({"ok":true})),
        ];
        for (action, input, expected, output) in cases {
            let control_request = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":action,"node":"control","type":format!("control.session.{action}"),"ref":null,"payload":input}).to_string()).unwrap();
            control.send(&control_request).await.unwrap();
            let Event::Message(request) = node.next().await.unwrap() else { panic!("expected node request") };
            assert_eq!(request.message.type_name(), format!("session.{action}"));
            assert_eq!(serde_json::to_value(&request.message).unwrap()["payload"], expected);
            let result = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"result","node":"node","type":format!("session.{action}.result"),"ref":request.id,"payload":output}).to_string()).unwrap();
            node.send(&result).await.unwrap();
            let Event::Message(reply) = control.next().await.unwrap() else { panic!("expected control result") };
            assert_eq!(reply.r#ref.as_deref(), Some(action));
            assert_eq!(reply.message.type_name(), format!("control.session.{action}.result"));
            assert_eq!(serde_json::to_value(&reply.message).unwrap()["payload"], output);
        }
        server.shutdown().await;

    }).await.unwrap();
}

#[tokio::test]
async fn replacement_keeps_new_control_online_after_old_cleanup() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut old) = chat_fixture().await;
        old.send(&Envelope::new(
            "ready-old",
            "control",
            None,
            Message::ControlAttentionList(ControlAttentionList { all: None }),
        ))
        .await
        .unwrap();
        let _ = next_reply(&mut old).await;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca
            .issue_client(
                &key.csr_der().unwrap(),
                "control",
                nova_pki::Role::Control,
                now,
            )
            .unwrap();
        store
            .insert_certificate(&Certificate {
                serial: cert.serial.clone(),
                node_id: "control".into(),
                role: Role::Control,
                fingerprint: key.spki_fingerprint(),
                bundle_sent_at: Some(now),
                not_before: cert.not_before,
                not_after: cert.not_after,
                revoked_at: None,
                revoke_reason: None,
            })
            .unwrap();
        let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let dial = Dialer::new(
            server.local_addr.to_string(),
            "127.0.0.1",
            Arc::new(tls),
            nova_link::Config::new("control"),
        );
        let hello = Hello {
            node_id: "control".into(),
            client_version: "1".into(),
            protocol_version: 1,
            os: "linux".into(),
            child_nodes: vec![],
            protocol_minor: nova_proto::PROTOCOL_MINOR,
            app: Some("control".into()),
            capabilities: Some(Capabilities {
                audio_out: Some(Default::default()),
                ..Default::default()
            }),
        };
        let (mut new, _) = dial.connect(&hello, Some(1)).await.unwrap();
        new.send(&Envelope::new(
            "ready-new",
            "control",
            None,
            Message::ControlAttentionList(ControlAttentionList { all: None }),
        ))
        .await
        .unwrap();
        assert!(matches!(next_reply(&mut new).await, Event::Message(_)));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), old.next())
                .await
                .expect("old control closed"),
            Err(_) | Ok(Event::Offline)
        ));
        assert_eq!(
            store.get_node("control").unwrap().status,
            NodeStatus::Online
        );
        new.send(&Envelope::new(
            "after-cleanup",
            "control",
            None,
            Message::ControlAttentionList(ControlAttentionList { all: None }),
        ))
        .await
        .unwrap();
        let Event::Message(reply) = next_reply(&mut new).await else {
            panic!("expected reply")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("after-cleanup"));
        // Revoke must still find and close the replacement entry.
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock"))
            .await
            .unwrap();
        socket
            .write_all(b"{\"id\":1,\"op\":\"node.revoke\",\"node_id\":\"control\"}\n")
            .await
            .unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"],
            true
        );
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), new.next())
                .await
                .expect("replacement revoked"),
            Err(_) | Ok(Event::Offline)
        ));
        assert_eq!(
            store.get_node("control").unwrap().status,
            NodeStatus::Revoked
        );
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn revoke_disconnects_control() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut client) = chat_fixture().await;
    client
        .send(&Envelope::new(
            "ready",
            "control",
            None,
            Message::ControlAttentionList(ControlAttentionList { all: None }),
        ))
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), client.next())
        .await
        .expect("control becomes ready")
        .unwrap();
    let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock"))
        .await
        .unwrap();
    socket
        .write_all(b"{\"id\":1,\"op\":\"node.revoke\",\"node_id\":\"control\"}\n")
        .await
        .unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"],
        true
    );
    let closed = tokio::time::timeout(Duration::from_secs(2), client.next())
        .await
        .expect("revoke closes connection");
    assert!(matches!(closed, Err(_) | Ok(Event::Offline)));
    assert_eq!(
        store.get_node("control").unwrap().status,
        NodeStatus::Revoked
    );
    server.shutdown().await;
}

#[tokio::test]
async fn disconnected_control_session_is_audited() {
    let (_tmp, store, server, mut control, mut node) = session_fixture().await;
    control
        .send(&Envelope::new(
            "open",
            "control",
            None,
            Message::ControlSessionOpen(nova_proto::ControlSessionOpen {
                node: "node".into(),
                request: nova_proto::SessionOpen {
                    cwd: "/tmp".into(),
                    title: None,
                    prompt: None,
                },
            }),
        ))
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), node.next())
        .await
        .expect("session open reaches node")
        .unwrap();
    drop(control);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store
                .list_audit()
                .unwrap()
                .iter()
                .any(|e| e.actor == "control:control" && e.action == "session.open")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("disconnected session must be audited");
    server.shutdown().await;
}

#[tokio::test]
async fn attention_remains_available_and_chat_cancellation_is_audited() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake);
    let mut lines = BufReader::new(r).lines();
    let unknown = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"unknown-cancel","node":"control","type":"control.text.cancel","payload":{"ref":"missing"}}).to_string()).unwrap();
    client.send(&unknown).await.unwrap();
    client
        .send(&Envelope::new(
            "unknown-check",
            "control",
            None,
            Message::ControlAttentionList(ControlAttentionList { all: None }),
        ))
        .await
        .unwrap();
    let Event::Message(reply) =
        tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client))
            .await
            .expect("unknown cancel check")
    else {
        panic!("expected reply")
    };
    assert_eq!(reply.r#ref.as_deref(), Some("unknown-check"));
    assert!(matches!(
        reply.message,
        Message::ControlAttentionListResult(_)
    ));
    for i in 0..4 {
        client
            .send(&Envelope::new(
                format!("ask-{i}"),
                "control",
                None,
                Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(),
                    text: "wait".into(),
                    timeout_secs: None,
                }),
            ))
            .await
            .unwrap();
    }
    let prompt: serde_json::Value = serde_json::from_str(
        &tokio::time::timeout(Duration::from_secs(3), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    client
        .send(&Envelope::new(
            "attention-check",
            "control",
            None,
            Message::ControlAttentionList(ControlAttentionList { all: None }),
        ))
        .await
        .unwrap();
    let Event::Message(reply) =
        tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client))
            .await
            .expect("attention reply")
    else {
        panic!("expected reply")
    };
    assert_eq!(reply.r#ref.as_deref(), Some("attention-check"));
    assert!(matches!(reply.message, Message::ControlAttentionListResult(_)));
    let cancel = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"cancel","node":"control","type":"control.text.cancel","payload":{"ref":"ask-0"}}).to_string()).unwrap();
    client.send(&cancel).await.unwrap();
    let Event::Message(reply) =
        tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client))
            .await
            .expect("cancel reply")
    else {
        panic!("expected reply")
    };
    assert_eq!(reply.r#ref.as_deref(), Some("ask-0"));
    assert!(
        matches!(reply.message, Message::ControlTextReply(nova_proto::ControlTextReply { kind: nova_proto::ControlTextReplyKind::Error, code: Some(ref code), .. }) if code == "cancelled")
    );
    assert!(store
        .list_audit()
        .unwrap()
        .iter()
        .any(|e| e.actor == "control:control"
            && e.action == "brain.ask"
            && e.outcome == "cancelled"));
    client
        .send(&Envelope::new(
            "after-cancel",
            "control",
            None,
            Message::ControlAttentionList(ControlAttentionList { all: None }),
        ))
        .await
        .unwrap();
    let Event::Message(reply) =
        tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client))
            .await
            .expect("attention response")
    else {
        panic!("expected reply")
    };
    assert_eq!(reply.r#ref.as_deref(), Some("after-cancel"));
    assert!(matches!(
        reply.message,
        Message::ControlAttentionListResult(_)
    ));
    server.shutdown().await;
}

#[tokio::test]
async fn disconnected_control_chat_is_audited() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake);
    let mut lines = BufReader::new(r).lines();
    client
        .send(&Envelope::new(
            "chat",
            "control",
            None,
            Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(),
                text: "hello".into(),
                timeout_secs: None,
            }),
        ))
        .await
        .unwrap();
    let prompt: serde_json::Value =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    drop(client);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store
                .list_audit()
                .unwrap()
                .iter()
                .any(|e| e.actor == "control:control" && e.action == "brain.ask")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("disconnected ask must be audited");
    server.shutdown().await;
}

#[tokio::test]
async fn control_brain_new_uses_supervised_client_and_audits() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut control) = chat_fixture().await;
        let mut old = second_control_with_minor(&tmp, &store, &server, 7).await;
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            for (kind, data) in [
                ("get_state", json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})),
                ("new_session", json!({"cancelled":false})),
                ("get_state", json!({"sessionId":"opaque-new-id","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})),
            ] {
                let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(request["type"], kind);
                w.write_all(format!("{}\n", json!({"type":"response","id":request["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
            }
        });
        control.send(&Envelope::new("brain-new", "control", None, Message::ControlBrainNew(nova_proto::ControlBrainNew {}))).await.unwrap();
        let Event::Message(push) = next_reply(&mut control).await else { panic!("expected change") };
        let Message::ControlConversationChanged(change) = push.message else { panic!("expected change") };
        assert_eq!(change.id, "opaque-new-id");
        assert!(change.messages.is_empty());
        assert_eq!(change.origin.as_deref(), Some("control"));
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected reply") };
        assert_eq!(reply.r#ref.as_deref(), Some("brain-new"));
        let Message::ControlBrainResult(result) = reply.message else { panic!("expected brain result") };
        assert_eq!(result.result, json!({"id":"opaque-new-id"}));
        assert!(tokio::time::timeout(Duration::from_millis(300), async {
            loop { if let Event::Message(e) = old.next().await.unwrap() { if matches!(e.message, Message::ControlConversationChanged(_)) { break; } } }
        }).await.is_err(), "minor 7 peer received conversation change");
        fake_task.await.unwrap();
        let audit = store.list_audit().unwrap();
        let entry = audit.iter().find(|e| e.actor == "control:control" && e.action == "brain.conversation.new").unwrap();
        assert_eq!(entry.outcome, "ok");
        assert!(!entry.params_json.contains("opaque-new-id"));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn control_brain_list_and_switch_roundtrip() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut control) = chat_fixture().await;
        let mut peer = second_control(&tmp, &store, &server).await;
        let root = tempfile::tempdir().unwrap();
        let sessions = root.path().join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        for n in 0..12 {
            let id = format!("session{n:02}");
            std::fs::write(sessions.join(format!("2026-12-16T12-00-00-000Z_{id}.jsonl")), format!("{{\"type\":\"session\",\"id\":\"{id}\"}}\n{{\"private\":\"transcript\"}}\n")).unwrap();
        }
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_with_sessions_for_test(nova_core::brain::client::BrainClient::new(r, w), sessions.clone());
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let mut cursor = None;
        let mut ids = Vec::new();
        for page in 0..2 {
            let request_id = format!("list-{page}");
            control.send(&Envelope::new(&request_id, "control", None, Message::ControlBrainList(nova_proto::ControlBrainList { cursor: cursor.take() }))).await.unwrap();
            let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected reply") };
            assert_eq!(reply.r#ref.as_deref(), Some(request_id.as_str()));
            let Message::ControlBrainResult(result) = reply.message else { panic!("expected list result: {:?}", reply.message) };
            let items = result.result["items"].as_array().unwrap();
            assert_eq!(items.len(), if page == 0 { 10 } else { 2 });
            ids.extend(items.iter().map(|item| item["id"].as_str().unwrap().to_owned()));
            assert!(!result.result.to_string().contains("transcript"));
            assert!(!result.result.to_string().contains(root.path().to_str().unwrap()));
            cursor = result.result["next_cursor"].as_str().map(str::to_owned);
            assert_eq!(cursor.is_some(), page == 0);
        }
        ids.sort(); ids.dedup(); assert_eq!(ids.len(), 12);
        assert!(tokio::time::timeout(Duration::from_millis(100), lines.next_line()).await.is_err(), "listing uses inventory, not RPC");
        peer.send(&Envelope::new("held-switch-turn", "control-b", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "held-switch-turn".into(), timeout_secs: None }))).await.unwrap();
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(prompt["type"], "prompt");
        w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        control.send(&Envelope::new("switch", "control", None, Message::ControlBrainSwitch(nova_proto::ControlBrainSwitch { id: "session01".into() }))).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), next_reply(&mut control)).await.is_err(), "switch replied before the active turn completed");
        assert!(tokio::time::timeout(Duration::from_millis(100), lines.next_line()).await.is_err(), "switch reached the brain before the turn completed");
        w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
        let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
        let messages: Vec<Value> = (0..20).map(|i| {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            let text = if i == 19 { "é".repeat(1024) } else { format!("private-switch-body-{i}") };
            json!({"role":role,"text":text})
        }).collect();
        let native_messages: Vec<Value> = messages.iter().map(|message| json!({
            "role":message["role"], "content":[{"type":"text","text":message["text"]}]
        })).collect();
        for (kind, data) in [
            ("get_state", json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})),
            ("switch_session", json!({"cancelled":false})),
            ("get_state", json!({"sessionId":"session01","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})),
            ("get_messages", json!({"messages":native_messages})),
        ] {
            let request: Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.expect("switch RPC timed out").unwrap().unwrap()).unwrap();
            assert_eq!(request["type"], kind);
            if kind == "switch_session" { assert_eq!(request["sessionPath"], sessions.join("2026-12-16T12-00-00-000Z_session01.jsonl").to_str().unwrap()); }
            w.write_all(format!("{}\n", json!({"type":"response","id":request["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
        }
        let Event::Message(push) = next_reply(&mut control).await else { panic!("expected change") };
        let Message::ControlConversationChanged(change) = push.message else { panic!("expected change") };
        assert_eq!(change.id, "session01");
        assert_eq!(change.messages, messages);
        assert_eq!(change.origin.as_deref(), Some("control"));
        loop {
            let Event::Message(push) = next_reply(&mut peer).await else { continue };
            if let Message::ControlConversationChanged(change) = push.message {
                assert_eq!(change.id, "session01");
                assert_eq!(change.messages, messages);
                assert_eq!(change.origin.as_deref(), Some("control"));
                break;
            }
        }
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected switch reply") };
        assert_eq!(reply.r#ref.as_deref(), Some("switch"));
        let Message::ControlBrainResult(result) = reply.message else { panic!("expected switch result") };
        assert_eq!(result.result, json!({"id":"session01", "messages":messages}));
        let returned = result.result["messages"].as_array().unwrap();
        assert_eq!(returned.len(), 20);
        assert!(returned.iter().all(|message| message["text"].as_str().unwrap().len() <= 2048));
        assert_eq!(returned[19]["text"].as_str().unwrap().len(), 2048);
        let audit = store.list_audit().unwrap();
        assert!(!format!("{audit:?}").contains("private-switch-body"));
        assert!(!format!("{audit:?}").contains(&"é".repeat(1024)));
        for action in ["brain.conversation.list", "brain.conversation.switch"] {
            let entry = audit.iter().find(|e| e.actor == "control:control" && e.action == action).unwrap();
            assert_eq!(entry.outcome, "ok");
            assert!(!entry.params_json.contains("session01"));
            assert!(!entry.params_json.contains(root.path().to_str().unwrap()));
        }
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn control_conversation_history_including_during_turn() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, _store, server, mut control) = chat_fixture().await;
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        for (request_id, last_turn_id) in [("history-before", 0), ("history-during", 1)] {
            if last_turn_id == 1 {
                send_turn(&mut control, "hello", None).await;
                assert_eq!(turn_event(&mut control, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
                let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(prompt["type"], "prompt");
                w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
            }
            control.send(&Envelope::new(request_id, "control", None, Message::ControlConversationHistory(nova_proto::ControlConversationHistory {}))).await.unwrap();
            for (kind, data) in [
                ("get_state", json!({"sessionId":"active-id","isStreaming":last_turn_id == 1})),
                ("get_messages", json!({"messages":[{"role":"user","content":[{"type":"text","text":"hello"}]},{"role":"assistant","content":[{"type":"text","text":"reply"}]}]})),
            ] {
                let request: Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
                assert_eq!(request["type"], kind);
                w.write_all(format!("{}\n", json!({"type":"response","id":request["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
            }
            loop {
                let Event::Message(reply) = next_reply(&mut control).await else { continue };
                if reply.r#ref.as_deref() != Some(request_id) { continue; }
                let Message::ControlConversationHistoryResult(result) = reply.message else { panic!("expected history: {:?}", reply.message) };
                assert_eq!(result.id, "active-id");
                assert_eq!(result.messages, vec![json!({"role":"user","text":"hello"}), json!({"role":"assistant","text":"reply"})]);
                assert_eq!(result.last_turn_id, last_turn_id);
                assert_eq!(serde_json::to_value(&result).unwrap().get("running_turn_id").and_then(Value::as_u64), (last_turn_id == 1).then_some(1));
                break;
            }
        }
        for rejected in ["get_state", "get_messages"] {
            let id = format!("history-rejected-{rejected}");
            control.send(&Envelope::new(&id, "control", None, Message::ControlConversationHistory(nova_proto::ControlConversationHistory {}))).await.unwrap();
            for kind in if rejected == "get_state" { vec!["get_state"] } else { vec!["get_state", "get_messages"] } {
                let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(request["type"], kind);
                let response = if kind == rejected { json!({"type":"response","id":request["id"],"success":false,"error":"private failure"}) }
                    else { json!({"type":"response","id":request["id"],"success":true,"data":{"sessionId":"active-id"}}) };
                w.write_all(format!("{response}\n").as_bytes()).await.unwrap();
            }
            loop {
                let Event::Message(reply) = next_reply(&mut control).await else { continue };
                if reply.r#ref.as_deref() != Some(&id) { continue; }
                assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Busy, ref message, .. }) if message == "brain is busy"));
                break;
            }
        }
        w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
        drop(w);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn control_brain_list_during_foreign_turn() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, _store, server, mut control) = chat_fixture().await;
        let root = tempfile::tempdir().unwrap();
        let sessions = root.path().join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::write(sessions.join("2026-12-16T12-00-00-000Z_session01.jsonl"), "{\"type\":\"session\",\"id\":\"session01\"}\n").unwrap();
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        let brain = nova_core::brain::client::BrainClient::new(r, w);
        server.set_brain_with_sessions_for_test(brain.clone(), sessions);
        let run = tokio::spawn(async move { brain.command(json!({"type":"prompt","message":"foreign"})).await });
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(prompt["type"], "prompt");
        w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        run.await.unwrap().unwrap();
        control.send(&Envelope::new("list-busy", "control", None, Message::ControlBrainList(nova_proto::ControlBrainList { cursor: None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
        assert_eq!(reply.r#ref.as_deref(), Some("list-busy"));
        let Message::ControlBrainResult(result) = reply.message else { panic!("expected list result: {:?}", reply.message) };
        assert_eq!(result.result["items"].as_array().unwrap().len(), 1);
        assert_eq!(result.result["items"][0]["id"], "session01");
        assert!(tokio::time::timeout(Duration::from_millis(100), lines.next_line()).await.is_err());
        w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn control_brain_refuses_invalid_and_unavailable() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, mut control) = chat_fixture().await;
        control.send(&Envelope::new("offline", "control", None, Message::ControlBrainNew(nova_proto::ControlBrainNew {}))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected offline") };
        assert_eq!(reply.r#ref.as_deref(), Some("offline"));
        assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Offline, .. })));
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let invalid = nova_proto::decode_frame(&json!({"v":1,"id":"invalid","node":"control","type":"control.brain.switch","payload":{"id":""}}).to_string()).unwrap();
        control.send(&invalid).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected invalid") };
        assert_eq!(reply.r#ref.as_deref(), Some("invalid"));
        assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Invalid, .. })));
        let critical = nova_proto::decode_frame(&json!({"v":1,"id":"critical","node":"control","type":"control.brain.new","crit":["future"],"payload":{}}).to_string()).unwrap();
        control.send(&critical).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected unsupported") };
        assert_eq!(reply.r#ref.as_deref(), Some("critical"));
        assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, .. })));
        assert!(tokio::time::timeout(Duration::from_millis(100), lines.next_line()).await.is_err());
        control.send(&Envelope::new("busy-brain", "control", None, Message::ControlBrainNew(nova_proto::ControlBrainNew {}))).await.unwrap();
        let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["type"], "get_state");
        w.write_all(format!("{}\n", json!({"type":"response","id":request["id"],"success":true,"data":{"isStreaming":true,"isCompacting":false,"autoCompactionEnabled":true}})).as_bytes()).await.unwrap();
        let next = tokio::select! {
            reply = next_reply(&mut control) => panic!("operation must not be refused: {reply:?}"),
            line = lines.next_line() => line.unwrap().unwrap(),
        };
        let request: Value = serde_json::from_str(&next).unwrap();
        assert_eq!(request["type"], "get_state");
        w.write_all(format!("{}\n", json!({"type":"response","id":request["id"],"success":true,"data":{"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}})).as_bytes()).await.unwrap();
        let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["type"], "new_session");
        w.write_all(format!("{}\n", json!({"type":"response","id":request["id"],"success":true,"data":{"cancelled":false}})).as_bytes()).await.unwrap();
        let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["type"], "get_state");
        w.write_all(format!("{}\n", json!({"type":"response","id":request["id"],"success":true,"data":{"sessionId":"new-id","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}})).as_bytes()).await.unwrap();
        let Event::Message(push) = next_reply(&mut control).await else { panic!("expected change") };
        assert!(matches!(push.message, Message::ControlConversationChanged(_)));
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected result") };
        assert_eq!(reply.r#ref.as_deref(), Some("busy-brain"));
        assert!(matches!(reply.message, Message::ControlBrainResult(_)));
        let audit = store.list_audit().unwrap();
        assert_eq!(audit.iter().filter(|e| e.action == "brain.conversation.new" && e.outcome == "error").count(), 1);
        control.send(&Envelope::new("attention-preserved", "control", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected attention result") };
        assert_eq!(reply.r#ref.as_deref(), Some("attention-preserved"));
        assert!(matches!(reply.message, Message::ControlAttentionListResult(_)));
        server.shutdown().await;
    }).await.unwrap();
}

async fn second_control(
    tmp: &tempfile::TempDir,
    store: &Store,
    server: &serve::ServeHandle,
) -> nova_link::Session {
    second_control_with_minor(tmp, store, server, nova_proto::PROTOCOL_MINOR).await
}

async fn second_control_with_minor(
    tmp: &tempfile::TempDir,
    store: &Store,
    server: &serve::ServeHandle,
    minor: u64,
) -> nova_link::Session {
    named_control_with_minor(tmp, store, server, "control-b", minor).await
}

async fn named_control_with_minor(
    tmp: &tempfile::TempDir,
    store: &Store,
    server: &serve::ServeHandle,
    id: &str,
    minor: u64,
) -> nova_link::Session {
    named_control_connect(tmp, store, server, id, minor, true, "linux").await
}

async fn named_control_connect(
    tmp: &tempfile::TempDir,
    store: &Store,
    server: &serve::ServeHandle,
    id: &str,
    minor: u64,
    ready: bool,
    os: &str,
) -> nova_link::Session {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca
        .issue_client(
            &key.csr_der().unwrap(),
            id,
            nova_pki::Role::Control,
            now,
        )
        .unwrap();
    store
        .insert_node(&Node {
            id: id.into(),
            display_name: id.into(),
            parent_id: None,
            os: os.into(),

            user: "u".into(),
            host: "h".into(),
            fingerprint: key.spki_fingerprint(),
            role: Role::Control,
            status: NodeStatus::Offline,
            bound_at: now,
            last_seen: None,
            client_version: None,
            inventory_json: None,
        })
        .unwrap();
    store
        .insert_certificate(&Certificate {
            serial: cert.serial.clone(),
            node_id: id.into(),
            role: Role::Control,
            fingerprint: key.spki_fingerprint(),
            bundle_sent_at: Some(now),
            not_before: cert.not_before,
            not_after: cert.not_after,
            revoked_at: None,
            revoke_reason: None,
        })
        .unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(
        server.local_addr.to_string(),
        "127.0.0.1",
        Arc::new(tls),
        nova_link::Config::new(id),
    );
    let hello = Hello {
        node_id: id.into(),
        client_version: "1".into(),
        protocol_version: 1,
        os: os.into(),
        child_nodes: vec![],
        protocol_minor: minor,
        app: Some("control".into()),
        capabilities: Some(Capabilities {
            audio_out: Some(nova_proto::AudioOut {
                codecs: vec!["pcm16".into()], sample_rates: vec![16000], channels: 1,
            }),
            ..Default::default()
        }),
    };
    let (mut client, _) = dial.connect(&hello, Some(1)).await.unwrap();
    if !ready {
        return client;
    }
    client
        .send(&Envelope::new(
            "ready",
            id,
            None,
            Message::ControlAttentionList(ControlAttentionList { all: None }),
        ))
        .await
        .unwrap();
    loop {
        let Event::Message(reply) = client.next().await.unwrap() else { continue };
        if matches!(reply.message, Message::ControlAttentionListResult(_)) {
            break;
        }
        assert!(matches!(reply.message, Message::ControlQuietChanged(_)));
    }
    client
}

#[tokio::test]
async fn attention_list_excludes_notices_and_counts_finished() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, mut control, _node) = session_fixture().await;
        for (index, kind) in ["needs_you", "finished", "notice", "failed"].into_iter().enumerate() {
            store.upsert_attention(&nova_core::storage::Attention { question: None,
                id: 0, node: "node".into(), session: format!("s{index}"), kind: kind.into(),
                title: "title".into(), cwd: "/".into(), detail: Some("detail".into()),
                question_id: None, options: None, since: 1, created_at: 1, updated_at: 1,
                resolved_at: None, resolution: None,
            }).unwrap();
        }
        control.send(&Envelope::new("filtered", "control", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
        let Message::ControlAttentionListResult(list) = reply.message else { panic!("expected list result") };
        assert_eq!(list.items.len(), 3);
        assert!(list.items.iter().all(|i| matches!(i.kind.as_str(), "needs_you" | "finished" | "failed")));
        assert_eq!(list.counts.attention, 3);
        assert_eq!(list.counts.notice, 0);
        assert_eq!(list.counts.failed, 1);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn dismissed_failure_is_not_recreated_by_same_since() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let (_tmp, store, server, mut control, mut node) = session_fixture().await;
        let event = |since| Envelope::new("failure", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None,
            session:"s".into(), kind:nova_proto::AttentionKind::Failed, title:"task".into(), cwd:"/tmp".into(), since,
            detail:Some("task falló".into()), question_id:None, options:None, update_only:false,
        }));
        node.send(&event(42)).await.unwrap();
        let _ = control.next().await.unwrap();
        let item = store.list_attention(true).unwrap().pop().unwrap();
        control.send(&Envelope::new("dismiss", "control", None, Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve { attention_id:item.id, note:None, dismiss:Some(true) }))).await.unwrap();
        loop { if let Event::Message(e) = control.next().await.unwrap() { if e.r#ref.as_deref() == Some("dismiss") { break; } } }
        let audit_count = store.list_audit().unwrap().len();
        node.send(&event(42)).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), control.next()).await.is_err());
        assert!(store.list_attention(true).unwrap().is_empty());
        assert_eq!(store.list_audit().unwrap().len(), audit_count);
        node.send(&event(43)).await.unwrap();
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { panic!("expected push") };
        assert!(matches!(push.message, Message::ControlAttentionChanged(c) if c.counts.failed == 1));
        assert_eq!(store.list_attention(true).unwrap()[0].since, 43);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn finished_summary_enriches_in_place_without_reopening_dismissed() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let (_tmp, store, server, mut control, mut node) = session_fixture().await;
        let make = |detail: &str, update_only| {
            let mut env = Envelope::new("event", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None,
                session:"done".into(), kind:nova_proto::AttentionKind::Finished, title:"task".into(), cwd:"/tmp".into(), since:42,
                detail:Some(detail.into()), question_id:None, options:None, update_only,
            }));
            if update_only { env.crit = Some(vec!["update_only".into()]); }
            env
        };
        node.send(&make("task terminó", false)).await.unwrap();
        let _ = control.next().await.unwrap();
        let item = store.list_attention(true).unwrap().pop().unwrap();
        node.send(&Envelope::new("removed", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None,
            session:"done".into(), kind:nova_proto::AttentionKind::Cleared, title:"task".into(), cwd:"/tmp".into(), since:42,
            detail:None, question_id:None, options:None, update_only:false,
        }))).await.unwrap();
        // Clear only withdraws questions: a finished fallback must stay stored.
        assert!(tokio::time::timeout(Duration::from_millis(100), control.next()).await.is_err());
        assert_eq!(store.get_attention(item.id).unwrap().detail.as_deref(), Some("task terminó"));
        assert!(store.get_attention(item.id).unwrap().resolved_at.is_none());
        node.send(&make("final report", true)).await.unwrap();
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { panic!("expected push") };
        assert!(matches!(push.message, Message::ControlAttentionChanged(_)));
        control.send(&Envelope::new("list-summary", "control", None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
        assert!(matches!(reply.message, Message::ControlAttentionListResult(list) if list.items.iter().any(|i| i.id == item.id && i.detail.as_deref() == Some("final report"))));
        control.send(&Envelope::new("dismiss", "control", None, Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve { attention_id:item.id, note:None, dismiss:Some(true) }))).await.unwrap();
        loop { if let Event::Message(e) = control.next().await.unwrap() { if e.r#ref.as_deref() == Some("dismiss") { break; } } }
        node.send(&make("late report", true)).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), control.next()).await.is_err());
        assert!(store.list_attention(true).unwrap().is_empty());
        assert_eq!(store.get_attention(item.id).unwrap().detail.as_deref(), Some("final report"));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn attention_changes_push_to_online_controls() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut a, mut node) = session_fixture().await;
        let mut b = second_control(&tmp, &store, &server).await;
        node.send(&Envelope::new("clear-empty", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session: "missing".into(), kind: nova_proto::AttentionKind::Cleared, title: "".into(), cwd: "/tmp".into(), since: 42, detail: None, question_id: None, options: None, update_only: false }))).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(200), b.next()).await.is_err(), "clearing nothing must not push");
        node.send(&Envelope::new("event", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session: "s".into(), kind: nova_proto::AttentionKind::NeedsYou, title: "question".into(), cwd: "/tmp".into(), since: 42, detail: None, question_id: None, options: None, update_only: false }))).await.unwrap();
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(2), b.next()).await.expect("node event push").unwrap() else { panic!("expected push") };
        let Message::ControlAttentionChanged(changed) = push.message else { panic!("expected changed") };
        assert_eq!(changed.counts.needs_you, 1);
        assert_eq!(changed.counts.attention, 1);
        let item = store.list_attention(true).unwrap().pop().unwrap();
        a.send(&Envelope::new("resolve-push", "control", None, Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve { attention_id: item.id, note: None, dismiss: None }))).await.unwrap();
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(2), b.next()).await.expect("control resolve push").unwrap() else { panic!("expected push") };
        let Message::ControlAttentionChanged(changed) = push.message else { panic!("expected changed") };
        assert_eq!(changed.counts.needs_you, 0);
        assert_eq!(changed.counts.attention, 0);
        assert_eq!(serde_json::to_value(&changed).unwrap()["resolved_ids"], serde_json::json!([item.id]));
        b.send(&Envelope::new("list-resolved", "control-b", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut b).await else { panic!("expected list") };
        assert!(matches!(reply.message, Message::ControlAttentionListResult(list) if list.items.is_empty() && list.counts.attention == 0));
        node.send(&Envelope::new("event2", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session: "s2".into(), kind: nova_proto::AttentionKind::NeedsYou, title: "question".into(), cwd: "/tmp".into(), since: 43, detail: None, question_id: None, options: None, update_only: false }))).await.unwrap();
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(2), b.next()).await.unwrap().unwrap() else { panic!("expected push") };
        let Message::ControlAttentionChanged(changed) = push.message else { panic!("expected changed") };
        assert_eq!(changed.counts.needs_you, 1);
        let item = store.list_attention(true).unwrap().pop().unwrap();
        let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        socket.write_all(format!("{}\n", serde_json::json!({"id":9,"op":"attention","action":"resolve","attention_id":item.id})).as_bytes()).await.unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(2), b.next()).await.expect("operator resolve push").unwrap() else { panic!("expected push") };
        let Message::ControlAttentionChanged(changed) = push.message else { panic!("expected changed") };
        assert_eq!(changed.counts.needs_you, 0);
        assert_eq!(changed.counts.attention, 0);
        assert_eq!(serde_json::to_value(&changed).unwrap()["resolved_ids"], serde_json::json!([item.id]));
        node.send(&Envelope::new("event3", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session: "s3".into(), kind: nova_proto::AttentionKind::NeedsYou, title: "question".into(), cwd: "/tmp".into(), since: 44, detail: None, question_id: None, options: None, update_only: false }))).await.unwrap();
        let _ = b.next().await.unwrap();
        let item = store.list_attention(true).unwrap().pop().unwrap();
        node.send(&Envelope::new("left-waiting", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session: "s3".into(), kind: nova_proto::AttentionKind::Cleared, title: "question".into(), cwd: "/tmp".into(), since: 45, detail: None, question_id: None, options: None, update_only: false }))).await.unwrap();
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(2), b.next()).await.unwrap().unwrap() else { panic!("expected push") };
        let Message::ControlAttentionChanged(changed) = push.message else { panic!("expected changed") };
        assert_eq!(serde_json::to_value(&changed).unwrap()["resolved_ids"], serde_json::json!([item.id]));
        b.send(&Envelope::new("list-cleared", "control-b", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut b).await else { panic!("expected list") };
        assert!(matches!(reply.message, Message::ControlAttentionListResult(list) if list.items.is_empty() && list.counts.attention == 0));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn approvals_direct_session_answer_refused_before_dispatch() {
    let (_tmp, store, server, mut control, mut node) = session_fixture().await;
    store.set_setting("approvals.device.control", "0").unwrap();
    let request = nova_proto::ControlSessionAnswer { node:"node".into(), request:nova_proto::SessionAnswer { following: vec![], values: None, session:"s".into(), question:"q".into(), confirmed:Some(true), value:None, cancelled:None } };
    control.send(&Envelope::new("answer-denied", "control", None, Message::ControlSessionAnswer(request))).await.unwrap();
    let reply = loop { let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), control.next()).await.unwrap().unwrap() else { continue }; if e.r#ref.as_deref() == Some("answer-denied") { break e; } };
    assert!(matches!(reply.message, Message::Error(ref error) if error.message == "Apruébalo en el móvil o en el PC"), "{reply:?}");
    assert!(tokio::time::timeout(Duration::from_millis(150), node.next()).await.is_err());
    server.shutdown().await;
}

#[tokio::test]
async fn attention_answer_by_id_routes_and_rejects_resolved() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, mut control, mut node) = session_fixture().await;
        node.send(&Envelope::new("ask", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session: "s".into(), kind: nova_proto::AttentionKind::NeedsYou, title: "session".into(), cwd: "/tmp".into(), since: 1, detail: Some("¿Cuál?".into()), question_id: Some("q".into()), options: Some(vec![" rojo ".into(), "azúl 🐈".into()]), update_only: false }))).await.unwrap();
        let _ = control.next().await.unwrap();
        let item = store.list_attention(true).unwrap().pop().unwrap();
        control.send(&Envelope::new("list-question", "control", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
        let Message::ControlAttentionListResult(list) = reply.message else { panic!("expected list result") };
        assert_eq!(list.items[0].detail.as_deref(), Some("¿Cuál?"));
        assert_eq!(list.items[0].options, Some(vec![" rojo ".into(), "azúl 🐈".into()]));
        let answer = |id: &str| nova_proto::decode_frame(&json!({"v":1,"id":id,"node":"control","type":"control.attention.answer","payload":{"attention_id":item.id,"value":"azúl 🐈"}}).to_string()).unwrap();
        control.send(&answer("answer")).await.unwrap();
        let Event::Message(read) = node.next().await.unwrap() else { panic!("expected read") };
        assert!(matches!(read.message, Message::SessionRead(ref r) if r.session == "s"));
        node.send(&Envelope::new("read-reply", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q","method":"select","title":"¿Cuál?","options":[" rojo ","azúl 🐈"]})] }))).await.unwrap();
        let Event::Message(request) = node.next().await.unwrap() else { panic!("expected answer") };
        assert_eq!(request.message.type_name(), "session.answer.verified");
        let payload = serde_json::to_value(&request.message).unwrap()["payload"].clone();
        assert_eq!((payload["session"].as_str(), payload["question"].as_str(), payload["value"].as_str()), (Some("s"), Some("q"), Some("azúl 🐈")));
        let response = nova_proto::decode_frame(&json!({"v":1,"id":"answer-reply","node":"node","ref":request.id,"type":"session.answer.verified.result","payload":{"ok":true}}).to_string()).unwrap();
        node.send(&response).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected answer result") };
        assert_eq!(reply.message.type_name(), "control.attention.answer.result");
        let before = store.get_attention(item.id).unwrap();
        assert!(before.resolved_at.is_some());
        let audit = store.list_audit().unwrap().len();
        control.send(&answer("again")).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected error") };
        assert!(matches!(reply.message, Message::Error(ref e) if e.code == nova_proto::ErrorCode::Invalid && e.message.contains("pending")));
        assert_eq!(serde_json::to_value(store.get_attention(item.id).unwrap()).unwrap(), serde_json::to_value(before).unwrap());
        assert_eq!(store.list_audit().unwrap().len(), audit);
        assert!(store.list_attention(true).unwrap().is_empty());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn unconfirmed_attention_answer_keeps_item_pending() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, mut control, mut node) = session_fixture().await;
        node.send(&Envelope::new("ask", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"s".into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since:1, detail:Some("question".into()), question_id:Some("q".into()), options:Some(vec!["yes".into()]), update_only: false }))).await.unwrap();
        let _ = control.next().await.unwrap();
        let item = store.list_attention(true).unwrap().pop().unwrap();
        let request = nova_proto::decode_frame(&json!({"v":1,"id":"answer","node":"control","type":"control.attention.answer","payload":{"attention_id":item.id,"value":"yes"}}).to_string()).unwrap();
        control.send(&request).await.unwrap();
        let Event::Message(read) = node.next().await.unwrap() else { panic!("expected read") };
        node.send(&Envelope::new("read", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q"})] }))).await.unwrap();
        let Event::Message(answer) = node.next().await.unwrap() else { panic!("expected answer") };
        assert_eq!(answer.message.type_name(), "session.answer.verified");
        let reply = nova_proto::decode_frame(&json!({"v":1,"id":"unconfirmed","node":"node","ref":answer.id,"type":"session.answer.verified.result","payload":{"ok":false}}).to_string()).unwrap();
        node.send(&reply).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected response") };
        assert!(matches!(reply.message, Message::Error(ref e) if e.message.contains("unconfirmed")));
        assert_eq!(serde_json::to_value(store.get_attention(item.id).unwrap()).unwrap(), serde_json::to_value(&item).unwrap());
        control.send(&Envelope::new("list", "control", None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
        assert!(matches!(reply.message, Message::ControlAttentionListResult(list) if list.items.len() == 1 && list.counts.attention == 1));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn failed_attention_answer_keeps_item_pending() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, mut control, mut node) = session_fixture().await;
        node.send(&Envelope::new("ask", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"s".into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since:1, detail:Some("question".into()), question_id:Some("q".into()), options:Some(vec!["yes".into()]), update_only: false }))).await.unwrap();
        let _ = control.next().await.unwrap();
        let item = store.list_attention(true).unwrap().pop().unwrap();
        let request = nova_proto::decode_frame(&json!({"v":1,"id":"answer","node":"control","type":"control.attention.answer","payload":{"attention_id":item.id,"value":"yes"}}).to_string()).unwrap();
        control.send(&request).await.unwrap();
        let Event::Message(read) = node.next().await.unwrap() else { panic!("expected read") };
        node.send(&Envelope::new("read", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q"})] }))).await.unwrap();
        let Event::Message(answer) = node.next().await.unwrap() else { panic!("expected answer") };
        assert_eq!(answer.message.type_name(), "session.answer.verified");
        node.send(&Envelope::new("failed", "node", Some(answer.id.clone()), Message::Error(nova_proto::ErrorPayload { code:nova_proto::ErrorCode::Internal, message:"answer failed".into(), r#ref:Some(answer.id) }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected error") };
        assert!(matches!(reply.message, Message::Error(ref e) if e.message == "answer failed"));
        assert_eq!(serde_json::to_value(store.get_attention(item.id).unwrap()).unwrap(), serde_json::to_value(&item).unwrap());
        control.send(&Envelope::new("list", "control", None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
        assert!(matches!(reply.message, Message::ControlAttentionListResult(list) if list.items.len() == 1 && list.counts.attention == 1));
        server.shutdown().await;
    }).await.unwrap();
}

async fn add_attention_test_node(tmp: &tempfile::TempDir, store: &Store, server: &serve::ServeHandle, id: &str, minor: u64) -> nova_link::Session {
    add_test_node(tmp, store, server, id, minor, false).await
}

async fn add_test_node(tmp: &tempfile::TempDir, store: &Store, server: &serve::ServeHandle, id: &str, minor: u64, screen: bool) -> nova_link::Session {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), id, nova_pki::Role::Node, now).unwrap();
    store.insert_node(&Node { id:id.into(), display_name:id.into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:key.spki_fingerprint(), role:Role::Node, status:NodeStatus::Offline, bound_at:now, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    store.insert_certificate(&Certificate { serial:cert.serial.clone(), node_id:id.into(), role:Role::Node, fingerprint:key.spki_fingerprint(), bundle_sent_at:Some(now), not_before:cert.not_before, not_after:cert.not_after, revoked_at:None, revoke_reason:None }).unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls), nova_link::Config::new(id));
    let hello = Hello { node_id:id.into(), client_version:"1".into(), protocol_version:1, os:"linux".into(), child_nodes:vec![], protocol_minor:minor, app:None, capabilities:screen.then(|| Capabilities { screen: Some(Default::default()), ..Default::default() }) };
    let (node, _) = dial.connect(&hello, Some(1)).await.unwrap();
    while store.get_node(id).unwrap().status != NodeStatus::Online { tokio::time::sleep(Duration::from_millis(5)).await; }
    node
}

#[tokio::test]
async fn concurrent_attention_answers_on_different_nodes_do_not_block() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut control, mut node_a) = session_fixture().await;
        let mut node_b = add_attention_test_node(&tmp, &store, &server, "node-b", nova_proto::PROTOCOL_MINOR).await;
        for (node, id) in [(&mut node_a, "node"), (&mut node_b, "node-b")] {
            node.send(&Envelope::new(format!("ask-{id}"), id, None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"s".into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since:1, detail:Some("question".into()), question_id:Some("q".into()), options:Some(vec!["yes".into()]), update_only: false }))).await.unwrap();
            let _ = control.next().await.unwrap();
        }
        let items = store.list_attention(true).unwrap();
        let a = items.iter().find(|i| i.node == "node").unwrap().id;
        let b = items.iter().find(|i| i.node == "node-b").unwrap().id;
        let answer = |req: &str, id| nova_proto::decode_frame(&json!({"v":1,"id":req,"node":"control","type":"control.attention.answer","payload":{"attention_id":id,"value":"yes"}}).to_string()).unwrap();
        control.send(&answer("a", a)).await.unwrap();
        let Event::Message(stalled) = node_a.next().await.unwrap() else { panic!("expected a read") };
        assert!(matches!(stalled.message, Message::SessionRead(_)));
        control.send(&answer("b", b)).await.unwrap();
        let Event::Message(read) = tokio::time::timeout(Duration::from_secs(2), node_b.next()).await.expect("stalled node blocked another answer").unwrap() else { panic!("expected b read") };
        assert!(matches!(read.message, Message::SessionRead(_)));
        node_b.send(&Envelope::new("read", "node-b", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q"})] }))).await.unwrap();
        let Event::Message(answer) = node_b.next().await.unwrap() else { panic!("expected b answer") };
        assert!(matches!(answer.message, Message::SessionAnswerVerified(_)));
        node_b.send(&Envelope::new("done", "node-b", Some(answer.id), Message::SessionAnswerVerifiedResult(nova_proto::SessionAnswerResult { ok:true }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected result") };
        assert_eq!(reply.r#ref.as_deref(), Some("b"));
        assert!(matches!(reply.message, Message::ControlAttentionAnswerResult(nova_proto::SessionAnswerResult { ok:true })));
        assert!(store.get_attention(a).unwrap().resolved_at.is_none());
        assert!(store.get_attention(b).unwrap().resolved_at.is_some());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn concurrent_answers_to_one_item_apply_only_once() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, mut control, mut node) = session_fixture().await;
        node.send(&Envelope::new("ask", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"s".into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since:1, detail:Some("question".into()), question_id:Some("q".into()), options:Some(vec!["yes".into()]), update_only: false }))).await.unwrap();
        let _ = control.next().await.unwrap();
        let item = store.list_attention(true).unwrap().pop().unwrap();
        let answer = |id| nova_proto::decode_frame(&json!({"v":1,"id":id,"node":"control","type":"control.attention.answer","payload":{"attention_id":item.id,"value":"yes"}}).to_string()).unwrap();
        control.send(&answer("a")).await.unwrap();
        let Event::Message(read) = node.next().await.unwrap() else { panic!("expected read") };
        control.send(&answer("b")).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err(), "duplicate read");
        node.send(&Envelope::new("read", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q"})] }))).await.unwrap();
        let Event::Message(request) = node.next().await.unwrap() else { panic!("expected answer") };
        node.send(&Envelope::new("done", "node", Some(request.id), Message::SessionAnswerVerifiedResult(nova_proto::SessionAnswerResult { ok:true }))).await.unwrap();
        let mut success = false;
        let mut rejected = false;
        for _ in 0..2 {
            let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected result") };
            match reply.message {
                Message::ControlAttentionAnswerResult(r) if r.ok && reply.r#ref.as_deref() == Some("a") => success = true,
                Message::Error(e) if e.code == nova_proto::ErrorCode::Invalid && reply.r#ref.as_deref() == Some("b") => rejected = true,
                other => panic!("unexpected: {other:?}"),
            }
        }
        assert!(success && rejected);
        assert!(store.list_attention(true).unwrap().is_empty());
        assert!(tokio::time::timeout(Duration::from_millis(100), node.next()).await.is_err(), "duplicate answer");
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn old_node_refuses_verified_answer_and_keeps_item_pending() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut control, _node) = session_fixture().await;
        let mut old = add_attention_test_node(&tmp, &store, &server, "old-node", 9).await;
        old.send(&Envelope::new("ask", "old-node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"s".into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since:1, detail:Some("question".into()), question_id:Some("q".into()), options:Some(vec!["yes".into()]), update_only: false }))).await.unwrap();
        let _ = control.next().await.unwrap();
        let item = store.list_attention(true).unwrap().pop().unwrap();
        let request = nova_proto::decode_frame(&json!({"v":1,"id":"answer","node":"control","type":"control.attention.answer","payload":{"attention_id":item.id,"value":"yes"}}).to_string()).unwrap();
        control.send(&request).await.unwrap();
        let Event::Message(read) = old.next().await.unwrap() else { panic!("expected read") };
        assert!(matches!(read.message, Message::SessionRead(_)));
        old.send(&Envelope::new("read", "old-node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q"})] }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected error") };
        assert!(matches!(reply.message, Message::Error(ref error) if error.code == nova_proto::ErrorCode::Unsupported && error.message == "verified answers require protocol minor 10"));
        assert!(tokio::time::timeout(Duration::from_millis(300), old.next()).await.is_err(), "verified answer was sent to older node");
        assert_eq!(serde_json::to_value(store.get_attention(item.id).unwrap()).unwrap(), serde_json::to_value(&item).unwrap());
        control.send(&Envelope::new("list", "control", None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
        assert!(matches!(reply.message, Message::ControlAttentionListResult(list) if list.items.len() == 1 && list.counts.attention == 1));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn attention_question_delivery_and_multi_validation() {
    use serde_json::json;
    async fn next_node_message(node: &mut nova_link::Session, step: &str) -> Event {
        tokio::time::timeout(Duration::from_secs(5), async { loop {
            let event = node.next().await.unwrap();
            if !matches!(&event, Event::Message(envelope) if matches!(envelope.message, Message::Heartbeat(_))) {
                return event;
            }
        }}).await.unwrap_or_else(|_| panic!("timed out waiting for {step}"))
    }
    let (tmp, store, server, mut modern, mut node) = session_fixture().await;
    let mut old = second_control_with_minor(&tmp, &store, &server, 18).await;
    store.set_setting("approvals.device.control-b", "1").unwrap();
    for (control, origin, ready) in [(&mut modern, "control", "ready-1"), (&mut old, "control-b", "ready-2")] {
        control.send(&Envelope::new(ready, origin, None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async { loop {
            if let Event::Message(reply) = next_reply(control).await {
                if reply.r#ref.as_deref() == Some(ready) { assert!(matches!(reply.message, Message::ControlAttentionListResult(_)), "unexpected ready reply: {:?}", reply.message); break; }
            }
        }}).await.expect("ready list");
    }
    let event = nova_proto::decode_frame(&json!({"v":1,"id":"ask","node":"node","type":"attention.event","payload":{"session":"s","kind":"needs_you","title":"question","cwd":"/tmp","since":1,"question_id":"q","options":["a","b"],"question":{"multi":true,"free_text":true,"descriptions":[null,null],"checked":[false,false]}}}).to_string()).unwrap();
    node.send(&event).await.unwrap();
    for (control, origin, list_id, expected) in [(&mut modern, "control", "list-1", true), (&mut old, "control-b", "list-2", false)] {
        tokio::time::timeout(Duration::from_secs(5), async { loop {
            if let Event::Message(push) = control.next().await.unwrap() {
                if matches!(push.message, Message::ControlAttentionChanged(_)) { break; }
            }
        }}).await.expect("expected attention change");
        control.send(&Envelope::new(list_id, origin, None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        let Event::Message(reply) = next_reply(control).await else { panic!("expected list") };
        let Message::ControlAttentionListResult(list) = reply.message else { panic!("expected list, got {:?}", reply.message) };
        assert_eq!(list.items[0].question.is_some(), expected);
    }
    let id = store.list_attention(true).unwrap()[0].id;
    for (request_id, values) in [("invalid-1", json!(["bad"])), ("invalid-2", json!(["a","a"]))] {
        let request = nova_proto::decode_frame(&json!({"v":1,"id":request_id,"node":"control","type":"control.attention.answer","payload":{"attention_id":id,"value":"","values":values}}).to_string()).unwrap();
        modern.send(&request).await.unwrap();
        let Event::Message(reply) = next_reply(&mut modern).await else { panic!("expected error") };
        assert!(matches!(reply.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Invalid && (values == json!(["a","a"]) || e.message == "Respuesta no válida para esta pregunta")));
        assert!(tokio::time::timeout(Duration::from_millis(100), next_node_message(&mut node, "unexpected message")).await.is_err());
        assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    }
    let request = nova_proto::decode_frame(&json!({"v":1,"id":"answer","node":"control","type":"control.attention.answer","payload":{"attention_id":id,"value":"extra","values":["a","b"]}}).to_string()).unwrap();
    modern.send(&request).await.unwrap();
    let Event::Message(read) = next_node_message(&mut node, "first read").await else { panic!("expected read") };
    node.send(&Envelope::new("read-1", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q"})] }))).await.unwrap();
    let Event::Message(answer) = next_node_message(&mut node, "first answer").await else { panic!("expected answer") };
    assert!(matches!(answer.message, Message::SessionAnswerVerified(ref a) if a.values == Some(vec!["a".into(), "b".into()]) && a.value.as_deref() == Some("extra")));
    node.send(&Envelope::new("error-1", "node", Some(answer.id.clone()), Message::Error(nova_proto::ErrorPayload { code:nova_proto::ErrorCode::Invalid, message:"La pregunta ha cambiado; vuelve a leerla".into(), r#ref:Some(answer.id) }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut modern).await else { panic!("expected error") };
    assert!(matches!(reply.message, Message::Error(e) if e.message == "La pregunta ha cambiado; vuelve a leerla"));
    assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    let request = nova_proto::decode_frame(&json!({"v":1,"id":"old-answer","node":"control-b","type":"control.attention.answer","payload":{"attention_id":id,"value":"a"}}).to_string()).unwrap();
    old.send(&request).await.unwrap();
    let Event::Message(read) = tokio::select! (
        event = next_node_message(&mut node, "second read") => event,
        reply = next_reply(&mut old) => panic!("old control answered before second read: {reply:?}"),
    ) else { panic!("expected read") };
    node.send(&Envelope::new("read-2", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q"})] }))).await.unwrap();
    let Event::Message(answer) = next_node_message(&mut node, "second answer").await else { panic!("expected answer") };
    assert!(matches!(answer.message, Message::SessionAnswerVerified(ref a) if a.values == Some(vec!["a".into()]) && a.value.is_none()), "unexpected answer: {:?}", answer.message);
    node.send(&Envelope::new("error-2", "node", Some(answer.id.clone()), Message::Error(nova_proto::ErrorPayload { code:nova_proto::ErrorCode::Invalid, message:"changed".into(), r#ref:Some(answer.id) }))).await.unwrap();
    let _ = next_reply(&mut old).await;
    let mut single = event.clone();
    single.id = "ask-2".into();
    if let Message::AttentionEvent(ref mut event) = single.message { event.question.as_mut().unwrap().multi = false; }
    node.send(&single).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async { loop { if store.get_attention(id).unwrap().question.as_ref().is_some_and(|q| !q.multi) { break; } tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    let request = nova_proto::decode_frame(&json!({"v":1,"id":"single-answer","node":"control","type":"control.attention.answer","payload":{"attention_id":id,"value":"","values":["b"]}}).to_string()).unwrap();
    modern.send(&request).await.unwrap();
    let Event::Message(read) = next_node_message(&mut node, "third read").await else { panic!("expected read") };
    node.send(&Envelope::new("read-3", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q"})] }))).await.unwrap();
    let Event::Message(answer) = next_node_message(&mut node, "third answer").await else { panic!("expected answer") };
    assert!(matches!(answer.message, Message::SessionAnswerVerified(ref a) if a.values.is_none() && a.value.as_deref() == Some("b")));
    node.send(&Envelope::new("done", "node", Some(answer.id), Message::SessionAnswerVerifiedResult(nova_proto::SessionAnswerResult { ok:true }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut modern).await else { panic!("expected reply") };
    assert!(matches!(reply.message, Message::ControlAttentionAnswerResult(_)));
    server.shutdown().await;
}

#[tokio::test]
async fn attention_questionnaire_round_trip() {
    use serde_json::json;
    async fn next_node_message(node: &mut nova_link::Session) -> Event {
        tokio::time::timeout(Duration::from_secs(5), async { loop {
            let event = node.next().await.unwrap();
            if !matches!(&event, Event::Message(e) if matches!(e.message, Message::Heartbeat(_))) { return event; }
        }}).await.expect("node message")
    }
    let (tmp, store, server, mut modern, mut node) = session_fixture().await;
    let mut old = second_control_with_minor(&tmp, &store, &server, 18).await;
    store.set_setting("approvals.device.control", "1").unwrap();
    store.set_setting("approvals.device.control-b", "1").unwrap();
    for (control, origin, id) in [(&mut modern, "control", "ready-modern"), (&mut old, "control-b", "ready-old")] {
        control.send(&Envelope::new(id, origin, None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        loop { if let Event::Message(reply) = next_reply(control).await { if reply.r#ref.as_deref() == Some(id) { break; } } }
    }
    let event = nova_proto::decode_frame(&json!({"v":1,"id":"questionnaire","node":"node","type":"attention.event","payload":{"session":"questionnaire-session","kind":"needs_you","title":"question","cwd":"/tmp","since":1,"question_id":"q","options":["a","b"],"question":{"multi":false,"free_text":false,"position":1,"total":3,"descriptions":[null,null],"checked":[false,false],"following":[{"options":["c","d","e"],"question":{"multi":true,"free_text":true,"descriptions":[null,null,null],"checked":[false,false,false]}},{"options":["f","g"],"question":{"multi":false,"free_text":true,"descriptions":[null,null],"checked":[false,false]}}]}}}).to_string()).unwrap();
    node.send(&event).await.unwrap();
    for (control, origin, id, modern_view) in [(&mut modern, "control", "list-modern", true), (&mut old, "control-b", "list-old", false)] {
        tokio::time::timeout(Duration::from_secs(5), async { loop {
            if let Event::Message(push) = control.next().await.unwrap() {
                if let Message::ControlAttentionChanged(change) = push.message { assert!(change.item.is_none()); break; }
            }
        }}).await.expect("attention change");
        control.send(&Envelope::new(id, origin, None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        let Event::Message(reply) = next_reply(control).await else { panic!("expected list") };
        let Message::ControlAttentionListResult(list) = reply.message else { panic!("expected list") };
        assert_eq!(list.items.len(), 1);
        if modern_view {
            let q = list.items[0].question.as_ref().unwrap();
            assert_eq!(q.following.len(), 2);
            assert_eq!(q.following[0].options, vec!["c", "d", "e"]);
            assert_eq!(q.following[1].options, vec!["f", "g"]);
        } else { assert!(list.items[0].question.is_none()); }
    }
    let id = store.list_attention(true).unwrap()[0].id;
    let following = json!([{"values":["c","e"]},{"values":[],"value":"texto"}]);
    for (request_id, value, values, answers) in [
        ("short", "", json!(["b"]), json!([{"values":["c"]}])),
        ("unknown", "", json!(["b"]), json!([{"values":["c"]},{"values":["unknown"]}])),
        ("free-first", "otra", json!([]), following.clone()),
    ] {
        let request = nova_proto::decode_frame(&json!({"v":1,"id":request_id,"node":"control","type":"control.attention.answer","payload":{"attention_id":id,"value":value,"values":values,"following":answers}}).to_string()).unwrap();
        modern.send(&request).await.unwrap();
        let Event::Message(reply) = next_reply(&mut modern).await else { panic!("expected rejection") };
        assert_eq!(reply.r#ref.as_deref(), Some(request_id));
        assert!(matches!(reply.message, Message::Error(ref e) if e.code == nova_proto::ErrorCode::Invalid), "{reply:?}");
        assert!(tokio::time::timeout(Duration::from_millis(150), next_node_message(&mut node)).await.is_err(), "rejected answer contacted node");
        assert!(store.get_attention(id).unwrap().resolved_at.is_none());
    }
    for (request_id, read_id, response_id, succeeds) in [("answer-first", "read-first", "error-first", false), ("answer-second", "read-second", "success-second", true)] {
        let request = nova_proto::decode_frame(&json!({"v":1,"id":request_id,"node":"control","type":"control.attention.answer","payload":{"attention_id":id,"value":"","values":["b"],"following":following}}).to_string()).unwrap();
        modern.send(&request).await.unwrap();
        let Event::Message(read) = next_node_message(&mut node).await else { panic!("expected read") };
        assert!(matches!(read.message, Message::SessionRead(_)));
        node.send(&Envelope::new(read_id, "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q"})] }))).await.unwrap();
        let Event::Message(answer) = next_node_message(&mut node).await else { panic!("expected answer") };
        let Message::SessionAnswerVerified(ref a) = answer.message else { panic!("expected verified answer: {:?}", answer.message) };
        assert!(a.value.as_deref() == Some("b") || a.values.as_ref() == Some(&vec!["b".into()]), "{a:?}");
        assert_eq!(serde_json::to_value(&a.following).unwrap(), following);
        let message = if succeeds { Message::SessionAnswerVerifiedResult(nova_proto::SessionAnswerResult { ok:true }) } else { Message::Error(nova_proto::ErrorPayload { code:nova_proto::ErrorCode::Invalid, message:"Se han contestado 1 de 3 preguntas; la siguiente ha cambiado y sigue pendiente.".into(), r#ref:Some(answer.id.clone()) }) };
        node.send(&Envelope::new(response_id, "node", Some(answer.id), message)).await.unwrap();
        let Event::Message(reply) = next_reply(&mut modern).await else { panic!("expected answer result") };
        assert_eq!(reply.r#ref.as_deref(), Some(request_id));
        if succeeds { assert!(matches!(reply.message, Message::ControlAttentionAnswerResult(ref r) if r.ok), "{reply:?}"); }
        else { assert!(matches!(reply.message, Message::Error(ref e) if e.message == "Se han contestado 1 de 3 preguntas; la siguiente ha cambiado y sigue pendiente."), "{reply:?}"); }
        assert_eq!(store.get_attention(id).unwrap().resolved_at.is_some(), succeeds);
    }
    let audit = store.list_audit().unwrap();
    assert!(audit.iter().any(|row| row.action == "attention.resolve"));
    for row in &audit {
        for secret in ["\"a\"", "\"b\"", "\"c\"", "\"d\"", "\"e\"", "\"f\"", "\"g\"", "texto"] {
            assert!(!row.params_json.contains(secret), "audit leaked {secret}: {}", row.params_json);
        }
    }
    server.shutdown().await;
}

#[tokio::test]
async fn attention_question_description_update_broadcasts_once() {
    use serde_json::json;
    let (_tmp, _store, server, mut control, mut node) = session_fixture().await;
    let event = nova_proto::decode_frame(&json!({"v":1,"id":"ask","node":"node","type":"attention.event","payload":{"session":"s","kind":"needs_you","title":"question","cwd":"/tmp","since":1,"question_id":"q","options":["a"],"question":{"multi":true,"free_text":false,"descriptions":[null],"checked":[false]}}}).to_string()).unwrap();
    node.send(&event).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async { loop {
        if let Event::Message(push) = control.next().await.unwrap() {
            if matches!(push.message, Message::ControlAttentionChanged(_)) { break; }
        }
    }}).await.expect("initial attention change");
    let mut updated = event.clone();
    if let Message::AttentionEvent(ref mut event) = updated.message {
        event.question.as_mut().unwrap().descriptions[0] = Some("description".into());
    }
    node.send(&updated).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async { loop {
        if let Event::Message(push) = control.next().await.unwrap() {
            if matches!(push.message, Message::ControlAttentionChanged(_)) { break; }
        }
    }}).await.expect("description update must broadcast");
    control.send(&Envelope::new("list", "control", None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
    let Message::ControlAttentionListResult(list) = reply.message else { panic!("expected list") };
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].question.as_ref().unwrap().descriptions, vec![Some("description".into())]);
    assert!(tokio::time::timeout(Duration::from_millis(200), control.next()).await.is_err(), "duplicate change");
    server.shutdown().await;
}

#[tokio::test]
async fn enrichment_heals_missing_sparse_event_without_resurrecting_cleared() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, mut control, mut node) = session_fixture().await;
        let enrich = nova_proto::decode_frame(&json!({"v":1,"id":"enrich","node":"node","type":"attention.event","crit":["update_only"],"payload":{"session":"s","kind":"needs_you","title":"session","cwd":"/tmp","since":42,"detail":"¿Cuál?","question_id":"q","options":["sí","no"],"update_only":true}}).to_string()).unwrap();
        node.send(&enrich).await.unwrap();
        let Event::Message(push) = tokio::time::timeout(Duration::from_secs(2), control.next()).await.expect("missing healed item").unwrap() else { panic!("expected change") };
        let Message::ControlAttentionChanged(change) = push.message else { panic!("expected changed") };
        assert_eq!(change.counts.attention, 1);
        assert!(change.resolved_ids.is_empty());
        control.send(&Envelope::new("list", "control", None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
        let Message::ControlAttentionListResult(list) = reply.message else { panic!("expected list result") };
        assert_eq!(list.items.len(), 1);
        let id = list.items[0].id;
        assert_eq!(list.items[0].detail.as_deref(), Some("¿Cuál?"));
        assert_eq!(list.items[0].question_id.as_deref(), Some("q"));
        assert_eq!(list.items[0].options, Some(vec!["sí".into(), "no".into()]));
        node.send(&Envelope::new("clear", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"s".into(), kind:nova_proto::AttentionKind::Cleared, title:"session".into(), cwd:"/tmp".into(), since:43, detail:None, question_id:None, options:None, update_only:false }))).await.unwrap();
        let Event::Message(push) = control.next().await.unwrap() else { panic!("expected clear") };
        assert!(matches!(push.message, Message::ControlAttentionChanged(change) if change.resolved_ids == vec![id] && change.counts.attention == 0));
        node.send(&enrich).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), control.next()).await.is_err(), "late enrichment resurrected item");
        assert!(store.list_attention(true).unwrap().is_empty());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn enriched_attention_keeps_identity_and_counts() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, mut control, mut node) = session_fixture().await;
        let event = |detail, question_id, options| Envelope::new("event", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"s".into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since:1, detail, question_id, options, update_only: false }));
        node.send(&event(None, None, None)).await.unwrap();
        let Event::Message(first) = control.next().await.unwrap() else { panic!("expected change") };
        let Message::ControlAttentionChanged(first) = first.message else { panic!("expected change") };
        assert_eq!(first.counts.attention, 1);
        let id = store.list_attention(true).unwrap()[0].id;
        let enrichment = nova_proto::decode_frame(&serde_json::json!({"v":1,"id":"enrich","node":"node","type":"attention.event","crit":["update_only"],"payload":{"session":"s","kind":"needs_you","title":"session","cwd":"/tmp","since":1,"detail":"¿Cuál?","question_id":"q","options":[" rojo ","azúl 🐈"],"update_only":true}}).to_string()).unwrap();
        node.send(&enrichment).await.unwrap();
        let Event::Message(second) = control.next().await.unwrap() else { panic!("expected change") };
        let Message::ControlAttentionChanged(second) = second.message else { panic!("expected change") };
        assert_eq!(second.counts.attention, 1);
        assert!(second.resolved_ids.is_empty());
        control.send(&Envelope::new("list", "control", None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
        let Message::ControlAttentionListResult(list) = reply.message else { panic!("expected list") };
        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].id, id);
        assert_eq!(list.items[0].detail.as_deref(), Some("¿Cuál?"));
        assert_eq!(list.items[0].question_id.as_deref(), Some("q"));
        assert_eq!(list.items[0].options, Some(vec![" rojo ".into(), "azúl 🐈".into()]));
        control.send(&Envelope::new("resolve", "control", None, Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve { attention_id:id, note:None, dismiss:None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected resolve") };
        assert!(matches!(reply.message, Message::ControlAttentionResolveResult(_)));
        node.send(&enrichment).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), async { loop { if let Event::Message(e) = control.next().await.unwrap() { if let Message::ControlAttentionChanged(c) = e.message { if c.counts.attention > 0 { break; } } } } }).await.is_err(), "late enrichment recreated the resolved item");
        control.send(&Envelope::new("list-after", "control", None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected list") };
        assert!(matches!(reply.message, Message::ControlAttentionListResult(list) if list.items.is_empty() && list.counts.attention == 0));
        let mut next = event(None, None, None);
        let Message::AttentionEvent(ref mut next_event) = next.message else { unreachable!() };
        next_event.since = 2;
        node.send(&next).await.unwrap();
        let Event::Message(reply) = control.next().await.unwrap() else { panic!("expected change") };
        assert!(matches!(reply.message, Message::ControlAttentionChanged(ref change) if change.counts.attention == 1 && change.resolved_ids.is_empty()));
        let current = store.list_attention(true).unwrap().pop().unwrap();
        assert_ne!(current.id, id);
        node.send(&enrichment).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), control.next()).await.is_err(), "stale enrichment changed a newer item");
        assert_eq!(serde_json::to_value(store.get_attention(current.id).unwrap()).unwrap(), serde_json::to_value(current).unwrap());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn attention_clear_races_answer_without_double_broadcast() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tmp, store, server, mut control, mut node) = session_fixture().await;
        let mut observer = second_control(&tmp, &store, &server).await;
        node.send(&Envelope::new("ask", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"s".into(), kind:nova_proto::AttentionKind::NeedsYou, title:"session".into(), cwd:"/tmp".into(), since:1, detail:Some("question".into()), question_id:Some("q".into()), options:Some(vec!["yes".into()]), update_only: false }))).await.unwrap();
        let _ = observer.next().await.unwrap();
        let item = store.list_attention(true).unwrap().pop().unwrap();
        let request = nova_proto::decode_frame(&json!({"v":1,"id":"answer","node":"control","type":"control.attention.answer","payload":{"attention_id":item.id,"value":"yes"}}).to_string()).unwrap();
        control.send(&request).await.unwrap();
        let Event::Message(read) = node.next().await.unwrap() else { panic!("expected read") };
        node.send(&Envelope::new("read", "node", Some(read.id), Message::SessionReadResult(nova_proto::SessionReadResult { state:"waiting".into(), seq:0, records:vec![], questions:vec![json!({"id":"q"})] }))).await.unwrap();
        let Event::Message(answer) = node.next().await.unwrap() else { panic!("expected answer") };
        assert_eq!(answer.message.type_name(), "session.answer.verified");
        node.send(&Envelope::new("clear", "node", None, Message::AttentionEvent(nova_proto::AttentionEvent { question: None, session:"s".into(), kind:nova_proto::AttentionKind::Cleared, title:"session".into(), cwd:"/tmp".into(), since:2, detail:None, question_id:None, options:None, update_only: false }))).await.unwrap();
        let Event::Message(push) = observer.next().await.unwrap() else { panic!("expected change") };
        let Message::ControlAttentionChanged(change) = push.message else { panic!("expected change") };
        assert_eq!(change.resolved_ids, vec![item.id]);
        assert_eq!(change.counts.attention, 0);
        let reply = nova_proto::decode_frame(&json!({"v":1,"id":"applied","node":"node","ref":answer.id,"type":"session.answer.verified.result","payload":{"ok":true}}).to_string()).unwrap();
        node.send(&reply).await.unwrap();
        let Event::Message(reply) = next_reply(&mut control).await else { panic!("expected reply") };
        assert!(matches!(reply.message, Message::ControlAttentionAnswerResult(nova_proto::SessionAnswerResult { ok: true })), "confirmed answer must succeed: {:?}", reply.message);
        assert!(tokio::time::timeout(Duration::from_millis(300), observer.next()).await.is_err(), "duplicate change");
        assert!(store.list_attention(true).unwrap().is_empty());
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn resolved_finished_replay_does_not_reopen_or_clear_new_question() {
    use serde_json::json;
    let (_tmp, store, server, mut control, mut node) = session_fixture().await;
    let finished = nova_proto::decode_frame(&json!({"v":1,"id":"finished","node":"node","type":"attention.event","payload":{"session":"s","kind":"finished","title":"done","cwd":"/tmp","since":42}}).to_string()).unwrap();
    node.send(&finished).await.unwrap();
    let _ = control.next().await.unwrap();
    let id = store.list_attention(true).unwrap()[0].id;
    let resolve = nova_proto::decode_frame(&json!({"v":1,"id":"resolve","node":"control","type":"control.attention.resolve","payload":{"attention_id":id}}).to_string()).unwrap();
    control.send(&resolve).await.unwrap();
    let _ = next_reply(&mut control).await;
    let question = nova_proto::decode_frame(&json!({"v":1,"id":"question","node":"node","type":"attention.event","payload":{"session":"s","kind":"needs_you","title":"question","cwd":"/tmp","since":43}}).to_string()).unwrap();
    node.send(&question).await.unwrap();
    let _ = control.next().await.unwrap();
    node.send(&finished).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let open = store.list_attention(true).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].kind, "needs_you");
    assert_eq!(store.list_attention(false).unwrap().len(), 2);
    server.shutdown().await;
}

#[tokio::test]
async fn modern_attention_is_not_replayed_to_later_legacy_control() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut modern, mut node) = session_fixture_with_idle(Duration::from_secs(2)).await;
    modern.send(&Envelope::new("presence", "control", None, Message::ControlPresence(nova_proto::ControlPresence { active: true }))).await.unwrap();
    modern.send(&Envelope::new("barrier", "control", None, Message::ControlAttentionList(nova_proto::ControlAttentionList { all: Some(false) }))).await.unwrap();
    let _ = next_reply(&mut modern).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake_task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        if let Some(line) = lines.next_line().await.unwrap() {
            let prompt: Value = serde_json::from_str(&line).unwrap();
            for event in [json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), json!({"type":"agent_settled","aborted":false})] {
                w.write_all(format!("{event}\n").as_bytes()).await.unwrap();
            }
            if let Some(line) = lines.next_line().await.unwrap() {
                let last: Value = serde_json::from_str(&line).unwrap();
                w.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"stale"}})).as_bytes()).await.unwrap();
            }
        }
    });
    let event = nova_proto::decode_frame(&json!({"v":1,"id":"attention","node":"node","type":"attention.event","payload":{"session":"s","kind":"needs_you","title":"question","cwd":"/tmp","since":42}}).to_string()).unwrap();
    node.send(&event).await.unwrap();
    let Event::Message(change) = tokio::time::timeout(Duration::from_secs(2), modern.next()).await.unwrap().unwrap() else { panic!("expected attention change") };
    assert!(matches!(change.message, Message::ControlAttentionChanged(_)));
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mut legacy = second_control_with_minor(&tmp, &store, &server, 9).await;
    let stale = tokio::time::timeout(Duration::from_secs(3), async {
        loop { if let Event::Message(env) = legacy.next().await.unwrap() { if matches!(env.message, Message::ControlChatPush(_)) { break; } } }
    }).await;
    assert!(stale.is_err(), "modern attention must not become a legacy chat backlog");
    assert_eq!(store.list_attention(true).unwrap().len(), 1, "pending item remains available via attention list");
    fake_task.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn idle_attention_produces_proactive_stream_and_core_audit() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (_tmp, store, server, mut control, mut node) =
        session_fixture_with_minor(Duration::from_secs(1), 9).await;
    let resolved = nova_proto::decode_frame(&json!({"v":1,"id":"old","node":"node","type":"attention.event","payload":{"session":"old","kind":"needs_you","title":"already handled","cwd":"/tmp","since":42}}).to_string()).unwrap();
    node.send(&resolved).await.unwrap();
    let _ = control.next().await.unwrap();
    let id = store.list_attention(true).unwrap()[0].id;
    let resolve = nova_proto::decode_frame(&json!({"v":1,"id":"resolve-old","node":"control","type":"control.attention.resolve","payload":{"attention_id":id}}).to_string()).unwrap();
    control.send(&resolve).await.unwrap();
    let Event::Message(reply) = next_reply(&mut control).await else {
        panic!("expected resolve")
    };
    assert!(matches!(
        reply.message,
        Message::ControlAttentionResolveResult(_)
    ));
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake_task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(prompt["message"].as_str().unwrap().contains("question"));
        assert!(!prompt["message"]
            .as_str()
            .unwrap()
            .contains("already handled"));
        for event in [
            json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}),
            json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hola"}}),
            json!({"type":"agent_settled","aborted":false}),
        ] {
            w.write_all(format!("{event}\n").as_bytes()).await.unwrap();
        }
        let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(
            format!(
                "{}\n",
                json!({"type":"response","id":last["id"],"success":true,"data":{"text":"hola"}})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    });
    node.send(&Envelope::new(
        "attention",
        "node",
        None,
        Message::AttentionEvent(nova_proto::AttentionEvent { question: None,
            session: "s".into(),
            kind: nova_proto::AttentionKind::NeedsYou,
            title: "question".into(),
            cwd: "/tmp".into(),
            since: 42,
            detail: None,
            question_id: Some("q-1".into()),
            options: Some(vec![" rojo ".into(), "azul 🐈".into()]), update_only: false, }),
    ))
    .await
    .unwrap();
    let second = nova_proto::decode_frame(&json!({"v":1,"id":"attention-2","node":"node","type":"attention.event","payload":{"session":"s2","kind":"needs_you","title":"second","cwd":"/tmp","since":43,"question_id":"q-2","options":["sí","no"]}}).to_string()).unwrap();
    node.send(&second).await.unwrap();
    let mut chat_id = None;
    for kind in [
        nova_proto::ControlChatPushKind::Delta,
        nova_proto::ControlChatPushKind::Final,
    ] {
        let event = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Event::Message(envelope) = control.next().await.unwrap() {
                    if matches!(envelope.message, Message::ControlChatPush(_)) {
                        break envelope;
                    }
                }
            }
        })
        .await
        .expect("proactive chat push");
        assert!(event.r#ref.is_none());
        let Message::ControlChatPush(push) = event.message else {
            unreachable!()
        };
        assert_eq!(push.kind, kind);
        assert_eq!(push.origin, nova_proto::ControlChatOrigin::Nova);
        assert_eq!(push.text.as_deref(), Some("hola"));
        if kind == nova_proto::ControlChatPushKind::Final {
            let mut asks = push.asks.expect("final carries structured asks");
            asks.sort_by(|a, b| a.session.cmp(&b.session));
            assert_eq!(asks.len(), 2);
            let stored = store.list_attention(true).unwrap();
            for ask in &asks {
                let item = stored
                    .iter()
                    .find(|item| item.session == ask.session)
                    .unwrap();
                assert_eq!(ask.attention_id, item.id);
            }
            assert_eq!((&asks[0].node, &asks[0].session, &asks[0].question_id, &asks[0].title, &asks[0].options), (&"node".into(), &"s".into(), &"q-1".into(), &"question".into(), &vec![" rojo ".into(), "azul 🐈".into()]));
            assert_eq!((&asks[1].session, &asks[1].question_id, &asks[1].options), (&"s2".into(), &"q-2".into(), &vec!["sí".into(), "no".into()]));
        } else {
            assert!(push.asks.is_none());
        }
        if let Some(id) = &chat_id {
            assert_eq!(id, &push.chat_id);
        } else {
            chat_id = Some(push.chat_id);
        }
    }
    fake_task.await.unwrap();
    assert!(store
        .list_audit()
        .unwrap()
        .iter()
        .any(|entry| entry.actor == "core"
            && entry.action == "brain.ask"
            && entry.outcome == "ok"));
    server.shutdown().await;
}

#[tokio::test]
async fn nine_simultaneous_asks_are_announced_in_ordered_batches() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (_tmp, store, server, mut control, mut node) =
        session_fixture_with_minor(Duration::from_secs(2), 9).await;
    control.send(&Envelope::new("presence", "control", None, Message::ControlPresence(nova_proto::ControlPresence { active: true }))).await.unwrap();
    control.send(&Envelope::new("list", "control", None, Message::ControlAttentionList(nova_proto::ControlAttentionList { all: Some(false) }))).await.unwrap();
    let _ = next_reply(&mut control).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake_task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let mut prompts = Vec::new();
        for _ in 0..2 {
            let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            prompts.push(prompt["message"].as_str().unwrap().to_owned());
            for event in [
                json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}),
                json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hola"}}),
                json!({"type":"agent_settled","aborted":false}),
            ] {
                w.write_all(format!("{event}\n").as_bytes()).await.unwrap();
            }
            let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"hola"}})).as_bytes()).await.unwrap();
        }
        prompts
    });
    for i in 0..9 {
        let event = nova_proto::decode_frame(&json!({"v":1,"id":format!("event-{i}"),"node":"node","type":"attention.event","payload":{"session":format!("session-{i}"),"kind":"needs_you","title":format!("title-{i}"),"cwd":"/tmp","since":i,"question_id":format!("question-{i}"),"options":["sí","no"]}}).to_string()).unwrap();
        node.send(&event).await.unwrap();
    }
    let mut batches = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while batches.len() < 2 {
            let Event::Message(envelope) = control.next().await.unwrap() else { continue };
            if let Message::ControlChatPush(push) = envelope.message {
                if push.kind == nova_proto::ControlChatPushKind::Final {
                    batches.push(push.asks.expect("final carries asks"));
                }
            }
        }
    }).await.expect("two valid final pushes");
    assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [8, 1]);
    let stored = store.list_attention(true).unwrap();
    let asks: Vec<_> = batches.into_iter().flatten().collect();
    for (i, ask) in asks.iter().enumerate() {
        assert_eq!(ask.node, "node");
        assert_eq!(ask.session, format!("session-{i}"));
        assert_eq!(ask.question_id, format!("question-{i}"));
        assert_eq!(ask.options, ["sí", "no"]);
        assert_eq!(ask.attention_id, stored.iter().find(|item| item.session == ask.session).unwrap().id);
    }
    let prompts = fake_task.await.unwrap();
    for i in 0..9 {
        assert!(prompts[usize::from(i == 8)].contains(&format!("título: title-{i};")));
        assert!(!prompts[usize::from(i != 8)].contains(&format!("título: title-{i};")));
    }
    assert!(tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            if let Event::Message(envelope) = control.next().await.unwrap() {
                if matches!(envelope.message, Message::ControlChatPush(_)) { break; }
            }
        }
    }).await.is_err(), "no duplicate announcements");
    server.shutdown().await;
}

#[tokio::test]
async fn updated_question_is_used_when_pending_item_is_announced() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, store, server, mut control, mut node) =
        session_fixture_with_minor(Duration::from_secs(2), 9).await;
    control.send(&Envelope::new("presence", "control", None, Message::ControlPresence(nova_proto::ControlPresence { active: true }))).await.unwrap();
    control.send(&Envelope::new("list", "control", None, Message::ControlAttentionList(nova_proto::ControlAttentionList { all: Some(false) }))).await.unwrap();
    let _ = next_reply(&mut control).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake_task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        for event in [
            json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}),
            json!({"type":"agent_settled","aborted":false}),
        ] { w.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
        let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"hola"}})).as_bytes()).await.unwrap();
        prompt["message"].as_str().unwrap().to_owned()
    });
    for (id, question, options) in [("first", "old-q", json!(["old"])), ("second", "new-q", json!(["sí", "no"]))] {
        let event = nova_proto::decode_frame(&json!({"v":1,"id":id,"node":"node","type":"attention.event","payload":{"session":"s","kind":"needs_you","title":"title","cwd":"/tmp","since":1,"question_id":question,"options":options}}).to_string()).unwrap();
        node.send(&event).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Event::Message(env) = control.next().await.unwrap() {
                    if matches!(env.message, Message::ControlAttentionChanged(_)) { break; }
                }
            }
        }).await.unwrap();
        if id == "first" { tokio::time::sleep(Duration::from_millis(150)).await; }
    }
    let stored = store.list_attention(true).unwrap();
    assert_eq!(stored.len(), 1);
    let push = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(env) = control.next().await.unwrap() {
                if let Message::ControlChatPush(push) = env.message {
                    if push.kind == nova_proto::ControlChatPushKind::Final { break push; }
                }
            }
        }
    }).await.unwrap();
    let asks = push.asks.unwrap();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].attention_id, stored[0].id);
    assert_eq!(asks[0].question_id, "new-q");
    assert_eq!(asks[0].options, ["sí", "no"]);
    let prompt = fake_task.await.unwrap();
    assert!(prompt.contains("pregunta: new-q"));
    assert!(!prompt.contains("old-q"));
    server.shutdown().await;
}

#[tokio::test]
async fn disconnected_ask_does_not_suppress_proactive_push() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut control, mut node) =
        session_fixture_with_idle(Duration::from_millis(100)).await;
    let mut other = second_control_with_minor(&tmp, &store, &server, 9).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake);
    let mut lines = BufReader::new(r).lines();
    let ask = nova_proto::decode_frame(&json!({"v":1,"id":"chat","node":"control","type":"control.text.input","payload":{"text":"hello"}}).to_string()).unwrap();
    control.send(&ask).await.unwrap();
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    drop(control);
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.get_node("control").unwrap().status != NodeStatus::Offline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake_task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(prompt["message"].as_str().unwrap().contains("question"));
        for event in [
            json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}),
            json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hola"}}),
        ] {
            w.write_all(format!("{event}\n").as_bytes()).await.unwrap();
        }
    });
    let event = nova_proto::decode_frame(&json!({"v":1,"id":"attention","node":"node","type":"attention.event","payload":{"session":"s","kind":"needs_you","title":"question","cwd":"/tmp","since":42}}).to_string()).unwrap();
    node.send(&event).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(e) = other.next().await.unwrap() {
                if matches!(e.message, Message::ControlChatPush(_)) {
                    break;
                }
            }
        }
    })
    .await
    .expect("proactive push after disconnect");
    fake_task.await.unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn proactive_attention_waits_for_inflight_chat() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut control, mut node) =
        session_fixture_with_minor(Duration::from_secs(1), 9).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();

    let fake_task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let mut started_tx = Some(started_tx);
        let mut finish_rx = Some(finish_rx);
        for turn in 0..2 {
            let prompt: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if turn == 0 {
                assert!(prompt["message"].as_str().unwrap().starts_with("hello\n\n[Nota interna de Nova] Ahora: "));
            } else {
                assert!(prompt["message"].as_str().unwrap().contains("question"));
            }
            w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
            if turn == 0 {
                let _ = started_tx.take().unwrap().send(());
                let _ = finish_rx.take().unwrap().await;
            }
            w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n")
                .await
                .unwrap();
            let last: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(
                format!(
                    "{}\n",
                    json!({"type":"response","id":last["id"],"success":true,"data":{"text":"ok"}})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        }
    });
    control
        .send(&Envelope::new(
            "chat",
            "control",
            None,
            Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(),
                text: "hello".into(),
                timeout_secs: None,
            }),
        ))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), started_rx)
        .await
        .unwrap()
        .unwrap();
    node.send(&Envelope::new(
        "attention",
        "node",
        None,
        Message::AttentionEvent(nova_proto::AttentionEvent { question: None,
            session: "s".into(),
            kind: nova_proto::AttentionKind::NeedsYou,
            title: "question".into(),
            cwd: "/tmp".into(),
            since: 42,
            detail: None,
            question_id: None,
            options: None, update_only: false, }),
    ))
    .await
    .unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(1500), async {
        loop {
            if let Event::Message(e) = control.next().await.unwrap() {
                if matches!(e.message, Message::ControlChatPush(_)) {
                    break;
                }
            }
        }
    })
    .await
    .is_err());
    finish_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(e) = control.next().await.unwrap() {
                if matches!(e.message, Message::ControlChatPush(_)) {
                    break;
                }
            }
        }
    })
    .await
    .expect("proactive push after chat");
    fake_task.await.unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn control_chat_streams_and_does_not_block_attention() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, store, server, mut client) = chat_fixture().await;
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert!(prompt["message"].as_str().unwrap().starts_with("hello\n\n[Nota interna de Nova] Ahora: "));
            for event in [json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), json!({"type":"tool_execution_start","toolName":"search"}), json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hel"}})] { w.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
            started_tx.send(()).unwrap();
            finish_rx.await.unwrap();
            w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
            let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"hello"}})).as_bytes()).await.unwrap();
        });
        client.send(&Envelope::new("chat", "control", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "hello".into(), timeout_secs: None }))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), started_rx).await.unwrap().unwrap();
        for (kind, text, tool) in [(nova_proto::ControlTextReplyKind::Tool, None, Some("search")), (nova_proto::ControlTextReplyKind::Delta, Some("hel"), None)] {
            let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected reply") };
            assert_eq!(reply.r#ref.as_deref(), Some("chat"));
            let Message::ControlTextReply(reply) = reply.message else { panic!("expected text reply") };
            assert_eq!(reply.r#ref, "chat");
            assert_eq!(reply.kind, kind);
            assert_eq!(reply.text.as_deref(), text);
            assert_eq!(reply.tool.as_deref(), tool);
        }
        client.send(&Envelope::new("list-chat", "control", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(2), next_reply(&mut client)).await.unwrap() else { panic!("expected list") };
        assert_eq!(reply.r#ref.as_deref(), Some("list-chat"));
        assert!(matches!(reply.message, Message::ControlAttentionListResult(_)));
        finish_tx.send(()).unwrap();
        let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected final") };
        assert_eq!(reply.r#ref.as_deref(), Some("chat"));
        let Message::ControlTextReply(reply) = reply.message else { panic!("expected text reply") };
        assert_eq!(reply.r#ref, "chat");
        assert_eq!(reply.kind, nova_proto::ControlTextReplyKind::Final);
        assert_eq!(reply.text.as_deref(), Some("hello"));
        assert_eq!(reply.aborted, Some(false));
        assert!(store.list_audit().unwrap().iter().any(|e| e.actor == "control:control" && e.action == "brain.ask" && e.outcome == "ok"));
        fake_task.await.unwrap();
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn queued_chats_report_fifo_positions() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake_task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        std::future::pending::<()>().await;
    });
    client.send(&Envelope::new("first", "control", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "first".into(), timeout_secs: None }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut queued = false;
        loop {
            if let Event::Message(envelope) = client.next().await.unwrap() {
                if let Message::ControlTurnEvent(event) = envelope.message {
                    assert_eq!(event.turn_id, 1);
                    match event.kind {
                        nova_proto::ControlTurnEventKind::Queued => queued = true,
                        nova_proto::ControlTurnEventKind::Started => { assert!(queued); break; },
                        _ => {}
                    }
                }
            }
        }
    }).await.expect("first chat must be queued before starting");
    client.send(&Envelope::new("second", "control", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "second".into(), timeout_secs: None }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Message(envelope) = client.next().await.unwrap() {
                if let Message::ControlTurnEvent(event) = envelope.message {
                    if event.kind == nova_proto::ControlTurnEventKind::Queued {
                        assert_eq!((event.turn_id, event.position), (2, Some(1)));
                        break;
                    }
                }
            }
        }
    }).await.expect("second chat must be queued");
    fake_task.abort();
    server.shutdown().await;
}

async fn send_turn(client: &mut nova_link::Session, id: &str, timeout_secs: Option<u64>) {
    client.send(&Envelope::new(id, "control", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: id.into(), timeout_secs }))).await.unwrap();
}

async fn turn_event(client: &mut nova_link::Session, kind: nova_proto::ControlTurnEventKind) -> nova_proto::ControlTurnEvent {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(envelope) = client.next().await.unwrap() {
                if let Message::ControlTurnEvent(event) = envelope.message {
                    if event.kind == kind { return event; }
                }
            }
        }
    }).await.expect("turn event")
}

#[tokio::test]
async fn conversation_ops_wait_in_turn_queue_instead_of_using_request_slots() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut control) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake);
    let mut lines = BufReader::new(r).lines();
    send_turn(&mut control, "held-turn", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(prompt["type"], "prompt");
    w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    for i in 0..5 {
        control.send(&Envelope::new(format!("op-{i}"), "control", None, Message::ControlBrainNew(nova_proto::ControlBrainNew {}))).await.unwrap();
    }
    let reply = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            if let Event::Message(envelope) = control.next().await.unwrap() {
                if envelope.r#ref.as_deref().is_some_and(|id| id.starts_with("op-")) { break envelope; }
            }
        }
    }).await;
    assert!(reply.is_err(), "queued operations must not reply while the turn runs: {reply:?}");
    w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
    let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(last["type"], "get_last_assistant_text");
    w.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    for i in 0..5 {
        for (kind, data) in [
            ("get_state", json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})),
            ("new_session", json!({"cancelled":false})),
            ("get_state", json!({"sessionId":format!("new-{i}"),"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})),
        ] {
            let request: Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
            assert_eq!(request["type"], kind);
            w.write_all(format!("{}\n", json!({"type":"response","id":request["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
        }
    }
    let mut changes = 0;
    let mut results = 0;
    tokio::time::timeout(Duration::from_secs(3), async {
        while changes < 5 || results < 5 {
            if let Event::Message(envelope) = next_reply(&mut control).await {
                match envelope.message {
                    Message::ControlConversationChanged(change) => { assert!(change.messages.is_empty()); changes += 1; },
                    Message::ControlBrainResult(_) => results += 1,
                    Message::Error(error) => panic!("queued operation failed: {error:?}"),
                    _ => {}
                }
            }
        }
    }).await.unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn queued_conversation_disconnect_and_capacity() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut a) = chat_fixture().await;
    let mut b = second_control(&tmp, &store, &server).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake);
    let mut lines = BufReader::new(r).lines();
    send_turn(&mut a, "held", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    b.send(&Envelope::new("discard", "control-b", None, Message::ControlBrainNew(nova_proto::ControlBrainNew {}))).await.unwrap();
    b.send(&Envelope::new("barrier", "control-b", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
    loop { if let Event::Message(e) = next_reply(&mut b).await { if e.r#ref.as_deref() == Some("barrier") { break; } } }
    drop(b);
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.get_node("control-b").unwrap().status != NodeStatus::Offline { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
    let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(last["type"], "get_last_assistant_text");
    w.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    loop { if let Event::Message(e) = next_reply(&mut a).await { if matches!(e.message, Message::ControlTextReply(nova_proto::ControlTextReply { kind: nova_proto::ControlTextReplyKind::Final, .. })) { break; } } }
    assert!(tokio::time::timeout(Duration::from_millis(200), lines.next_line()).await.is_err(), "disconnected operation reached the brain");
    assert!(tokio::time::timeout(Duration::from_millis(200), next_reply(&mut a)).await.is_err(), "disconnected operation broadcast a change");
    assert!(!store.list_audit().unwrap().iter().any(|e| e.actor == "control:control-b" && e.action == "brain.conversation.new"));
    send_turn(&mut a, "held-again", None).await;
    let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    for i in 0..33 {
        a.send(&Envelope::new(format!("cap-{i}"), "control", None, Message::ControlBrainNew(nova_proto::ControlBrainNew {}))).await.unwrap();
    }
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut a)).await.unwrap() else { panic!("expected busy") };
    assert_eq!(reply.r#ref.as_deref(), Some("cap-32"));
    assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Busy, .. })));
    drop(a);
    server.shutdown().await;
}

#[tokio::test]
async fn accepted_user_event_is_correlated_only_for_origin() {
    let (tmp, store, server, mut origin) = chat_fixture().await;
    let mut peer = second_control(&tmp, &store, &server).await;
    send_turn(&mut origin, "request-id", None).await;
    for (client, expected) in [(&mut origin, Some("request-id")), (&mut peer, None)] {
        let envelope = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Event::Message(envelope) = client.next().await.unwrap() {
                    if matches!(&envelope.message, Message::ControlTurnEvent(event) if event.kind == nova_proto::ControlTurnEventKind::User) { break envelope; }
                }
            }
        }).await.unwrap();
        assert_eq!(envelope.r#ref.as_deref(), expected);
    }
    server.shutdown().await;
}

#[tokio::test]
async fn other_control_receives_accepted_user_turn() {
    use nova_proto::ControlTurnEventKind::User;
    let (tmp, store, server, mut a) = chat_fixture().await;
    let mut b = second_control(&tmp, &store, &server).await;
    send_turn(&mut a, "shared-input", None).await;
    let event = turn_event(&mut b, User).await;
    assert_eq!(event.turn_id, 1);
    assert_eq!(event.origin, "control");
    assert_eq!(event.text.as_deref(), Some("shared-input"));
    server.shutdown().await;
}

#[tokio::test]
async fn shared_streams_and_fifo_reach_both_controls() {
    use nova_proto::ControlTurnEventKind::{Queued, User, Started};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut a) = chat_fixture().await;
    let mut b = second_control(&tmp, &store, &server).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (release, wait) = tokio::sync::oneshot::channel();
    let fake_task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let mut wait = Some(wait);
        for (index, text) in ["first", "second"].into_iter().enumerate() {
            let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert!(prompt["message"].as_str().unwrap().starts_with(&format!("{text}\n\n[Nota interna de Nova] Ahora: ")));
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
            if index == 0 { wait.take().unwrap().await.unwrap(); }
            for event in [serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":text}}), serde_json::json!({"type":"agent_settled","aborted":false})] { w.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
            let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":text}})).as_bytes()).await.unwrap();
        }
    });
    send_turn(&mut a, "first", None).await;
    for client in [&mut a, &mut b] {
        let q = turn_event(client, Queued).await; assert_eq!((q.turn_id, q.origin.as_str()), (1, "control"));
        let u = turn_event(client, User).await; assert_eq!((u.turn_id, u.origin.as_str(), u.text.as_deref()), (1, "control", Some("first")));
        let s = turn_event(client, Started).await; assert_eq!((s.turn_id, s.origin.as_str()), (1, "control"));
    }
    b.send(&Envelope::new("second", "control-b", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "second".into(), timeout_secs: None }))).await.unwrap();
    for client in [&mut a, &mut b] {
        let q = turn_event(client, Queued).await; assert_eq!((q.turn_id, q.origin.as_str()), (2, "control-b"));
        let u = turn_event(client, User).await; assert_eq!((u.turn_id, u.origin.as_str(), u.text.as_deref()), (2, "control-b", Some("second")));
    }
    release.send(()).unwrap();
    async fn collect(client: &mut nova_link::Session, own: u64) {
        use nova_proto::ControlTurnEventKind::{Started, Delta, Final};
        let mut events = Vec::new(); let mut replies = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while events.len() < 5 || !replies.iter().any(|(id, kind)| *id == own && *kind == nova_proto::ControlTextReplyKind::Final) {
                if let Event::Message(envelope) = client.next().await.unwrap() {
                    match envelope.message {
                        Message::ControlTurnEvent(event) if matches!(event.kind, Started | Delta | Final) => {
                            let expected = if event.turn_id == 1 { "control" } else { "control-b" };
                            assert_eq!(event.origin, expected);
                            if matches!(event.kind, Delta | Final) { assert_eq!(event.text.as_deref(), Some(if event.turn_id == 1 { "first" } else { "second" })); }
                            events.push((event.turn_id, event.kind));
                        }
                        Message::ControlTextReply(reply) => replies.push((reply.turn_id.unwrap(), reply.kind)),
                        _ => {}
                    }
                }
            }
        }).await.unwrap();
        assert_eq!(events, vec![(1, Delta), (1, Final), (2, Started), (2, Delta), (2, Final)]);
        assert!(replies.contains(&(own, nova_proto::ControlTextReplyKind::Delta)));
    }
    tokio::join!(collect(&mut a, 1), collect(&mut b, 2));
    fake_task.await.unwrap(); server.shutdown().await;
}

#[tokio::test]
async fn minor_seven_peer_gets_no_shared_events() {
    let (tmp, store, server, mut a) = chat_fixture().await;
    let mut b = second_control_with_minor(&tmp, &store, &server, 7).await;
    send_turn(&mut a, "first", None).await;
    let event = turn_event(&mut a, nova_proto::ControlTurnEventKind::User).await;
    assert_eq!((event.turn_id, event.text.as_deref()), (1, Some("first")));
    assert!(tokio::time::timeout(Duration::from_millis(300), async {
        loop { if let Event::Message(e) = b.next().await.unwrap() { if matches!(e.message, Message::ControlTurnEvent(_)) { break; } } }
    }).await.is_err(), "minor 7 peer received a turn event");
    server.shutdown().await;
}

#[tokio::test]
async fn peer_disconnect_mid_turn_does_not_affect_origin() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut a) = chat_fixture().await;
    let mut b = second_control(&tmp, &store, &server).await;
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (release, wait) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        wait.await.unwrap();
        w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
        let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
    });
    send_turn(&mut a, "first", None).await;
    assert_eq!(turn_event(&mut b, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    drop(b); release.send(()).unwrap();
    let Event::Message(e) = tokio::time::timeout(Duration::from_secs(5), next_reply(&mut a)).await.unwrap() else { panic!("expected reply") };
    assert!(matches!(e.message, Message::ControlTextReply(nova_proto::ControlTextReply { turn_id: Some(1), kind: nova_proto::ControlTextReplyKind::Final, text: Some(text), .. }) if text == "done"));
    task.await.unwrap(); server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn unavailable_conversations_report_brain_status() {
    use std::{fs, os::unix::fs::PermissionsExt};
    for starting in [false, true] {
        let (_tmp, _store, server, mut c) = chat_fixture_prepared(Duration::from_secs(3600), nova_proto::PROTOCOL_MINOR, move |dir| {
            if starting {
                let launcher = nova_core::brain::BrainEnv::new(dir).launcher();
                fs::create_dir_all(launcher.parent().unwrap()).unwrap();
                fs::write(&launcher, "#!/bin/sh\nwhile IFS= read -r line; do :; done\n").unwrap();
                fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }).await;
        let expected = if starting { "brain is starting, try again in a moment" } else { "brain is not running (run nova-core brain setup)" };
        for (id, message) in [
            ("history", Message::ControlConversationHistory(nova_proto::ControlConversationHistory {})),
            ("list", Message::ControlBrainList(nova_proto::ControlBrainList { cursor: None })),
            ("new", Message::ControlBrainNew(nova_proto::ControlBrainNew {})),
            ("switch", Message::ControlBrainSwitch(nova_proto::ControlBrainSwitch { id: "some-id".into() })),
        ] {
            c.send(&Envelope::new(id, "control", None, message)).await.unwrap();
            let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut c)).await.unwrap() else { panic!("expected error") };
            assert_eq!(reply.r#ref.as_deref(), Some(id));
            let Message::Error(error) = reply.message else { panic!("expected error") };
            assert_eq!(error.code, nova_proto::ErrorCode::Offline);
            assert_eq!(error.message, expected);
        }
        server.shutdown().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn crashing_brain_conversations_report_failure() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let (tmp, _store, server, mut c) = chat_fixture_prepared(Duration::from_secs(3600), nova_proto::PROTOCOL_MINOR, |dir| {
        let launcher = nova_core::brain::BrainEnv::new(dir).launcher();
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        fs::write(&launcher, "#!/bin/sh\nprintf 'attempt\\n' >> \"$HOME/crashes\"\nexit 1\n").unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
    }).await;
    tokio::time::timeout(Duration::from_secs(15), async {
        while fs::read_to_string(tmp.path().join("state/brain/root/crashes")).map(|s| s.lines().count()).unwrap_or(0) < 4 { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    for (id, message) in [
        ("list-failing", Message::ControlBrainList(nova_proto::ControlBrainList { cursor: None })),
        ("new-failing", Message::ControlBrainNew(nova_proto::ControlBrainNew {})),
    ] {
        c.send(&Envelope::new(id, "control", None, message)).await.unwrap();
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut c)).await.unwrap() else { panic!("expected error") };
        assert_eq!(reply.r#ref.as_deref(), Some(id));
        let Message::Error(error) = reply.message else { panic!("expected error") };
        assert_eq!(error.code, nova_proto::ErrorCode::Offline);
        assert_eq!(error.message, "brain keeps failing to start; check the nova-core journal");
    }
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn slow_respawn_after_settle_timeout_reports_starting() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let (tmp, _store, server, mut c) = chat_fixture_prepared(Duration::from_secs(3600), nova_proto::PROTOCOL_MINOR, |dir| {
        let env = nova_core::brain::BrainEnv::new(dir);
        let launcher = env.launcher();
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        fs::write(&launcher, r##"#!/bin/sh
if [ -f "$HOME/booted" ]; then
  touch "$HOME/respawning"
  while [ ! -f "$HOME/release" ]; do sleep 0.05; done
else
  touch "$HOME/booted"
fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *get_state*) printf '{"id":%s,"type":"response","success":true,"data":{"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}}\n' "$id" ;;
    *prompt*) printf '{"id":%s,"type":"response","success":true,"data":{"disposition":"started"}}\n' "$id"; touch "$HOME/prompted" ;;
  esac
done
"##).unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
    }).await;
    server.set_brain_settle_timeout_for_test(Duration::from_millis(100));
    tokio::time::timeout(Duration::from_secs(3), async { while server.brain().is_none() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    send_turn(&mut c, "first", None).await;
    assert_eq!(turn_event(&mut c, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    tokio::time::timeout(Duration::from_secs(3), async { while !tmp.path().join("state/brain/root/prompted").exists() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    c.send(&Envelope::new("cancel", "control", None, Message::ControlTextCancel(nova_proto::ControlTextCancel { r#ref: String::new(), turn_id: Some(1) }))).await.unwrap();
    loop { if let Event::Message(e) = next_reply(&mut c).await { if let Message::ControlTextReply(reply) = e.message { if reply.turn_id == Some(1) { break; } } } }
    let restart = server.brain_restart_observer_for_test();
    send_turn(&mut c, "second", None).await;
    tokio::time::timeout(Duration::from_secs(3), restart.notified()).await.unwrap();
    let Event::Message(e) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut c)).await.unwrap() else { panic!("expected reply") };
    let Message::ControlTextReply(reply) = e.message else { panic!("expected text reply") };
    assert_eq!(reply.turn_id, Some(2));
    assert_eq!(reply.code.as_deref(), Some("unavailable"));
    assert_eq!(reply.message.as_deref(), Some("brain is starting, try again in a moment"));
    tokio::time::timeout(Duration::from_secs(3), async { while !tmp.path().join("state/brain/root/respawning").exists() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    assert!(server.brain().is_none());
    fs::write(tmp.path().join("state/brain/root/release"), "").unwrap();
    tokio::time::timeout(Duration::from_secs(3), async { while server.brain().is_none() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn cancelled_turn_settle_timeout_requests_restart() {
    use nova_proto::ControlTurnEventKind::{Queued, Started};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut c) = chat_fixture().await;
    server.set_brain_settle_timeout_for_test(Duration::from_millis(150));
    let restart = server.brain_restart_observer_for_test();
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
    send_turn(&mut c, "first", None).await;
    assert_eq!(turn_event(&mut c, Started).await.turn_id, 1);
    let p: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":p["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    send_turn(&mut c, "blocked", None).await;
    assert_eq!(turn_event(&mut c, Queued).await.turn_id, 2);
    c.send(&Envelope::new("cancel", "control", None, Message::ControlTextCancel(nova_proto::ControlTextCancel { r#ref: String::new(), turn_id: Some(1) }))).await.unwrap();
    let f: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap(); assert_eq!(f["type"], "abort");
    assert_eq!(turn_event(&mut c, Started).await.turn_id, 2);
    tokio::time::timeout(Duration::from_secs(2), restart.notified()).await.expect("unsettled cancelled turn must request restart");
    assert!(tokio::time::timeout(Duration::from_millis(250), lines.next_line()).await.is_err(), "old brain must not receive next prompt");
    drop(w); server.shutdown().await;
}

#[tokio::test]
async fn cancelled_turn_gates_next_prompt() {
    use nova_proto::ControlTurnEventKind::{Queued, Started};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut c) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake);
    let mut lines = BufReader::new(r).lines();
    send_turn(&mut c, "first", None).await;
    assert_eq!(turn_event(&mut c, Started).await.turn_id, 1);
    let p: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":p["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    send_turn(&mut c, "blocked", None).await;
    assert_eq!(turn_event(&mut c, Queued).await.turn_id, 2);
    c.send(&Envelope::new("cancel", "control", None, Message::ControlTextCancel(nova_proto::ControlTextCancel { r#ref: String::new(), turn_id: Some(1) }))).await.unwrap();
    let f: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(f["type"], "abort");
    assert_eq!(turn_event(&mut c, Started).await.turn_id, 2);
    assert!(tokio::time::timeout(Duration::from_secs(1), lines.next_line()).await.is_err());
    w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":true}\n").await.unwrap();
    let p: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
    assert_eq!(p["type"], "prompt"); assert!(p["message"].as_str().unwrap().starts_with("blocked\n\n[Nota interna de Nova] Ahora: "));
    for event in [serde_json::json!({"type":"response","id":p["id"],"success":true,"data":{"disposition":"started"}}), serde_json::json!({"type":"agent_settled","aborted":false})] { w.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
    let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"answer"}})).as_bytes()).await.unwrap();
    loop { if let Event::Message(e) = next_reply(&mut c).await { if let Message::ControlTextReply(reply) = e.message { if reply.r#ref == "blocked" { assert_eq!(reply.turn_id, Some(2)); assert_eq!(reply.text.as_deref(), Some("answer")); break; } } } }
    drop(w); server.shutdown().await;
}

#[tokio::test]
async fn cancelled_flag_clears_when_next_turn_has_no_brain() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut c) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192); let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
    send_turn(&mut c, "first", None).await;
    assert_eq!(turn_event(&mut c, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    let p: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":p["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    c.send(&Envelope::new("cancel", "control", None, Message::ControlTextCancel(nova_proto::ControlTextCancel { r#ref: String::new(), turn_id: Some(1) }))).await.unwrap();
    let f: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap(); assert_eq!(f["type"], "abort");
    loop { if let Event::Message(e) = next_reply(&mut c).await { if let Message::ControlTextReply(reply) = e.message { if reply.turn_id == Some(1) { break; } } } }
    assert!(server.cancelled_turn_for_test());
    server.clear_brain_for_test();
    send_turn(&mut c, "second", None).await;
    loop { if let Event::Message(e) = next_reply(&mut c).await { if let Message::ControlTextReply(reply) = e.message { if reply.turn_id == Some(2) { assert_eq!(reply.code.as_deref(), Some("unavailable")); break; } } } }
    assert!(!server.cancelled_turn_for_test());
    drop(w); server.shutdown().await;
}

#[tokio::test]
async fn shutdown_interrupts_foreign_run_wait() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut c) = chat_fixture().await;
    server.set_brain_settle_timeout_for_test(Duration::from_secs(30));
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    let brain = nova_core::brain::client::BrainClient::new(r, w);
    server.set_brain_for_test(brain.clone());
    let run = tokio::spawn(async move { brain.command(serde_json::json!({"type":"prompt","message":"foreign"})).await });
    let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
    let p: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":p["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    run.await.unwrap().unwrap();
    send_turn(&mut c, "user", None).await;
    assert_eq!(turn_event(&mut c, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    tokio::time::timeout(Duration::from_secs(2), server.shutdown()).await.expect("shutdown must not wait for foreign run");
    drop(w);
}

#[cfg(unix)]
#[tokio::test]
async fn settle_timeout_reports_supervisor_failure_or_missing_launcher() {
    use std::{fs, os::unix::fs::PermissionsExt};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    for failing in [false, true] {
        let (tmp, _store, server, mut c) = chat_fixture_prepared(Duration::from_secs(3600), nova_proto::PROTOCOL_MINOR, move |dir| {
            if failing {
                let launcher = nova_core::brain::BrainEnv::new(dir).launcher();
                fs::create_dir_all(launcher.parent().unwrap()).unwrap();
                fs::write(&launcher, "#!/bin/sh\nprintf 'attempt\\n' >> \"$HOME/crashes\"\nexit 1\n").unwrap();
                fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }).await;
        if failing {
            tokio::time::timeout(Duration::from_secs(15), async {
                while fs::read_to_string(tmp.path().join("state/brain/root/crashes")).map(|s| s.lines().count()).unwrap_or(0) < 4 { tokio::time::sleep(Duration::from_millis(10)).await; }
            }).await.unwrap();
        }
        server.set_brain_settle_timeout_for_test(Duration::from_millis(100));
        server.set_foreign_run_wait_for_test(Duration::from_millis(100));
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        let brain = nova_core::brain::client::BrainClient::new(r, w);
        server.set_brain_for_test(brain.clone());
        let run = tokio::spawn(async move { brain.command(serde_json::json!({"type":"prompt","message":"foreign"})).await });
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        run.await.unwrap().unwrap();
        send_turn(&mut c, "user", None).await;
        assert_eq!(turn_event(&mut c, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
        let abort: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
        assert_eq!(abort["type"], "abort");
        let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut c)).await.unwrap() else { panic!("expected reply") };
        let Message::ControlTextReply(reply) = reply.message else { panic!("expected text reply") };
        assert_eq!(reply.turn_id, Some(1));
        assert_eq!(reply.code.as_deref(), Some("unavailable"));
        let expected = if failing { "brain keeps failing to start; check the nova-core journal" } else { "brain is not running (run nova-core brain setup)" };
        assert_eq!(reply.message.as_deref(), Some(expected));
        drop(w);
        server.shutdown().await;
    }
}

#[tokio::test]
async fn stuck_foreign_run_restarts_and_unblocks_turn() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut c) = chat_fixture().await;
    server.set_brain_settle_timeout_for_test(Duration::from_millis(100));
    server.set_foreign_run_wait_for_test(Duration::from_millis(250));
    let restart = server.brain_restart_observer_for_test();
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    let brain = nova_core::brain::client::BrainClient::new(r, w);
    server.set_brain_for_test(brain.clone());
    let run = tokio::spawn(async move { brain.command(serde_json::json!({"type":"prompt","message":"foreign"})).await });
    let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
    let p: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":p["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    run.await.unwrap().unwrap();
    send_turn(&mut c, "user", None).await;
    assert_eq!(turn_event(&mut c, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    let f: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
    assert_eq!(f["type"], "abort");
    tokio::time::timeout(Duration::from_secs(2), restart.notified()).await.unwrap();
    loop { if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(2), next_reply(&mut c)).await.unwrap() { if let Message::ControlTextReply(reply) = e.message { assert_eq!(reply.turn_id, Some(1)); assert_eq!(reply.code.as_deref(), Some("unavailable")); break; } } }
    drop(w); server.shutdown().await;
}

#[tokio::test]
async fn user_turn_preempts_scheduled_brain_run() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use nova_core::brain::client::BrainError;
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    let (stream, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(stream);
    let brain = nova_core::brain::client::BrainClient::new(r, w);
    server.set_brain_for_test(brain.clone());
    let scheduled = tokio::spawn(async move { brain.try_ask_when_idle("scheduled", Duration::from_secs(30)).await });
    let (r, mut w) = tokio::io::split(fake);
    let mut lines = BufReader::new(r).lines();
    let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    send_turn(&mut client, "user", None).await;
    let abort: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
    assert_eq!(abort["type"], "abort");
    assert!(matches!(tokio::time::timeout(Duration::from_secs(2), scheduled).await.unwrap().unwrap(), Err(BrainError::Preempted)));
    w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":true}\n").await.unwrap();
    let prompt: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
    assert_eq!(prompt["type"], "prompt");
    assert!(prompt["message"].as_str().unwrap().starts_with("user\n\n[Nota interna de Nova] Ahora: "));
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
    let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(last["type"], "get_last_assistant_text");
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"answer"}})).as_bytes()).await.unwrap();
    loop {
        if let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(2), next_reply(&mut client)).await.unwrap() {
            if let Message::ControlTextReply(reply) = reply.message {
                assert_eq!(reply.text.as_deref(), Some("answer"));
                break;
            }
        }
    }
    server.shutdown().await;
}

#[tokio::test]
async fn user_turn_waits_for_non_turn_brain_run_without_aborting() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    server.set_brain_settle_timeout_for_test(Duration::from_millis(100));
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    let brain = nova_core::brain::client::BrainClient::new(r, w);
    server.set_brain_for_test(brain.clone());
    let run = tokio::spawn(async move { brain.command(serde_json::json!({"type":"prompt","message":"announcer"})).await });
    let (r, mut w) = tokio::io::split(fake);
    let mut lines = BufReader::new(r).lines();
    let p: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":p["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    run.await.unwrap().unwrap();
    send_turn(&mut client, "user", None).await;
    assert_eq!(turn_event(&mut client, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    assert!(tokio::time::timeout(Duration::from_millis(350), lines.next_line()).await.is_err(), "no abort or prompt while the announcer is running");
    w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
    let p: serde_json::Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
    assert_eq!(p["type"], "prompt");
    assert!(p["message"].as_str().unwrap().starts_with("user\n\n[Nota interna de Nova] Ahora: "));
    drop(w); server.shutdown().await;
}

#[tokio::test]
async fn duplicate_running_and_queued_input_ids_are_invalid() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        std::future::pending::<()>().await;
    });
    send_turn(&mut client, "running", None).await;
    assert_eq!(turn_event(&mut client, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    client.send(&Envelope::new("running", "control", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected duplicate rejection") };
    assert_eq!(reply.r#ref.as_deref(), Some("running"));
    assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Invalid, ref message, .. }) if message == "duplicate in-flight request id"));
    send_turn(&mut client, "queued", None).await;
    assert_eq!(turn_event(&mut client, nova_proto::ControlTurnEventKind::Queued).await.turn_id, 2);
    for id in ["running", "queued"] {
        send_turn(&mut client, id, None).await;
        let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected error") };
        assert_eq!(reply.r#ref.as_deref(), Some(id));
        assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Invalid, ref message, .. }) if message == "duplicate in-flight request id"));
    }
    send_turn(&mut client, "third", None).await;
    assert_eq!(turn_event(&mut client, nova_proto::ControlTurnEventKind::Queued).await.turn_id, 3);
    task.abort(); server.shutdown().await;
}

#[tokio::test]
async fn cross_connection_fifo_and_cancellation_identity() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut a) = chat_fixture().await;
    let mut b = second_control(&tmp, &store, &server).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(prompt["message"].as_str().unwrap().starts_with("a-turn\n\n[Nota interna de Nova] Ahora: "));
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        std::future::pending::<()>().await;
    });
    send_turn(&mut a, "a-turn", None).await;
    assert_eq!(turn_event(&mut a, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    assert_eq!(turn_event(&mut b, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    b.send(&Envelope::new("b-turn", "control-b", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "b-turn".into(), timeout_secs: None }))).await.unwrap();
    assert_eq!(turn_event(&mut b, nova_proto::ControlTurnEventKind::Queued).await.turn_id, 2);
    b.send(&Envelope::new("legacy", "control-b", None, Message::ControlTextCancel(nova_proto::ControlTextCancel { r#ref: "a-turn".into(), turn_id: None }))).await.unwrap();
    assert!(tokio::time::timeout(serve::TURN_CANCEL_GRACE + Duration::from_secs(1), next_reply(&mut a)).await.is_err());
    b.send(&Envelope::new("by-id", "control-b", None, Message::ControlTextCancel(nova_proto::ControlTextCancel { r#ref: String::new(), turn_id: Some(1) }))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(5), next_reply(&mut a)).await.unwrap() else { panic!("cancelled reply") };
    assert!(matches!(reply.message, Message::ControlTextReply(nova_proto::ControlTextReply { turn_id: Some(1), kind: nova_proto::ControlTextReplyKind::Error, code: Some(ref code), .. }) if code == "cancelled"));
    assert_eq!(turn_event(&mut b, nova_proto::ControlTurnEventKind::Started).await.turn_id, 2);
    task.abort(); server.shutdown().await;
}

#[tokio::test]
async fn cancelled_turn_settles_before_next_prompt_deadline() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut a) = chat_fixture().await;
    let mut b = second_control(&tmp, &store, &server).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::with_timeouts(r, w, Duration::from_secs(120), Duration::from_secs(1)));
    let task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let first: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(first["message"].as_str().unwrap().starts_with("first\n\n[Nota interna de Nova] Ahora: "));
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":first["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        loop {
            let line: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if line["type"] == "abort" { break; }
        }
        let delay = tokio::time::sleep(Duration::from_millis(1500));
        tokio::pin!(delay);
        loop {
            tokio::select! {
                _ = &mut delay => break,
                line = lines.next_line() => {
                    let line: serde_json::Value = serde_json::from_str(&line.unwrap().unwrap()).unwrap();
                    assert_eq!(line["type"], "abort", "prompt arrived before settlement");
                }
            }
        }
        let settled_at = tokio::time::Instant::now();
        w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":true}\n").await.unwrap();
        let second = loop {
            let line: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if line["type"] == "prompt" { break line; }
        };
        assert!(tokio::time::Instant::now() >= settled_at);
        assert!(second["message"].as_str().unwrap().starts_with("second\n\n[Nota interna de Nova] Ahora: "));
        for event in [serde_json::json!({"type":"response","id":second["id"],"success":true,"data":{"disposition":"started"}}), serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"second answer"}}), serde_json::json!({"type":"agent_settled","aborted":false})] {
            w.write_all(format!("{event}\n").as_bytes()).await.unwrap();
        }
        let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(last["type"], "get_last_assistant_text");
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"second answer"}})).as_bytes()).await.unwrap();
    });
    send_turn(&mut a, "first", None).await;
    assert_eq!(turn_event(&mut a, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    assert_eq!(turn_event(&mut b, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    b.send(&Envelope::new("second", "control-b", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "second".into(), timeout_secs: Some(1) }))).await.unwrap();
    assert_eq!(turn_event(&mut b, nova_proto::ControlTurnEventKind::Queued).await.turn_id, 2);
    a.send(&Envelope::new("cancel", "control", None, Message::ControlTextCancel(nova_proto::ControlTextCancel { r#ref: String::new(), turn_id: Some(1) }))).await.unwrap();
    let mut delta = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Event::Message(envelope) = b.next().await.unwrap() {
                if let Message::ControlTextReply(reply) = envelope.message {
                    if reply.turn_id != Some(2) { continue; }
                    match reply.kind {
                        nova_proto::ControlTextReplyKind::Delta => { assert_eq!(reply.text.as_deref(), Some("second answer")); delta = true; }
                        nova_proto::ControlTextReplyKind::Final => { assert_eq!(reply.text.as_deref(), Some("second answer")); assert!(delta); break; }
                        nova_proto::ControlTextReplyKind::Error => panic!("second turn failed: {reply:?}"),
                        _ => {}
                    }
                }
            }
        }
    }).await.unwrap();
    task.await.unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn disconnected_control_does_not_hold_other_control_turn() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut a) = chat_fixture().await;
    let mut b = second_control(&tmp, &store, &server).await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        // Keep the fake brain alive without acknowledging abort.
        std::future::pending::<()>().await;
    });
    send_turn(&mut a, "a-turn", None).await;
    assert_eq!(turn_event(&mut a, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    assert_eq!(turn_event(&mut b, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    b.send(&Envelope::new("b-turn", "control-b", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "b-turn".into(), timeout_secs: None }))).await.unwrap();
    assert_eq!(turn_event(&mut b, nova_proto::ControlTurnEventKind::Queued).await.turn_id, 2);
    drop(a);
    assert_eq!(tokio::time::timeout(serve::TURN_CANCEL_GRACE + Duration::from_secs(2), turn_event(&mut b, nova_proto::ControlTurnEventKind::Started)).await.expect("second connection must start within cancellation bound").turn_id, 2);
    task.abort(); server.shutdown().await;
}

#[tokio::test]
async fn node_cannot_submit_control_text_input() {
    let (_tmp, _store, server, _control, mut node) = session_fixture().await;
    node.send(&Envelope::new("unauthorized-chat", "node", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "forbidden".into(), timeout_secs: None }))).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(3), node.next()).await.unwrap().unwrap() else { panic!("expected refusal") };
    assert_eq!(reply.r#ref.as_deref(), Some("unauthorized-chat"));
    assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unauthorized, .. })));
    server.shutdown().await;
}

#[tokio::test]
async fn queue_capacity_and_cancel_turn_ids() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let fake_task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        std::future::pending::<()>().await;
    });
    send_turn(&mut client, "running", None).await;
    assert_eq!(turn_event(&mut client, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    for i in 0..32 {
        send_turn(&mut client, &format!("queued-{i}"), None).await;
        let event = turn_event(&mut client, nova_proto::ControlTurnEventKind::Queued).await;
        assert_eq!((event.turn_id, event.position), (i + 2, Some(i as u32 + 1)));
    }
    send_turn(&mut client, "overflow", None).await;
    let Event::Message(error) = next_reply(&mut client).await else { panic!("expected busy") };
    assert_eq!(error.r#ref.as_deref(), Some("overflow"));
    assert_eq!(error.id, "busy-overflow");
    assert!(matches!(error.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Busy, ref message, .. }) if message == "chat queue full (max 32 queued turns)"));
    let cancel = |id, turn_id, reference: &str| Envelope::new(id, "control", None, Message::ControlTextCancel(nova_proto::ControlTextCancel { r#ref: reference.into(), turn_id: Some(turn_id) }));
    client.send(&cancel("unknown", 999, "running")).await.unwrap();
    client.send(&cancel("cancel-queued", 2, "running")).await.unwrap();
    let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected cancel") };
    assert_eq!(reply.r#ref.as_deref(), Some("queued-0"));
    assert!(matches!(reply.message, Message::ControlTextReply(nova_proto::ControlTextReply { turn_id: Some(2), kind: nova_proto::ControlTextReplyKind::Error, code: Some(ref code), .. }) if code == "cancelled"));
    client.send(&cancel("cancel-running", 1, "")).await.unwrap();
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(5), next_reply(&mut client)).await.unwrap() else { panic!("expected cancel") };
    assert_eq!(reply.r#ref.as_deref(), Some("running"));
    assert!(matches!(reply.message, Message::ControlTextReply(nova_proto::ControlTextReply { turn_id: Some(1), kind: nova_proto::ControlTextReplyKind::Error, code: Some(ref code), .. }) if code == "cancelled"));
    assert!(store.list_audit().unwrap().iter().any(|e| e.action == "brain.ask" && e.outcome == "cancelled"));
    fake_task.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn minor_seven_receives_only_text_replies() {
    let (_tmp, _store, server, mut client) = chat_fixture_with_minor(Duration::from_secs(3600), 7).await;
    send_turn(&mut client, "old-client", None).await;
    let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(5), client.next()).await.unwrap().unwrap() else { panic!("expected text reply") };
    assert_eq!(reply.r#ref.as_deref(), Some("old-client"));
    assert!(matches!(reply.message, Message::ControlTextReply(nova_proto::ControlTextReply { turn_id: Some(1), kind: nova_proto::ControlTextReplyKind::Error, .. })));
    server.shutdown().await;
}

#[tokio::test]
async fn queued_timeout_starts_when_turn_starts() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (release, wait) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let mut wait = Some(wait);
        for n in 0..2 {
            let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let text = if n == 0 { "first" } else { "second" };
            assert!(prompt["message"].as_str().unwrap().starts_with(&format!("{text}\n\n[Nota interna de Nova] Ahora: ")));
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
            if n == 0 { let _ = wait.take().unwrap().await; }
            w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
            let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"ok"}})).as_bytes()).await.unwrap();
        }
    });
    send_turn(&mut client, "first", None).await;
    assert_eq!(turn_event(&mut client, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    send_turn(&mut client, "second", Some(1)).await;
    assert_eq!(turn_event(&mut client, nova_proto::ControlTurnEventKind::Queued).await.turn_id, 2);
    tokio::time::sleep(Duration::from_millis(1300)).await;
    release.send(()).unwrap();
    let Event::Message(first) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("first reply") };
    assert!(matches!(first.message, Message::ControlTextReply(nova_proto::ControlTextReply { turn_id: Some(1), kind: nova_proto::ControlTextReplyKind::Final, .. })));
    let Event::Message(second) = tokio::time::timeout(Duration::from_secs(3), next_reply(&mut client)).await.unwrap() else { panic!("second reply") };
    assert!(matches!(second.message, Message::ControlTextReply(nova_proto::ControlTextReply { turn_id: Some(2), kind: nova_proto::ControlTextReplyKind::Final, .. })));
    task.await.unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn disconnect_discards_queued_turns_and_cancels_running() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(8192);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (r, mut w) = tokio::io::split(fake);
    let mut lines = BufReader::new(r).lines();
    send_turn(&mut client, "running", None).await;
    let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
    assert_eq!(turn_event(&mut client, nova_proto::ControlTurnEventKind::Started).await.turn_id, 1);
    send_turn(&mut client, "queued", None).await;
    assert_eq!(turn_event(&mut client, nova_proto::ControlTurnEventKind::Queued).await.turn_id, 2);
    drop(client);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if store.list_audit().unwrap().iter().any(|e| e.action == "brain.ask" && e.outcome == "cancelled") { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("running turn cancellation audited");
    assert!(tokio::time::timeout(Duration::from_millis(300), async {
        while let Ok(Some(line)) = lines.next_line().await {
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            if value["type"] == "prompt" { return; }
        }
        std::future::pending::<()>().await;
    }).await.is_err(), "queued turn must not reach brain");
    assert_eq!(store.list_audit().unwrap().iter().filter(|e| e.action == "brain.ask").count(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn busy_reply_survives_saturated_outbound_channel() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_tmp, _store, server, mut client) = chat_fixture().await;
    let (brain, fake) = tokio::io::duplex(128 * 1024);
    let (r, w) = tokio::io::split(brain);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
    let (flooded_tx, flooded_rx) = tokio::sync::oneshot::channel();
    let fake_task = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(fake);
        let mut lines = BufReader::new(r).lines();
        let prompt: serde_json::Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        w.write_all(format!("{}\n", serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        let event = format!(
            "{}\n",
            serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"x".repeat(16 * 1024)}})
        );
        for _ in 0..1000 {
            w.write_all(event.as_bytes()).await.unwrap();
        }
        let _ = flooded_tx.send(());
        std::future::pending::<()>().await;
    });
    for i in 0..4 {
        client
            .send(&Envelope::new(
                format!("slow-{i}"),
                "control",
                None,
                Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(),
                    text: "slow".into(),
                    timeout_secs: None,
                }),
            ))
            .await
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(10), flooded_rx)
        .await
        .expect("brain flood")
        .unwrap();
    // One of the initial four is running; add 29 to reach MAX_QUEUED_TURNS (32).
    for i in 4..33 {
        client.send(&Envelope::new(format!("slow-{i}"), "control", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "slow".into(), timeout_secs: None }))).await.unwrap();
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    client
        .send(&Envelope::new(
            "fifth",
            "control",
            None,
            Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(),
                text: "slow".into(),
                timeout_secs: None,
            }),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match client.next().await {
                Ok(Event::Message(reply)) if reply.r#ref.as_deref() == Some("fifth") => {
                    assert!(matches!(
                        reply.message,
                        Message::Error(nova_proto::ErrorPayload {
                            code: nova_proto::ErrorCode::Busy,
                            ..
                        })
                    ));
                    break;
                }
                Ok(Event::Offline) | Err(_) => break,
                _ => {}
            }
        }
    })
    .await
    .expect("busy reply or disconnect within 3 seconds");
    fake_task.abort();
    server.shutdown().await;
}

#[tokio::test]
async fn control_chat_reports_errors() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(20), async {
        let (_tmp, _store, server, mut client) = chat_fixture().await;
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            for event in [json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), json!({"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"model failed"}}), json!({"type":"agent_settled","aborted":false})] { w.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
            tokio::time::sleep(Duration::from_millis(100)).await;
        });
        client.send(&Envelope::new("error", "control", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "hello".into(), timeout_secs: None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected error") };
        assert_eq!(reply.r#ref.as_deref(), Some("error"));
        let Message::ControlTextReply(reply) = reply.message else { panic!("expected text error") };
        assert_eq!(reply.r#ref, "error");
        assert_eq!(reply.kind, nova_proto::ControlTextReplyKind::Error);
        assert_eq!(reply.code.as_deref(), Some("model"));
        assert_eq!(reply.message.as_deref(), Some("model failed"));
        client.send(&Envelope::new("oversized", "control", None, Message::ControlTextInput(nova_proto::ControlTextInput { attachments: Vec::new(), text: "x".repeat(48 * 1024 + 1), timeout_secs: None }))).await.unwrap();
        let Event::Message(reply) = next_reply(&mut client).await else { panic!("expected invalid") };
        assert_eq!(reply.r#ref.as_deref(), Some("oversized"));
        assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Invalid, .. })));
        fake_task.await.unwrap();
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn control_attention_list_returns_counts() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();

        let ca = Ca::load(&dir.join("ca")).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca
            .issue_client(
                &key.csr_der().unwrap(),
                "control",
                nova_pki::Role::Control,
                now,
            )
            .unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store
            .insert_node(&Node {
                id: "control".into(),
                display_name: "control".into(),
                parent_id: None,
                os: "linux".into(),
                user: "u".into(),
                host: "h".into(),
                fingerprint: key.spki_fingerprint(),
                role: Role::Control,
                status: NodeStatus::Offline,
                bound_at: now,
                last_seen: None,
                client_version: None,
                inventory_json: None,
            })
            .unwrap();
        store
            .insert_certificate(&Certificate {
                serial: cert.serial.clone(),
                node_id: "control".into(),
                role: Role::Control,
                fingerprint: key.spki_fingerprint(),
                bundle_sent_at: Some(now),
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
        let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let dial = Dialer::new(
            server.local_addr.to_string(),
            "127.0.0.1",
            Arc::new(tls),
            nova_link::Config::new("control"),
        );
        let hello = Hello {
            node_id: "control".into(),
            client_version: "1".into(),
            protocol_version: 1,
            os: "linux".into(),
            child_nodes: vec![],
            protocol_minor: nova_proto::PROTOCOL_MINOR,
            app: Some("control".into()),
            capabilities: Some(Capabilities {
                audio_out: Some(Default::default()),
                ..Default::default()
            }),
        };
        let (mut client, _) = dial.connect(&hello, Some(1)).await.unwrap();
        client
            .send(&Envelope::new(
                "list",
                "control",
                None,
                Message::ControlAttentionList(ControlAttentionList { all: None }),
            ))
            .await
            .unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(2), next_reply(&mut client))
            .await
            .expect("attention list response");
        let Event::Message(reply) = reply else {
            panic!("expected reply")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("list"));
        let Message::ControlAttentionListResult(result) = reply.message else {
            panic!("expected attention list result")
        };
        assert!(result.items.is_empty());
        assert_eq!(result.counts.attention, 0);
        server.shutdown().await;
    })
    .await
    .unwrap();
}
