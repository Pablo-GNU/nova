use nova_core::{daemon::{init, serve::{self, Config}}, storage::{Certificate, Node, NodeStatus, Role, Store}};
use nova_link::{Dialer, Event};
use nova_pki::{Ca, PkiKey};
use nova_proto::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};

#[cfg(unix)]
#[path = "common/fake_bwrap.rs"]
mod fake_bwrap;

async fn fixture() -> (tempfile::TempDir, Store, serve::ServeHandle, nova_link::Session) {
    #[cfg(unix)] if std::env::var_os("NOVA_FILE_SEND_TEST_CHILD").is_some() { fake_bwrap::install(); }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    #[cfg(unix)] if std::env::var_os("NOVA_FILE_SEND_TEST_CHILD").is_some() {
        use std::os::unix::fs::PermissionsExt;
        let env = nova_core::brain::BrainEnv::new(&dir);
        std::fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        std::fs::write(env.launcher(), "#!/bin/sh\nwhile IFS= read -r line; do :; done\n").unwrap();
        std::fs::set_permissions(env.launcher(),std::fs::Permissions::from_mode(0o755)).unwrap();
        let runtime=env.root.join(".gentle-shell/runtime/engram-test"); std::fs::create_dir_all(&runtime).unwrap(); std::fs::write(runtime.join("engram"), "").unwrap();
    }
    let ca = Ca::load(&dir.join("ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "control", nova_pki::Role::Control, now).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node { id:"control".into(), display_name:"control".into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:key.spki_fingerprint(), role:Role::Control, status:NodeStatus::Offline, bound_at:now, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    store.insert_certificate(&Certificate { serial:cert.serial.clone(), node_id:"control".into(), role:Role::Control, fingerprint:key.spki_fingerprint(), bundle_sent_at:Some(now), not_before:cert.not_before, not_after:cert.not_after, revoked_at:None, revoke_reason:None }).unwrap();
    let server = serve::start_with_announcement_config(Config { state_dir:dir, listen:"127.0.0.1:0".parse().unwrap() }, serve::AnnouncementConfig { idle:Duration::from_secs(3600) }).await.unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls), nova_link::Config::new("control"));
    let hello = Hello { node_id:"control".into(), client_version:"1".into(), protocol_version:1, os:"linux".into(), child_nodes:vec![], protocol_minor:PROTOCOL_MINOR, app:Some("control".into()), capabilities:Some(Capabilities { audio_out: Some(Default::default()), ..Default::default() }) };
    let (mut client, _) = dial.connect(&hello, Some(1)).await.unwrap();
    client.send(&Envelope::new("fixture-presence", "control", None, Message::ControlPresence(ControlPresence { active:true }))).await.unwrap();
    client.send(&Envelope::new("fixture-ready", "control", None, Message::ControlAttentionList(ControlAttentionList { all:None }))).await.unwrap();
    loop { if let Event::Message(reply) = tokio::time::timeout(Duration::from_secs(5), client.next()).await.unwrap().unwrap() { if reply.r#ref.as_deref() == Some("fixture-ready") { break; } } }
    (tmp, store, server, client)
}
async fn call(link: &mut nova_link::Session, id: &str, message: Message) -> Message {
    call_as(link, "control", id, message).await
}
async fn call_as(link: &mut nova_link::Session, peer: &str, id: &str, message: Message) -> Message {
    link.send(&Envelope::new(id, peer, None, message)).await.unwrap();
    loop { if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(5), link.next()).await.unwrap().unwrap() { if e.r#ref.as_deref() == Some(id) { return e.message; } } }
}
fn offer(id: &str, data: &[u8]) -> FileOffer {
    FileOffer { transfer_id:id.into(), name:"test.pdf".into(), size:data.len() as u64, sha256:format!("{:x}", Sha256::digest(data)), mime:"application/pdf".into(), from:FileParty { kind:FilePartyKind::Control, id:Some("control".into()) }, to:FileParty { kind:FilePartyKind::Core, id:None }, path:None, conversation:None, session:None, note:None }
}
async fn connect_node(tmp: &tempfile::TempDir, store: &Store, server: &serve::ServeHandle) -> nova_link::Session {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "node", nova_pki::Role::Node, now).unwrap();
    store.insert_node(&Node { id:"node".into(), display_name:"node".into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:key.spki_fingerprint(), role:Role::Node, status:NodeStatus::Offline, bound_at:now, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    store.insert_certificate(&Certificate { serial:cert.serial.clone(), node_id:"node".into(), role:Role::Node, fingerprint:key.spki_fingerprint(), bundle_sent_at:Some(now), not_before:cert.not_before, not_after:cert.not_after, revoked_at:None, revoke_reason:None }).unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls), nova_link::Config::new("node"));
    let hello = Hello { node_id:"node".into(), client_version:"1".into(), protocol_version:1, os:"linux".into(), child_nodes:vec![], protocol_minor:PROTOCOL_MINOR, app:None, capabilities:None };
    dial.connect(&hello, Some(1)).await.unwrap().0
}

#[tokio::test]
async fn session_delivery_notifies_and_reports_failure() {
    let (tmp, store, server, mut control) = fixture().await;
    let mut node = connect_node(&tmp, &store, &server).await;
    let delivered = tmp.path().join("delivered.pdf");
    let node_path = delivered.clone();
    let task = tokio::spawn(async move {
        let mut bytes = Vec::new();
        let mut sends = 0;
        loop {
            let Event::Message(envelope) = tokio::time::timeout(Duration::from_secs(8), node.next()).await.unwrap().unwrap() else { continue };
            let reply = match envelope.message {
                Message::SessionList(_) => Message::SessionListResult(SessionListResult { sessions:vec![SessionInfo { id:"session-test".into(), title:"test".into(), cwd:"/workspace".into(), state:"idle".into(), since:serde_json::json!(0) }] }),
                Message::FileOffer(o) => { bytes.clear(); Message::FileAccept(FileAccept { transfer_id:o.transfer_id, offset:0 }) },
                Message::FileChunk(c) => { bytes.extend(STANDARD.decode(c.data).unwrap()); Message::FileAck(FileAck { transfer_id:c.transfer_id, offset:bytes.len() as u64 }) },
                Message::FileDone(d) => { std::fs::write(&node_path, &bytes).unwrap(); Message::FileResult(FileResult { transfer_id:d.transfer_id, ok:true, path:Some("/workspace/test (1).pdf".into()), error:None }) },
                Message::SessionSend(s) => {
                    let expected = if sends == 0 { "Te han enviado el archivo test.pdf: /workspace/test (1).pdf" } else { "Te han enviado el archivo test.pdf: /workspace/test (1).pdf\nNota: private-notice-unique" };
                    assert_eq!(s.session, "session-test"); assert_eq!(s.message, expected);
                    sends += 1;
                    Message::SessionSendResult(SessionSendResult { accepted:sends < 3 })
                },
                _ => continue,
            };
            node.send(&Envelope::new("reply", "node", Some(envelope.id), reply)).await.unwrap();
            if sends == 4 { break; }
        }
    });
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    for (index, note) in [None, Some("private-notice-unique"), Some("private-notice-unique"), Some("private-notice-unique")].into_iter().enumerate() {
        let id = format!("notice-{index}");
        let mut o = offer(&id, b"x"); o.to = FileParty { kind:FilePartyKind::Node, id:Some("node".into()) }; o.session = Some("session-test".into()); o.note = note.map(str::to_owned);
        assert!(matches!(call(&mut control, &format!("offer-{index}"), Message::FileOffer(o)).await, Message::FileAccept(_)));
        assert!(matches!(call(&mut control, &format!("chunk-{index}"), Message::FileChunk(FileChunk { transfer_id:id.clone(), offset:0, data:STANDARD.encode(b"x") })).await, Message::FileAck(_)));
        if index == 3 { db.execute_batch("CREATE TRIGGER fail_notification BEFORE UPDATE OF error ON file_transfers WHEN OLD.state='delivered' AND NEW.error IS NOT NULL BEGIN SELECT RAISE(FAIL, 'notification write failed'); END;").unwrap(); }
        let request_id = format!("done-{index}");
        control.send(&Envelope::new(&request_id, "control", None, Message::FileDone(FileDone { transfer_id:id.clone() }))).await.unwrap();
        let (result, status) = tokio::time::timeout(Duration::from_secs(5), async {
            let mut result = None;
            let mut status = None;
            while result.is_none() || status.is_none() {
                if let Event::Message(e) = control.next().await.unwrap() {
                    if e.r#ref.as_deref() == Some(request_id.as_str()) { result = Some(e.message); }
                    else if let Message::FileStatus(s) = e.message { if s.transfer_id == id { status = Some(s); } }
                }
            }
            (result.unwrap(), status.unwrap())
        }).await.unwrap();
        assert!(matches!(result, Message::FileResult(FileResult { ok:true, .. })));

        assert_eq!(status.state, "delivered"); assert_eq!(status.path.as_deref(), Some("/workspace/test (1).pdf"));
        if index >= 2 { assert!(status.error.as_deref().unwrap().starts_with("Archivo entregado, pero no se pudo avisar a la sesión:")); } else { assert_eq!(status.error,None); }
        let (state,error):(String,Option<String>) = db.query_row("SELECT state,error FROM file_transfers WHERE id=?1",[&id],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(state,"delivered"); if index == 3 { assert_eq!(error,None); } else { assert_eq!(error,status.error); }
        if index == 2 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let (state_after,error_after):(String,Option<String>) = db.query_row("SELECT state,error FROM file_transfers WHERE id=?1",[&id],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!((state_after,error_after), (state,error));
        }
        assert_eq!(std::fs::read(&delivered).unwrap(),b"x");
    }
    task.await.unwrap();
    let audit = format!("{:?}",store.list_audit().unwrap());
    assert!(audit.contains("session-test")); assert!(!audit.contains("private-notice-unique"));
    let prompt = "Te han enviado el archivo test.pdf: /workspace/test (1).pdf\nNota: private-notice-unique";
    assert!(audit.contains(&format!("{:x}", Sha256::digest(prompt.as_bytes()))[..16]));
    assert!(audit.contains("chars")); assert!(audit.contains("file.delivered")); assert!(audit.contains("session.send"));
    server.shutdown().await;
}

#[tokio::test]
async fn offline_session_offer_is_retryable() {
    let (tmp, store, server, mut control) = fixture().await;
    store.insert_node(&Node { id:"offline-node".into(), display_name:"offline".into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:"offline-fingerprint".into(), role:Role::Node, status:NodeStatus::Offline, bound_at:0, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    let mut o = offer("offline-session", b"x");
    o.to = FileParty { kind:FilePartyKind::Node, id:Some("offline-node".into()) };
    o.session = Some("session".into());
    let reply = call(&mut control, "offline-session", Message::FileOffer(o)).await;
    assert!(matches!(reply, Message::FileReject(ref r) if r.code == "busy"), "{reply:?}");
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let count:i64 = db.query_row("SELECT count(*) FROM file_transfers WHERE id='offline-session'", [], |r| r.get(0)).unwrap();
    assert_eq!(count,0);
    let mut node = connect_node(&tmp, &store, &server).await;
    let task = tokio::spawn(async move {
        loop {
            if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(5), node.next()).await.unwrap().unwrap() {
                if matches!(e.message, Message::SessionList(_)) {
                    node.send(&Envelope::new("timeout-reply", "node", Some(e.id), Message::Error(ErrorPayload { code:ErrorCode::Timeout, message:"session request timed out".into(), r#ref:None }))).await.unwrap();
                    break;
                }
            }
        }
    });
    let mut o = offer("timeout-session", b"x"); o.to = FileParty { kind:FilePartyKind::Node, id:Some("node".into()) }; o.session = Some("session".into());
    let reply = call(&mut control, "timeout-session", Message::FileOffer(o)).await;
    assert!(matches!(reply, Message::FileReject(ref r) if r.code == "busy" && r.message == "session request timed out"), "{reply:?}");
    let count:i64 = db.query_row("SELECT count(*) FROM file_transfers WHERE id='timeout-session'", [], |r| r.get(0)).unwrap(); assert_eq!(count,0);
    task.await.unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn slow_session_resolution_does_not_consume_control_slots() {
    let (tmp, store, server, mut control) = fixture().await;
    let mut node = connect_node(&tmp, &store, &server).await;
    for i in 0..4 {
        let mut o = offer(&format!("slow-{i}"), b"x");
        o.to = FileParty { kind:FilePartyKind::Node, id:Some("node".into()) };
        o.session = Some("session".into());
        control.send(&Envelope::new(format!("slow-{i}"), "control", None, Message::FileOffer(o))).await.unwrap();
    }
    let mut requests = Vec::new();
    while requests.len() < 2 { if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(5), node.next()).await.unwrap().unwrap() { if matches!(e.message, Message::SessionList(_)) { requests.push(e.id); } } }
    assert!(tokio::time::timeout(Duration::from_millis(200), node.next()).await.is_err(), "more than two resolutions dispatched");
    let result = call(&mut control, "normal", Message::FileOffer(offer("normal", b"x"))).await;
    assert!(matches!(result, Message::FileAccept(_)), "{result:?}");
    node.send(&Envelope::new("session-reply", "node", Some(requests.remove(0)), Message::SessionListResult(SessionListResult { sessions:vec![] }))).await.unwrap();
    loop { if let Event::Message(e) = tokio::time::timeout(Duration::from_secs(5), node.next()).await.unwrap().unwrap() { if matches!(e.message, Message::SessionList(_)) { break; } } }
    server.shutdown().await;
}

#[tokio::test]
async fn session_offer_from_node_is_rejected_without_data() {
    let (tmp, store, server, _control) = fixture().await;
    let mut node = connect_node(&tmp, &store, &server).await;
    let mut value = serde_json::to_value(offer("node-session", b"x")).unwrap();
    value["from"] = serde_json::json!({"kind":"node","id":"node"});
    value["to"] = serde_json::json!({"kind":"core"});
    value["session"] = serde_json::json!("s");
    let node_offer: FileOffer = serde_json::from_value(value).unwrap();
    let reply = call_as(&mut node, "node", "node-session-offer", Message::FileOffer(node_offer)).await;
    assert!(matches!(reply, Message::FileReject(_)), "{reply:?}");
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let count: i64 = db.query_row("SELECT count(*) FROM file_transfers WHERE id='node-session'", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
    assert!(!tmp.path().join("state/files/node-session.part").exists());
    server.shutdown().await;
}

#[tokio::test]
async fn session_offer_rejects_invalid_metadata_without_data() {
    let (tmp, _store, server, mut control) = fixture().await;
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let cases = [("empty", "", "ok", "node"), ("long", &"é".repeat(65), "ok", "node"), ("control-char", "bad\nsession", "ok", "node"), ("long-note", "ok", &"é".repeat(2049), "node"), ("wrong-target", "ok", "ok", "core")];
    for (id, session, note, target) in cases {
        let mut value = serde_json::to_value(offer(id, b"x")).unwrap();
        value["to"] = if target == "node" { serde_json::json!({"kind":"node","id":"node"}) } else { serde_json::json!({"kind":"core"}) };
        value["session"] = serde_json::json!(session); value["note"] = serde_json::json!(note);
        let reply = call(&mut control, id, Message::FileOffer(serde_json::from_value(value).unwrap())).await;
        assert!(matches!(reply, Message::FileReject(_)), "{id}: {reply:?}");
        let count:i64 = db.query_row("SELECT count(*) FROM file_transfers WHERE id=?1", [id], |r| r.get(0)).unwrap();
        assert_eq!(count,0); assert!(!tmp.path().join("state/files").join(format!("{id}.part")).exists());
    }
    server.shutdown().await;
}

#[tokio::test]
async fn session_offer_resolves_node_cwd_and_rejects_missing() {
    let (tmp, store, server, mut control) = fixture().await;
    let mut node = connect_node(&tmp, &store, &server).await;
    let node_task = tokio::spawn(async move {
        let mut completed = 0;
        let mut lists = 0;
        loop {
            let event = tokio::time::timeout(Duration::from_secs(8), node.next()).await.unwrap().unwrap();
            let Event::Message(envelope) = event else { continue };
            let reply = match envelope.message {
                Message::SessionList(_) => {
                    lists += 1;
                    let sessions = [("unix", "/home/user/project"), ("windows", "C:\\Users\\User\\project")].into_iter().map(|(id,cwd)| SessionInfo { id:id.into(), title:id.into(), cwd:cwd.into(), state:"idle".into(), since:serde_json::json!(0) }).collect();
                    Message::SessionListResult(SessionListResult { sessions })
                },
                Message::FileOffer(o) => {
                    assert_eq!(o.session, None); assert_eq!(o.note, None);
                    let expected = if o.transfer_id == "unix-offer" { "/home/user/project/.nova/recibidos/" } else { "C:\\Users\\User\\project\\.nova\\recibidos\\" };
                    assert_eq!(o.path.as_deref(), Some(expected));
                    Message::FileAccept(FileAccept { transfer_id:o.transfer_id, offset:0 })
                },
                Message::FileChunk(c) => { assert_eq!(STANDARD.decode(c.data).unwrap(), b"x"); Message::FileAck(FileAck { transfer_id:c.transfer_id, offset:1 }) },
                Message::FileDone(d) => { completed += 1; Message::FileResult(FileResult { transfer_id:d.transfer_id, ok:true, path:Some("/final/test.pdf".into()), error:None }) },
                _ => continue,
            };
            node.send(&Envelope::new("session-reply", "node", Some(envelope.id), reply)).await.unwrap();
            if completed == 2 && lists == 3 { break; }
        }
    });
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    for (id, session, expected) in [("unix-offer", "unix", Some("/home/user/project/.nova/recibidos/")), ("win-offer", "windows", Some("C:\\Users\\User\\project\\.nova\\recibidos\\")), ("missing-offer", "missing", None)] {
        let mut value = serde_json::to_value(offer(id, b"x")).unwrap();
        value["to"] = serde_json::json!({"kind":"node","id":"node"});
        value["session"] = serde_json::json!(session);
        value["note"] = serde_json::json!("hola");
        value["path"] = serde_json::json!("/untrusted");
        let o: FileOffer = serde_json::from_value(value).unwrap();
        let reply = call(&mut control, id, Message::FileOffer(o)).await;
        if let Some(expected) = expected {
            assert!(matches!(reply, Message::FileAccept(_)), "{reply:?}");
            let record: (String,String,String) = db.query_row("SELECT path,session,note FROM file_transfers WHERE id=?1", [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
            assert_eq!(record, (expected.into(), session.into(), "hola".into()));
            assert!(matches!(call(&mut control, &format!("chunk-{id}"), Message::FileChunk(FileChunk { transfer_id:id.into(), offset:0, data:STANDARD.encode(b"x") })).await, Message::FileAck(_)));
            assert!(matches!(call(&mut control, &format!("done-{id}"), Message::FileDone(FileDone { transfer_id:id.into() })).await, Message::FileResult(FileResult { ok:true, .. })) );
        } else {
            assert!(matches!(reply, Message::FileReject(ref r) if r.message == "La sesión no existe en ese equipo"), "{reply:?}");
            let count:i64 = db.query_row("SELECT count(*) FROM file_transfers WHERE id=?1", [id], |r| r.get(0)).unwrap();
            assert_eq!(count, 0);
            assert!(!tmp.path().join("state/files").join(format!("{id}.part")).exists());
        }
    }
    node_task.await.unwrap();
    server.shutdown().await;
}

async fn connect_control_b(tmp: &tempfile::TempDir, store: &Store, server: &serve::ServeHandle) -> nova_link::Session {
    connect_control_b_with_dial(tmp, store, server).await.0
}
async fn connect_control_b_with_dial(
    tmp: &tempfile::TempDir, store: &Store, server: &serve::ServeHandle,
) -> (nova_link::Session, Dialer, Hello) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "control-b", nova_pki::Role::Control, now).unwrap();
    store.insert_node(&Node { id:"control-b".into(), display_name:"control-b".into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:key.spki_fingerprint(), role:Role::Control, status:NodeStatus::Offline, bound_at:now, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    store.insert_certificate(&Certificate { serial:cert.serial.clone(), node_id:"control-b".into(), role:Role::Control, fingerprint:key.spki_fingerprint(), bundle_sent_at:Some(now), not_before:cert.not_before, not_after:cert.not_after, revoked_at:None, revoke_reason:None }).unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls), nova_link::Config::new("control-b"));
    let hello = Hello { node_id:"control-b".into(), client_version:"1".into(), protocol_version:1, os:"linux".into(), child_nodes:vec![], protocol_minor:PROTOCOL_MINOR, app:Some("control".into()), capabilities:Some(Capabilities { audio_out: Some(Default::default()), ..Default::default() }) };
    let session = dial.connect(&hello, Some(1)).await.unwrap().0;
    (session, dial, hello)
}

async fn connect_board(
    tmp: &tempfile::TempDir, store: &Store, server: &serve::ServeHandle,
) -> nova_link::Session {
    connect_board_with_dial(tmp, store, server).await.0
}
async fn connect_board_with_dial(
    tmp: &tempfile::TempDir, store: &Store, server: &serve::ServeHandle,
) -> (nova_link::Session, Dialer, Hello) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "board", nova_pki::Role::Control, now)
        .unwrap();
    store.insert_node(&Node { id:"board".into(), display_name:"board".into(), parent_id:None,
        os:"ESP32".into(), user:"u".into(), host:"h".into(), fingerprint:key.spki_fingerprint(),
        role:Role::Control, status:NodeStatus::Offline, bound_at:now, last_seen:None,
        client_version:None, inventory_json:None }).unwrap();
    store.insert_certificate(&Certificate { serial:cert.serial.clone(), node_id:"board".into(),
        role:Role::Control, fingerprint:key.spki_fingerprint(), bundle_sent_at:Some(now),
        not_before:cert.not_before, not_after:cert.not_after, revoked_at:None,
        revoke_reason:None }).unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls),
        nova_link::Config::new("board"));
    let hello = Hello { node_id:"board".into(), client_version:"1".into(), protocol_version:1,
        os:"ESP32".into(), child_nodes:vec![], protocol_minor:PROTOCOL_MINOR,
        app:Some("control".into()), capabilities:Some(Capabilities {
            audio_out:Some(Default::default()), ..Default::default()
        }) };
    let (mut client, _) = dial.connect(&hello, Some(1)).await.unwrap();
    call_as(&mut client, "board", "board-ready",
        Message::ControlAttentionList(ControlAttentionList { all:None })).await;
    (client, dial, hello)
}

#[tokio::test]
async fn board_is_not_a_file_destination() {
    let (tmp, store, server, mut control) = fixture().await;
    let _board = connect_board(&tmp, &store, &server).await;
    let mut request = offer("board-destination", b"x");
    request.to = FileParty { kind:FilePartyKind::Control, id:Some("board".into()) };
    let result = call(&mut control, "board-offer", Message::FileOffer(request)).await;
    assert!(matches!(result, Message::FileReject(_)), "{result:?}");
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let count: i64 = db.query_row("SELECT count(*) FROM file_transfers WHERE id=?1",
        ["board-destination"], |row| row.get(0)).unwrap();
    assert_eq!(count, 0);
    assert!(!tmp.path().join("state/files/board-destination.part").exists());
    server.shutdown().await;
}

#[tokio::test]
async fn startup_preserves_existing_board_delivery_across_two_starts() {
    let (tmp, store, server, mut control) = fixture().await;
    let address = server.local_addr;
    let (board, dial, hello) = connect_board_with_dial(&tmp, &store, &server).await;
    let id = "old-board-transfer";
    assert!(matches!(call(&mut control, "old-offer", Message::FileOffer(offer(id, b"x"))).await,
        Message::FileAccept(_)));
    assert!(matches!(call(&mut control, "old-chunk", Message::FileChunk(FileChunk {
        transfer_id:id.into(), offset:0, data:STANDARD.encode(b"x"),
    })).await, Message::FileAck(_)));
    assert!(matches!(call(&mut control, "old-done", Message::FileDone(FileDone {
        transfer_id:id.into(),
    })).await, Message::FileResult(FileResult { ok:true, .. })));
    drop(board);
    drop(control);
    server.shutdown().await;
    let dir = tmp.path().join("state");
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    db.execute("UPDATE file_transfers SET from_kind='core',from_id=NULL,\
        to_kind='control',to_id='board' WHERE id=?1", [id]).unwrap();
    for _ in 0..2 {
        let server = serve::start_with_announcement_config(
            Config { state_dir:dir.clone(), listen:address },
            serve::AnnouncementConfig { idle:Duration::from_secs(3600) },
        ).await.unwrap();
        let (mut board, _) = dial.connect(&hello, Some(1)).await.unwrap();
        call_as(&mut board, "board", "board-ready-again",
            Message::ControlAttentionList(ControlAttentionList { all:None })).await;
        assert!(tokio::time::timeout(Duration::from_millis(200), async {
            loop {
                if let Event::Message(e) = board.next().await.unwrap() {
                    if matches!(e.message, Message::FileOffer(_)) { break; }
                }
            }
        }).await.is_err(), "board received a file offer after restart");
        let (state, error): (String, Option<String>) = db.query_row(
            "SELECT state,error FROM file_transfers WHERE id=?1", [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(state, "received");
        assert_eq!(error, None);
        assert_eq!(std::fs::read(dir.join("files").join(format!("{id}.part"))).unwrap(), b"x");
        server.shutdown().await;
    }
}

#[tokio::test]
async fn retry_skips_board_delivery_without_sending_or_deleting() {
    let (tmp, store, server, mut sender) = fixture().await;
    let mut board = connect_board(&tmp, &store, &server).await;
    let id = "retry-board-transfer";
    assert!(matches!(call(&mut sender, "retry-board-offer",
        Message::FileOffer(offer(id, b"x"))).await, Message::FileAccept(_)));
    assert!(matches!(call(&mut sender, "retry-board-chunk", Message::FileChunk(FileChunk {
        transfer_id:id.into(), offset:0, data:STANDARD.encode(b"x"),
    })).await, Message::FileAck(_)));
    assert!(matches!(call(&mut sender, "retry-board-done", Message::FileDone(FileDone {
        transfer_id:id.into(),
    })).await, Message::FileResult(FileResult { ok:true, .. })));
    let dir = tmp.path().join("state");
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    db.execute("UPDATE file_transfers SET to_kind='control',to_id='board' WHERE id=?1", [id])
        .unwrap();
    tokio::time::pause();
    advance_with_heartbeats(&mut sender, &mut board, 65).await;
    let (state, error): (String, Option<String>) = db.query_row(
        "SELECT state,error FROM file_transfers WHERE id=?1", [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(state, "received");
    assert_eq!(error, None);
    assert_eq!(std::fs::read(dir.join("files").join(format!("{id}.part"))).unwrap(), b"x");
    assert!(tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Event::Message(e) = board.next().await.unwrap() {
                if matches!(e.message, Message::FileOffer(_)) { break; }
            }
        }
    }).await.is_err(), "board received a file offer");
    let old = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 - 86401;
    db.execute("UPDATE file_transfers SET created_at=?2 WHERE id=?1", (id, old)).unwrap();
    advance_with_heartbeats(&mut sender, &mut board, 65).await;
    let state: String = db.query_row("SELECT state FROM file_transfers WHERE id=?1", [id],
        |row| row.get(0)).unwrap();
    assert_eq!(state, "expired");
    assert!(!dir.join("files").join(format!("{id}.part")).exists());
    server.shutdown().await;
}

async fn advance_with_heartbeats(
    sender: &mut nova_link::Session, receiver: &mut nova_link::Session, seconds: u64,
) {
    for _ in 0..seconds / 5 {
        sender.send_heartbeat(0).await.unwrap();
        receiver.send_heartbeat(0).await.unwrap();
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn silent_connected_control_stops_after_five_timeouts() {
    const CHILD: &str = "NOVA_SILENT_CONTROL_RETRY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        for mode in ["reconnect", "restart"] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "silent_connected_control_stops_after_five_timeouts",
                    "--nocapture"])
                .env(CHILD, mode).output().unwrap();
            assert!(output.status.success(), "{mode}: stdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = "files: entrega silent-control detenida tras 5 tiempos de espera";
            assert_eq!(stderr.matches(message).count(), 1);
        }
        return;
    }
    let (_tmp, store, server, mut sender) = fixture().await;
    let (mut receiver, dial, hello) = connect_control_b_with_dial(&_tmp, &store, &server).await;
    call_as(&mut receiver, "control-b", "silent-ready",
        Message::ControlAttentionList(ControlAttentionList { all:None })).await;
    tokio::time::pause();
    let mut request = offer("silent-control", b"x");
    request.to = FileParty { kind:FilePartyKind::Control, id:Some("control-b".into()) };
    assert!(matches!(call(&mut sender, "silent-offer", Message::FileOffer(request)).await,
        Message::FileAccept(_)));
    assert!(matches!(call(&mut sender, "silent-chunk", Message::FileChunk(FileChunk {
        transfer_id:"silent-control".into(), offset:0, data:STANDARD.encode(b"x"),
    })).await, Message::FileAck(_)));
    assert!(matches!(call(&mut sender, "silent-done", Message::FileDone(FileDone {
        transfer_id:"silent-control".into(),
    })).await, Message::FileResult(FileResult { ok:true, .. })));
    let first = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(e) = receiver.next().await.unwrap() {
                if let Message::FileOffer(offer) = e.message { break offer; }
            }
        }
    }).await.expect("missing initial delivery attempt");
    assert_eq!(first.transfer_id, "silent-control");
    for delay in [60, 300, 900, 3600] {
        advance_with_heartbeats(&mut sender, &mut receiver, 30 + delay - 5).await;
        let early = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Event::Message(e) = receiver.next().await.unwrap() {
                    if matches!(e.message, Message::FileOffer(_)) { break; }
                }
            }
        }).await;
        assert!(early.is_err(), "offer sent before the retry pause elapsed");
        let mut next = None;
        for _ in 0..14 {
            advance_with_heartbeats(&mut sender, &mut receiver, 5).await;
            if let Ok(offer) = tokio::time::timeout(Duration::from_millis(1), async {
                loop {
                    if let Event::Message(e) = receiver.next().await.unwrap() {
                        if let Message::FileOffer(offer) = e.message { break offer; }
                    }
                }
            }).await { next = Some(offer); break; }
        }
        assert_eq!(next.expect("missing delivery attempt").transfer_id, "silent-control");
    }
    advance_with_heartbeats(&mut sender, &mut receiver, 90).await;
    advance_with_heartbeats(&mut sender, &mut receiver, 180).await;
    let sixth = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Event::Message(e) = receiver.next().await.unwrap() {
                if matches!(e.message, Message::FileOffer(_)) { break; }
            }
        }
    }).await;
    assert!(sixth.is_err(), "sixth automatic offer was sent");
    let db = rusqlite::Connection::open(_tmp.path().join("state/core.db")).unwrap();
    let state: String = db.query_row("SELECT state FROM file_transfers WHERE id=?1",
        ["silent-control"], |row| row.get(0)).unwrap();
    assert_eq!(state, "received");
    assert_eq!(std::fs::read(_tmp.path().join("state/files/silent-control.part")).unwrap(), b"x");
    if std::env::var(CHILD).unwrap() == "restart" {
        let address = server.local_addr;
        drop(receiver);
        drop(sender);
        tokio::time::resume();
        server.shutdown().await;
        let server = serve::start_with_announcement_config(
            Config { state_dir:_tmp.path().join("state"), listen:address },
            serve::AnnouncementConfig { idle:Duration::from_secs(3600) },
        ).await.unwrap();
        let (mut receiver, _) = dial.connect(&hello, Some(1)).await.unwrap();
        let offer = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Event::Message(e) = receiver.next().await.unwrap() {
                    if let Message::FileOffer(offer) = e.message { break offer; }
                }
            }
        }).await.expect("restarting core did not reset the retry limit");
        assert_eq!(offer.transfer_id, "silent-control");
        server.shutdown().await;
        return;
    }
    drop(receiver);
    let (mut receiver, _) = dial.connect(&hello, Some(1)).await.unwrap();
    advance_with_heartbeats(&mut sender, &mut receiver, 65).await;
    let retried = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(e) = receiver.next().await.unwrap() {
                if let Message::FileOffer(offer) = e.message { break offer; }
            }
        }
    }).await.expect("reconnection did not restart delivery");
    assert_eq!(retried.transfer_id, "silent-control");
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn attachment_read_survives_touch_failure() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() { eprintln!("skipping read-only attachment test as root"); return; }
    let (tmp, _store, server, mut link) = fixture().await;
    let image = tmp.path().join("state/brain/root/work/attachments/chat/image.png");
    std::fs::create_dir_all(image.parent().unwrap()).unwrap();
    std::fs::write(&image, b"image").unwrap();
    std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o444)).unwrap();
    let reply = call(&mut link, "readonly", Message::ControlFilesAttachmentRead(ControlFilesAttachmentRead { path:"attachments/chat/image.png".into(), offset:0 })).await;
    assert!(matches!(reply, Message::ControlFilesAttachmentResult(ControlFilesAttachmentResult { ok:true, data:Some(ref d), size:Some(5), mime:Some(ref m), error:None }) if d == "aW1hZ2U=" && m == "image/png"));
    server.shutdown().await;
}

#[tokio::test]
async fn attachment_read_over_control_link() {
    let (tmp, _store, server, mut link) = fixture().await;
    let work = tmp.path().join("state/brain/root/work");
    let dir = work.join("attachments/chat-1");
    std::fs::create_dir_all(&dir).unwrap();
    let data: Vec<u8> = (0..MAX_FILE_CHUNK_SIZE + 37).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.join("image.png"), &data).unwrap();
    std::fs::write(dir.join("document.pdf"), b"not an image").unwrap();
    std::fs::File::create(dir.join("large.png")).unwrap().set_len(20 * 1024 * 1024 + 1).unwrap();
    std::fs::create_dir(dir.join("directory.png")).unwrap();
    #[cfg(unix)] {
        std::fs::write(tmp.path().join("outside.png"), b"outside").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("outside.png"), dir.join("escape.png")).unwrap();
    }
    let path = "attachments/chat-1/image.png";
    let image = dir.join("image.png");
    let old = SystemTime::now() - Duration::from_secs(31 * 86400);
    std::fs::File::open(&image).unwrap().set_times(std::fs::FileTimes::new().set_modified(old)).unwrap();
    let reply = call(&mut link, "read-nonzero", Message::ControlFilesAttachmentRead(ControlFilesAttachmentRead { path:path.into(), offset:1 })).await;
    assert!(matches!(reply, Message::ControlFilesAttachmentResult(ControlFilesAttachmentResult { ok:true, .. })));
    assert_eq!(std::fs::metadata(&image).unwrap().modified().unwrap(), old);
    let mut assembled = Vec::new();
    for (index, offset) in [0, MAX_FILE_CHUNK_SIZE as u64].into_iter().enumerate() {
        let reply = call(&mut link, &format!("read-{index}"), Message::ControlFilesAttachmentRead(ControlFilesAttachmentRead { path:path.into(), offset })).await;
        let Message::ControlFilesAttachmentResult(result) = reply else { panic!("expected attachment result"); };
        assert!(result.ok); assert_eq!(result.error, None);
        assert_eq!(result.size, Some(data.len() as u64)); assert_eq!(result.mime.as_deref(), Some("image/png"));
        let chunk = STANDARD.decode(result.data.unwrap()).unwrap();
        assert_eq!(chunk.len(), if index == 0 { MAX_FILE_CHUNK_SIZE } else { 37 });
        assembled.extend(chunk);
    }
    assert_eq!(assembled, data);
    assert!(std::fs::metadata(&image).unwrap().modified().unwrap() > old);
    for (index, (name, mime)) in [("a.JPG", "image/jpeg"), ("b.jpeg", "image/jpeg"), ("c.gif", "image/gif"), ("d.webp", "image/webp")].into_iter().enumerate() {
        std::fs::write(dir.join(name), b"x").unwrap();
        let reply = call(&mut link, &format!("mime-{index}"), Message::ControlFilesAttachmentRead(ControlFilesAttachmentRead { path:format!("attachments/chat-1/{name}"), offset:0 })).await;
        assert!(matches!(reply, Message::ControlFilesAttachmentResult(ControlFilesAttachmentResult { ok:true, data:Some(ref d), size:Some(1), mime:Some(ref m), error:None }) if d == "eA==" && m == mime));
    }
    std::fs::File::create(dir.join("boundary.png")).unwrap().set_len(20 * 1024 * 1024).unwrap();
    let reply = call(&mut link, "boundary", Message::ControlFilesAttachmentRead(ControlFilesAttachmentRead { path:"attachments/chat-1/boundary.png".into(), offset:20 * 1024 * 1024 })).await;
    assert!(matches!(reply, Message::ControlFilesAttachmentResult(ControlFilesAttachmentResult { ok:true, data:Some(ref d), size:Some(20971520), mime:Some(ref m), error:None }) if d.is_empty() && m == "image/png"));
    let reply = call(&mut link, "offset-invalid", Message::ControlFilesAttachmentRead(ControlFilesAttachmentRead { path:path.into(), offset:data.len() as u64 + 1 })).await;
    assert!(matches!(reply, Message::ControlFilesAttachmentResult(ControlFilesAttachmentResult { ok:false, data:None, size:None, mime:None, error:Some(ref e) }) if e == "Adjunto no disponible"));
    let mut rejected = vec!["../outside.png".to_owned(), "/attachments/chat-1/image.png".into(), "attachments/../image.png".into(), "attachments/chat-1/../image.png".into(), "attachments/chat-1/document.pdf".into(), "attachments/chat-1/large.png".into(), "attachments/chat-1/directory.png".into(), "attachments/chat-1/missing.png".into(), "attachments/bad id/image.png".into(), format!("attachments/{}/image.png", "x".repeat(129)), "attachments/chat-1/nested/image.png".into()];
    #[cfg(unix)] rejected.push("attachments/chat-1/escape.png".into());
    for (index, path) in rejected.into_iter().enumerate() {
        let reply = call(&mut link, &format!("invalid-{index}"), Message::ControlFilesAttachmentRead(ControlFilesAttachmentRead { path, offset:0 })).await;
        assert!(matches!(reply, Message::ControlFilesAttachmentResult(ControlFilesAttachmentResult { ok:false, data:None, size:None, mime:None, error:Some(ref e) }) if e == "Adjunto no disponible"), "{reply:?}");
    }
    assert!(matches!(call(&mut link,"targets-preserved",Message::ControlFilesTargets(ControlFilesTargets {})).await, Message::ControlFilesTargetsResult(_)));
    server.shutdown().await;
}

async fn control_delivery(online: bool) {
    let (tmp, store, server, mut sender) = fixture().await;
    let mut receiver = if online { Some(connect_control_b(&tmp, &store, &server).await) } else { None };
    let data: Vec<u8> = (0..600*1024).map(|i| (i % 251) as u8).collect();
    let mut o = offer("control-delivery", &data);
    o.to = FileParty { kind:FilePartyKind::Control, id:Some("control-b".into()) };
    assert!(matches!(call(&mut sender,"offer-b",Message::FileOffer(o)).await,Message::FileAccept(_)));
    for (i, chunk) in data.chunks(MAX_FILE_CHUNK_SIZE).enumerate() {
        assert!(matches!(call(&mut sender,&format!("upload-b-{i}"),Message::FileChunk(FileChunk { transfer_id:"control-delivery".into(),offset:(i*MAX_FILE_CHUNK_SIZE) as u64,data:STANDARD.encode(chunk) })).await,Message::FileAck(_)));
    }
    assert!(matches!(call(&mut sender,"finish-b",Message::FileDone(FileDone { transfer_id:"control-delivery".into() })).await,Message::FileResult(FileResult { ok:true,.. })));
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    if !online {
        tokio::time::timeout(Duration::from_secs(5), async { loop { let row:(String,Option<String>)=db.query_row("SELECT state,error FROM file_transfers WHERE id='control-delivery'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap(); if row == ("received".into(),Some("offline".into())) { break; } tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
        receiver = Some(connect_control_b(&tmp, &store, &server).await);
    }
    let mut receiver = receiver.unwrap();
    let mut bytes = Vec::new(); let mut chunks = 0;
    loop {
        let envelope = match tokio::time::timeout(Duration::from_secs(5),receiver.next()).await.unwrap().unwrap() { Event::Message(e) => e, _ => continue };
        let reply = match envelope.message {
            Message::FileOffer(o) => Message::FileAccept(FileAccept { transfer_id:o.transfer_id, offset:0 }),
            Message::FileChunk(c) => { assert_eq!(c.offset,bytes.len() as u64); bytes.extend(STANDARD.decode(&c.data).unwrap()); chunks+=1; Message::FileAck(FileAck { transfer_id:c.transfer_id,offset:bytes.len() as u64 }) },
            Message::FileDone(d) => Message::FileResult(FileResult { transfer_id:d.transfer_id,ok:true,path:Some("/inbox/test.pdf".into()),error:None }),
            _ => continue,
        };
        let done=matches!(reply,Message::FileResult(_));
        receiver.send(&Envelope::new("b-reply","control-b",Some(envelope.id),reply)).await.unwrap();
        if done { break; }
    }
    assert_eq!(chunks,3); assert_eq!(bytes,data);
    loop { if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(5),sender.next()).await.unwrap().unwrap() { if let Message::FileStatus(s)=e.message { assert_eq!(s.transfer_id,"control-delivery"); assert_eq!(s.state,"delivered"); break; } } }
    let state:String=db.query_row("SELECT state FROM file_transfers WHERE id='control-delivery'",[],|r|r.get(0)).unwrap(); assert_eq!(state,"delivered");
    assert!(!tmp.path().join("state/files/control-delivery.part").exists());
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn operator_file_send_rejects_missing_and_wrong_token() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, _store, server, _control) = fixture().await;
    for actor in ["operator", "mcp", "control", "other"] {
        for token in [None, Some("wrong")] {
            let mut request = serde_json::json!({"id":7,"op":"file","actor":actor,"action":"send","to":"control","path":"x"});
            if let Some(token) = token { request["brain_token"] = token.into(); }
            let mut socket = tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
            socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let mut line = String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
            let response: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response, serde_json::json!({"id":7,"ok":false,"error":{"code":"forbidden","message":"Los archivos solo están disponibles para Nova"}}));
        }
    }
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let count: i64 = db.query_row("SELECT count(*) FROM file_transfers", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn operator_sends_workspace_file_to_control() {
    use tokio::io::{AsyncBufReadExt,AsyncWriteExt,BufReader};
    const CHILD: &str = "NOVA_FILE_SEND_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let tmp=tempfile::tempdir().unwrap();
        let executable=tmp.path().join("file-test"); std::fs::copy(std::env::current_exe().unwrap(),&executable).unwrap();
        std::fs::write(tmp.path().join("nova"),"placeholder").unwrap();
        let out=std::process::Command::new(executable).args(["--exact","operator_sends_workspace_file_to_control","--nocapture"]).env(CHILD,"1").output().unwrap();
        assert!(out.status.success(),"stdout: {}\nstderr: {}",String::from_utf8_lossy(&out.stdout),String::from_utf8_lossy(&out.stderr)); return;
    }
    let (tmp,_store,server,mut control)=fixture().await;
    let mut board = connect_board(&tmp, &_store, &server).await;
    let work=tmp.path().join("state/brain/root/work"); std::fs::create_dir_all(&work).unwrap(); std::fs::write(work.join("doc.pdf"),b"hello").unwrap();
    let config=tmp.path().join("state/brain/root/.gentle-shell/agent/mcp.json");
    let token=tokio::time::timeout(Duration::from_secs(10),async { loop {
        if let Ok(bytes)=std::fs::read(&config) { if let Ok(v)=serde_json::from_slice::<serde_json::Value>(&bytes) { if let Some(token)=v["mcpServers"]["nova"]["env"]["NOVA_BRAIN_TOKEN"].as_str() { break token.to_owned(); } } }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }}).await.unwrap();
    let db=rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let invalid_cases = [
        (serde_json::json!({"action":"send","to":"node:node","path":"doc.pdf","note":"hola"}), "La nota requiere una sesión"),
        (serde_json::json!({"action":"send","to":"control","path":"doc.pdf","session":"agent"}), "Destino inválido"),
        (serde_json::json!({"action":"send","to":"node:node","path":"doc.pdf","session":""}), "Sesión inválida"),
        (serde_json::json!({"action":"send","to":"node:node","path":"doc.pdf","session":"agent","note":"x".repeat(4097)}), "Nota inválida"),
        (serde_json::json!({"action":"fetch","node":"node","to":"nova","path":"/doc.pdf","session":"agent"}), "Metadatos de sesión inválidos"),
        (serde_json::json!({"action":"fetch","node":"node","to":"nova","path":"/doc.pdf","note":"hola"}), "Metadatos de sesión inválidos"),
        (serde_json::json!({"action":"send","to":"control:board","path":"doc.pdf"}),
            "Destino inválido"),
        (serde_json::json!({"action":"fetch","node":"node","to":"control:board",
            "path":"/doc.pdf"}), "Destino inválido"),
    ];
    for (fields, message) in invalid_cases {
        let mut request=serde_json::json!({"id":99,"op":"file","actor":"mcp","brain_token":token});
        request.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        let mut socket=tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
        socket.write_all(format!("{request}\n").as_bytes()).await.unwrap(); let mut line=String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
        let response:serde_json::Value=serde_json::from_str(&line).unwrap();
        assert_eq!(response,serde_json::json!({"id":99,"ok":false,"error":{"code":"invalid","message":message}}));
        let count:i64=db.query_row("SELECT count(*) FROM file_transfers",[],|r|r.get(0)).unwrap(); assert_eq!(count,0);
    }
    let receiver=tokio::spawn(async move {
        let mut bytes=Vec::new();
        loop {
            let envelope=match tokio::time::timeout(Duration::from_secs(5),control.next()).await.unwrap().unwrap() { Event::Message(e)=>e,_=>continue };
            let reply=match envelope.message {
                Message::FileOffer(o)=>{ assert_eq!(o.from.kind,FilePartyKind::Core); Message::FileAccept(FileAccept { transfer_id:o.transfer_id,offset:0 }) },
                Message::FileChunk(c)=>{ bytes.extend(STANDARD.decode(&c.data).unwrap()); Message::FileAck(FileAck { transfer_id:c.transfer_id,offset:bytes.len() as u64 }) },
                Message::FileDone(d)=>Message::FileResult(FileResult { transfer_id:d.transfer_id,ok:true,path:Some("/inbox/doc.pdf".into()),error:None }),
                _=>continue,
            };
            let done=matches!(reply,Message::FileResult(_)); control.send(&Envelope::new("reply","control",Some(envelope.id),reply)).await.unwrap(); if done { return (bytes, control); }
        }
    });
    let mut socket=tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
    let request=serde_json::json!({"id":7,"op":"file","actor":"mcp","action":"send","to":"control","path":"doc.pdf","brain_token":token});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap(); let mut line=String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
    let response:serde_json::Value=serde_json::from_str(&line).unwrap(); assert_eq!(response["ok"],true,"{response}");
    let transfers=response["transfers"].as_array().unwrap(); assert_eq!(transfers.len(),1); assert_eq!(transfers[0]["to"],"control:control");
    assert!(tokio::time::timeout(Duration::from_millis(200), async {
        loop {
            if let Event::Message(e) = board.next().await.unwrap() {
                if matches!(e.message, Message::FileOffer(_)) { break; }
            }
        }
    }).await.is_err(), "board received a file offer");
    let id=transfers[0]["transfer_id"].as_str().unwrap();
    let (received,control)=receiver.await.unwrap(); assert_eq!(received,b"hello");
    let db=rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    tokio::time::timeout(Duration::from_secs(5),async { loop { let state:String=db.query_row("SELECT state FROM file_transfers WHERE id=?1",[id],|r|r.get(0)).unwrap(); if state=="delivered" { break; } tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    let mut node=connect_node(&tmp,&_store,&server).await;
    let session_receiver = tokio::spawn(async move {
        let mut bytes=Vec::new();
        loop {
            let envelope=match tokio::time::timeout(Duration::from_secs(8),node.next()).await.unwrap().unwrap() { Event::Message(e)=>e,_=>continue };
            let reply=match envelope.message {
                Message::SessionList(_) => Message::SessionListResult(SessionListResult { sessions:vec![SessionInfo { id:"brain-session".into(), title:"title".into(), cwd:"/workspace".into(), state:"idle".into(), since:serde_json::json!(0) }] }),
                Message::FileOffer(o) => { assert_eq!(o.path.as_deref(),Some("/workspace/.nova/recibidos/")); assert_eq!(o.session,None); assert_eq!(o.note,None); Message::FileAccept(FileAccept { transfer_id:o.transfer_id,offset:0 }) },
                Message::FileChunk(c) => { bytes.extend(STANDARD.decode(&c.data).unwrap()); Message::FileAck(FileAck { transfer_id:c.transfer_id,offset:bytes.len() as u64 }) },
                Message::FileDone(d) => Message::FileResult(FileResult { transfer_id:d.transfer_id,ok:true,path:Some("/workspace/.nova/recibidos/doc.pdf".into()),error:None }),
                Message::SessionSend(s) => { assert_eq!(s.session,"brain-session"); assert!(s.message.contains("Nota: hola")); Message::SessionSendResult(SessionSendResult { accepted:true }) },
                _ => continue,
            };
            let done=matches!(reply,Message::SessionSendResult(_)); node.send(&Envelope::new("reply","node",Some(envelope.id),reply)).await.unwrap(); if done { return (bytes,node); }
        }
    });
    let mut socket=tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
    let request=serde_json::json!({"id":70,"op":"file","actor":"mcp","action":"send","to":"node:node","path":"doc.pdf","dest_path":"/untrusted","session":"brain-session","note":"hola","brain_token":token});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap(); let mut line=String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
    let response:serde_json::Value=serde_json::from_str(&line).unwrap(); assert_eq!(response["ok"],true,"{response}");
    assert_eq!(response["path"], "/workspace/.nova/recibidos/doc.pdf"); assert_eq!(response["notified"], true);
    let metadata:(String,String)=db.query_row("SELECT session,note FROM file_transfers WHERE session='brain-session'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap(); assert_eq!(metadata,("brain-session".into(),"hola".into()));
    let (received,mut node)=session_receiver.await.unwrap(); assert_eq!(received,b"hello");
    let failed_receiver = tokio::spawn(async move {
        let mut bytes=Vec::new();
        loop {
            let envelope=match tokio::time::timeout(Duration::from_secs(8),node.next()).await.unwrap().unwrap() { Event::Message(e)=>e,_=>continue };
            let reply=match envelope.message {
                Message::SessionList(_) => Message::SessionListResult(SessionListResult { sessions:vec![SessionInfo { id:"brain-session".into(), title:"title".into(), cwd:"/workspace".into(), state:"idle".into(), since:serde_json::json!(0) }] }),
                Message::FileOffer(o) => Message::FileAccept(FileAccept { transfer_id:o.transfer_id, offset:0 }),
                Message::FileChunk(c) => { bytes.extend(STANDARD.decode(&c.data).unwrap()); Message::FileAck(FileAck { transfer_id:c.transfer_id,offset:bytes.len() as u64 }) },
                Message::FileDone(d) => Message::FileResult(FileResult { transfer_id:d.transfer_id,ok:true,path:Some("/workspace/.nova/recibidos/doc (1).pdf".into()),error:None }),
                Message::SessionSend(_) => Message::SessionSendResult(SessionSendResult { accepted:false }),
                _ => continue,
            };
            let done=matches!(reply,Message::SessionSendResult(_)); node.send(&Envelope::new("reply","node",Some(envelope.id),reply)).await.unwrap(); if done { return (bytes,node); }
        }
    });
    let mut socket=tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
    let request=serde_json::json!({"id":71,"op":"file","actor":"mcp","action":"send","to":"node:node","path":"doc.pdf","session":"brain-session","brain_token":token});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap(); let mut line=String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
    let response:serde_json::Value=serde_json::from_str(&line).unwrap();
    assert_eq!(response["ok"],false); assert_eq!(response["error"]["message"],"Archivo entregado, pero no se pudo avisar a la sesión: la sesión rechazó el mensaje");
    let (received,mut node)=failed_receiver.await.unwrap(); assert_eq!(received,b"hello");
    let mut socket=tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
    let request=serde_json::json!({"id":8,"op":"file","actor":"mcp","action":"fetch","node":"node","path":"/source/doc.pdf","to":"nova","brain_token":token});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap(); let mut line=String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
    let response:serde_json::Value=serde_json::from_str(&line).unwrap(); assert_eq!(response["ok"],true,"{response}");
    let transfers=response["transfers"].as_array().unwrap(); assert_eq!(transfers.len(),1); assert_eq!(transfers[0]["to"],"nova");
    let id=transfers[0]["transfer_id"].as_str().unwrap().to_owned();
    let fetch=loop { if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(5),node.next()).await.unwrap().unwrap() { if let Message::FileFetch(f)=e.message { break f; } } };
    assert_eq!(fetch.transfer_id,id); assert_eq!(fetch.path,"/source/doc.pdf"); assert_eq!(fetch.to,FileParty { kind:FilePartyKind::Core,id:None }); assert_eq!(fetch.dest_path,None);
    let data=b"fetched"; let mut upload=offer(&id,data); upload.from=FileParty { kind:FilePartyKind::Node,id:Some("node".into()) };
    assert!(matches!(call_as(&mut node,"node","fetch-offer",Message::FileOffer(upload)).await,Message::FileAccept(_)));
    assert!(matches!(call_as(&mut node,"node","fetch-chunk",Message::FileChunk(FileChunk { transfer_id:id.clone(),offset:0,data:STANDARD.encode(data) })).await,Message::FileAck(_)));
    assert!(matches!(call_as(&mut node,"node","fetch-done",Message::FileDone(FileDone { transfer_id:id.clone() })).await,Message::FileResult(FileResult { ok:true,.. })));
    assert_eq!(std::fs::read(work.join("attachments/inbox/test.pdf")).unwrap(),data);
    let state:String=db.query_row("SELECT state FROM file_transfers WHERE id=?1",[&id],|r|r.get(0)).unwrap(); assert_eq!(state,"delivered");
    let mut control_b=connect_control_b(&tmp,&_store,&server).await;
    assert!(matches!(call_as(&mut control_b,"control-b","ready-b",Message::ControlAttentionList(ControlAttentionList { all:None })).await,Message::ControlAttentionListResult(_)));
    let mut socket=tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
    let request=serde_json::json!({"id":9,"op":"file","actor":"mcp","action":"fetch","node":"node","path":"/source/doc.pdf","to":"control","brain_token":token});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap(); let mut line=String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
    let response:serde_json::Value=serde_json::from_str(&line).unwrap(); assert_eq!(response["ok"],true,"{response}"); assert_eq!(response["errors"],serde_json::json!([]));
    let transfers=response["transfers"].as_array().unwrap(); assert_eq!(transfers.len(),2); assert_eq!(transfers[0]["to"],"control:control"); assert_eq!(transfers[1]["to"],"control:control-b");
    for entry in transfers { let fetched=loop { if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(5),node.next()).await.unwrap().unwrap() { if let Message::FileFetch(f)=e.message { break f; } } }; assert_eq!(fetched.transfer_id,entry["transfer_id"].as_str().unwrap()); assert_eq!(fetched.to.id.as_deref(),entry["to"].as_str().unwrap().strip_prefix("control:")); }
    let mut socket=tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
    let request=serde_json::json!({"id":10,"op":"file","actor":"mcp","action":"send","to":"control","path":"missing.pdf","brain_token":token});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap(); let mut line=String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
    let response:serde_json::Value=serde_json::from_str(&line).unwrap(); assert_eq!(response["ok"],false); assert_eq!(response["transfers"],serde_json::json!([]));
    let errors=response["errors"].as_array().unwrap(); assert_eq!(errors.len(),2); assert_eq!(errors[0]["to"],"control:control"); assert_eq!(errors[1]["to"],"control:control-b"); assert!(errors.iter().all(|e|e["error"].as_str().is_some_and(|s|!s.is_empty())));
    let mut socket=tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
    let request=serde_json::json!({"id":12,"op":"file","actor":"mcp","action":"send","to":"node:node","path":"missing.pdf","brain_token":token});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap(); let mut line=String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
    let response:serde_json::Value=serde_json::from_str(&line).unwrap();
    assert_eq!(response["ok"],false); assert_eq!(response["transfers"],serde_json::json!([]));
    assert_eq!(response["errors"].as_array().unwrap().len(),1); assert_eq!(response["errors"][0]["to"],"node:node");
    assert!(response["errors"][0]["error"].as_str().is_some_and(|s|!s.is_empty()));
    let count_before:i64=db.query_row("SELECT count(*) FROM file_fetches",[],|r|r.get(0)).unwrap();
    let mut socket=tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock")).await.unwrap();
    let request=serde_json::json!({"id":11,"op":"file","actor":"mcp","action":"fetch","node":"missing","path":"/source/doc.pdf","to":"nova","brain_token":token});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap(); let mut line=String::new(); BufReader::new(socket).read_line(&mut line).await.unwrap();
    let response:serde_json::Value=serde_json::from_str(&line).unwrap(); assert_eq!(response["ok"],false); assert_eq!(response["transfers"],serde_json::json!([])); assert_eq!(response["errors"].as_array().unwrap().len(),1);
    let count_after:i64=db.query_row("SELECT count(*) FROM file_fetches",[],|r|r.get(0)).unwrap(); assert_eq!(count_after,count_before);
    drop(control);
    drop(control_b);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if ["control", "control-b"].iter().all(|id| {
                _store.get_node(id).unwrap().status == NodeStatus::Offline
            }) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let mut socket=tokio::net::UnixStream::connect(tmp.path().join("state/operator.sock"))
        .await.unwrap();
    let request=serde_json::json!({"id":13,"op":"file","actor":"mcp","action":"send",
        "to":"control","path":"doc.pdf","brain_token":token});
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let mut line=String::new();
    BufReader::new(socket).read_line(&mut line).await.unwrap();
    let response:serde_json::Value=serde_json::from_str(&line).unwrap();
    assert_eq!(response["error"]["message"], "No hay controles disponibles para recibir archivos");
    server.shutdown().await;
}

static PREVIEW_SUCCESS_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PREVIEW_FAILURE_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn preview_success(input: &std::path::Path, work: &std::path::Path, timeout: Duration) -> Result<std::path::PathBuf, String> {
    PREVIEW_SUCCESS_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(input.file_name().unwrap(), "input.docx");
    assert_eq!(std::fs::read(input).unwrap(), b"office document");
    assert_eq!(timeout, Duration::from_secs(60));
    let dir = work.join("fake-conversion");
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("report.pdf");
    std::fs::write(&pdf, b"%PDF-test").unwrap();
    Ok(pdf)
}
fn preview_failure(_: &std::path::Path, _: &std::path::Path, _: Duration) -> Result<std::path::PathBuf, String> {
    PREVIEW_FAILURE_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    Err("conversion failed".into())
}

async fn office_control_delivery(success: bool) {
    let (tmp, store, server, mut sender) = fixture().await;
    let work = tmp.path().join("state/files/preview-work");
    server.set_office_converter_for_test(work.clone(), Some(if success { preview_success } else { preview_failure }));
    let mut receiver = connect_control_b(&tmp, &store, &server).await;
    let data = b"office document";
    let mut o = offer("office-original", data);
    o.name = "report.docx".into();
    o.mime = "application/vnd.openxmlformats-officedocument.wordprocessingml.document".into();
    o.to = FileParty { kind:FilePartyKind::Control, id:Some("control-b".into()) };
    assert!(matches!(call(&mut sender,"office-offer",Message::FileOffer(o)).await,Message::FileAccept(_)));
    assert!(matches!(call(&mut sender,"office-chunk",Message::FileChunk(FileChunk { transfer_id:"office-original".into(),offset:0,data:STANDARD.encode(data) })).await,Message::FileAck(_)));
    assert!(matches!(call(&mut sender,"office-done",Message::FileDone(FileDone { transfer_id:"office-original".into() })).await,Message::FileResult(FileResult { ok:true,.. })));
    let mut received = Vec::new();
    let mut current: Option<(FileOffer, Vec<u8>)> = None;
    loop {
        let event = match tokio::time::timeout(Duration::from_secs(3),receiver.next()).await { Ok(Ok(e)) => e, _ => break };
        let Event::Message(envelope) = event else { continue };
        let reply = match envelope.message {
            Message::FileOffer(o) => { let id=o.transfer_id.clone(); assert!(current.replace((o,Vec::new())).is_none()); Message::FileAccept(FileAccept { transfer_id:id,offset:0 }) },
            Message::FileChunk(c) => { let (_, bytes)=current.as_mut().unwrap(); assert_eq!(c.offset,bytes.len() as u64); bytes.extend(STANDARD.decode(&c.data).unwrap()); Message::FileAck(FileAck { transfer_id:c.transfer_id,offset:bytes.len() as u64 }) },
            Message::FileDone(d) => { let item=current.take().unwrap(); assert_eq!(d.transfer_id,item.0.transfer_id); received.push(item); Message::FileResult(FileResult { transfer_id:d.transfer_id,ok:true,path:Some("/inbox/file".into()),error:None }) },
            _ => continue,
        };
        receiver.send(&Envelope::new("b-reply","control-b",Some(envelope.id),reply)).await.unwrap();
    }
    received.sort_by(|a,b| a.0.name.cmp(&b.0.name));
    assert_eq!(received.len(), if success { 2 } else { 1 });
    let calls = if success { &PREVIEW_SUCCESS_CALLS } else { &PREVIEW_FAILURE_CALLS };
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(received[0].0.name,"report.docx"); assert_eq!(received[0].1,data);
    if success { assert_eq!(received[1].0.name,"report.vista-previa.pdf"); assert_eq!(received[1].0.mime,"application/pdf"); assert_eq!(received[1].1,b"%PDF-test"); }
    if work.exists() { assert_eq!(std::fs::read_dir(&work).unwrap().count(),0); }
    server.set_office_converter_for_test(work,None);
    server.shutdown().await;
}
#[tokio::test]
async fn office_preview_delivered_to_control() { office_control_delivery(true).await; }
#[tokio::test]
async fn office_preview_failure_still_delivers_original() { office_control_delivery(false).await; }

#[tokio::test]
async fn delivers_control_upload_to_online_control() { control_delivery(true).await; }
#[tokio::test]
async fn delivers_control_upload_when_control_connects() { control_delivery(false).await; }

async fn node_delivery(reject: Option<&'static str>) {
    let (tmp, store, server, mut control) = fixture().await;
    let mut node = connect_node(&tmp, &store, &server).await;
    let receiver = tokio::spawn(async move {
        let mut chunks = Vec::new();
        loop {
            let envelope = match tokio::time::timeout(Duration::from_secs(5), node.next()).await.unwrap().unwrap() { Event::Message(e) => e, _ => continue };
            let reply = match envelope.message {
                Message::FileOffer(o) if reject.is_some() => Message::FileReject(FileReject { transfer_id:o.transfer_id, code:reject.unwrap().into(), message:"no".into() }),
                Message::FileOffer(o) => Message::FileAccept(FileAccept { transfer_id:o.transfer_id, offset:0 }),
                Message::FileChunk(c) => { let bytes = STANDARD.decode(&c.data).unwrap(); assert_eq!(c.offset as usize, chunks.iter().map(Vec::len).sum::<usize>()); let offset = c.offset + bytes.len() as u64; chunks.push(bytes); Message::FileAck(FileAck { transfer_id:c.transfer_id, offset }) },
                Message::FileDone(d) => Message::FileResult(FileResult { transfer_id:d.transfer_id, ok:true, path:Some("/destination/test.pdf".into()), error:None }),
                _ => continue,
            };
            let done = reject.is_some() || matches!(reply, Message::FileResult(_));
            node.send(&Envelope::new("node-reply", "node", Some(envelope.id), reply)).await.unwrap();
            if done { return chunks; }
        }
    });
    let data: Vec<u8> = (0..600*1024).map(|i| (i % 251) as u8).collect();
    let mut o = offer("node-delivery", &data); o.to = FileParty { kind:FilePartyKind::Node, id:Some("node".into()) };
    assert!(matches!(call(&mut control, "offer-node", Message::FileOffer(o)).await, Message::FileAccept(_)));
    for (i, chunk) in data.chunks(MAX_FILE_CHUNK_SIZE).enumerate() {
        assert!(matches!(call(&mut control, &format!("upload-{i}"), Message::FileChunk(FileChunk { transfer_id:"node-delivery".into(), offset:(i*MAX_FILE_CHUNK_SIZE) as u64, data:STANDARD.encode(chunk) })).await, Message::FileAck(_)));
    }
    assert!(matches!(call(&mut control, "finish-node", Message::FileDone(FileDone { transfer_id:"node-delivery".into() })).await, Message::FileResult(FileResult { ok:true, .. })));
    let chunks = receiver.await.unwrap();
    if reject.is_none() { assert_eq!(chunks.len(), 3); assert_eq!(chunks.concat(), data); }
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let expected = match reject { None => "delivered", Some("busy" | "offline") => "received", Some(_) => "failed" };
    tokio::time::timeout(Duration::from_secs(5), async { loop { let state: String = db.query_row("SELECT state FROM file_transfers WHERE id='node-delivery'", [], |r| r.get(0)).unwrap(); if state == expected { break; } tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    assert_eq!(tmp.path().join("state/files/node-delivery.part").exists(), matches!(reject, Some("busy" | "offline")));
    if reject.is_some() {
        let error: String = db.query_row("SELECT error FROM file_transfers WHERE id='node-delivery'", [], |r|r.get(0)).unwrap();
        assert_eq!(error, "no");
    }
    if reject.is_none() {
        let persisted: i64 = db.query_row("SELECT count(*) FROM tasks WHERE kind='file.chunk' AND instr(request_json, ?1) > 0", [STANDARD.encode(&data[..MAX_FILE_CHUNK_SIZE])], |r| r.get(0)).unwrap();
        assert_eq!(persisted, 0, "delivered file content must not remain in task records");
    }
    server.shutdown().await;
}

#[tokio::test]
async fn node_destination_policy() {
    let (tmp, store, server, mut control) = fixture().await;
    let mut node = connect_node(&tmp, &store, &server).await;
    let mut o = offer("node-forbidden", b"x");
    o.from = FileParty { kind:FilePartyKind::Node, id:Some("node".into()) };
    o.to = FileParty { kind:FilePartyKind::Node, id:Some("other".into()) };
    o.path = Some("/tmp/chosen".into());
    assert!(matches!(call_as(&mut node, "node", "forbidden", Message::FileOffer(o.clone())).await, Message::FileReject(r) if r.code == "forbidden" && r.message == "Ese equipo no puede enviar archivos a ese destino"));
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let count: i64 = db.query_row("SELECT count(*) FROM file_transfers WHERE id='node-forbidden'", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
    o.transfer_id = "node-core".into(); o.to = FileParty { kind:FilePartyKind::Core, id:None };
    assert!(matches!(call_as(&mut node, "node", "core", Message::FileOffer(o.clone())).await, Message::FileAccept(_)));
    let path: Option<String> = db.query_row("SELECT path FROM file_transfers WHERE id='node-core'", [], |r| r.get(0)).unwrap();
    assert_eq!(path, None);
    assert!(matches!(call_as(&mut node, "node", "core-resume", Message::FileOffer(o.clone())).await, Message::FileAccept(_)));
    o.transfer_id = "node-control".into(); o.to = FileParty { kind:FilePartyKind::Control, id:Some("control".into()) };
    assert!(matches!(call_as(&mut node, "node", "control", Message::FileOffer(o.clone())).await, Message::FileAccept(_)));
    let path: Option<String> = db.query_row("SELECT path FROM file_transfers WHERE id='node-control'", [], |r| r.get(0)).unwrap();
    assert_eq!(path, None);
    o.transfer_id = "control-node-path".into(); o.from = FileParty { kind:FilePartyKind::Control, id:Some("control".into()) }; o.to = FileParty { kind:FilePartyKind::Node, id:Some("node".into()) };
    assert!(matches!(call(&mut control, "control-node", Message::FileOffer(o)).await, Message::FileAccept(_)));
    let path: Option<String> = db.query_row("SELECT path FROM file_transfers WHERE id='control-node-path'", [], |r| r.get(0)).unwrap();
    assert_eq!(path.as_deref(), Some("/tmp/chosen"));
    server.shutdown().await;
}

#[tokio::test]
async fn delivers_control_upload_to_node() { node_delivery(None).await; }

#[tokio::test]
async fn permanently_rejected_node_delivery_fails() { node_delivery(Some("rejected")).await; }

#[tokio::test]
async fn busy_node_delivery_retries() { node_delivery(Some("busy")).await; }

#[tokio::test]
async fn offline_node_rejection_retries() { node_delivery(Some("offline")).await; }

#[tokio::test]
async fn control_chat_delivers_attachment_and_rejects_foreign_upload() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (tmp, store, server, mut control)=fixture().await;
    let work=tmp.path().join("state/brain/root/work"); std::fs::create_dir_all(&work).unwrap();
    let (stream, peer)=tokio::io::duplex(8192); let (r,w)=tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r,w));
    let (prompt_tx,prompt_rx)=tokio::sync::oneshot::channel();
    let fake=tokio::spawn(async move {
        let (r,mut w)=tokio::io::split(peer); let mut lines=BufReader::new(r).lines(); let mut prompt_tx=Some(prompt_tx);
        while let Some(line)=lines.next_line().await.unwrap() {
            let cmd:serde_json::Value=serde_json::from_str(&line).unwrap();
            let data=match cmd["type"].as_str().unwrap() {
                "get_state" => serde_json::json!({"sessionId":"session01"}),
                "prompt" => { prompt_tx.take().unwrap().send(cmd.clone()).unwrap(); serde_json::json!({"disposition":"handled"}) },
                "get_last_assistant_text" => serde_json::json!({"text":"ok"}),
                other => panic!("unexpected command {other}"),
            };
            w.write_all(format!("{}\n",serde_json::json!({"type":"response","id":cmd["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
        }
    });
    let data=b"png data"; let mut image=offer("image",data); image.name="test.png".into(); image.mime="image/png".into();
    assert!(matches!(call(&mut control,"image-offer",Message::FileOffer(image)).await,Message::FileAccept(_)));
    assert!(matches!(call(&mut control,"image-chunk",Message::FileChunk(FileChunk { transfer_id:"image".into(),offset:0,data:STANDARD.encode(data) })).await,Message::FileAck(_)));
    assert!(matches!(call(&mut control,"image-done",Message::FileDone(FileDone { transfer_id:"image".into() })).await,Message::FileResult(FileResult { ok:true,.. })));
    control.send(&Envelope::new("chat-image","control",None,Message::ControlTextInput(ControlTextInput { text:"hello".into(),timeout_secs:None,attachments:vec!["image".into()] }))).await.unwrap();
    let prompt=tokio::time::timeout(Duration::from_secs(5),prompt_rx).await.unwrap().unwrap();
    let message = prompt["message"].as_str().unwrap();
    let note = "\n\n[Nota interna de Nova] Ahora: ";
    assert_eq!(message.matches(note).count(), 1);
    let (body, time) = message.split_once(note).unwrap();
    assert_eq!(body, "hello\n\n[Adjuntos: attachments/session01/test.png (image/png, 8)]");
    assert!(!time.is_empty());
    assert_eq!(prompt["images"],serde_json::json!([{"type":"image","data":STANDARD.encode(data),"mimeType":"image/png"}]));
    assert_eq!(std::fs::read(work.join("attachments/session01/test.png")).unwrap(),data);
    let db=rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let state:String=db.query_row("SELECT state FROM file_transfers WHERE id='image'",[],|r|r.get(0)).unwrap(); assert_eq!(state,"delivered");
    let mut node=connect_node(&tmp,&store,&server).await; let mut foreign=offer("foreign",data); foreign.from=FileParty { kind:FilePartyKind::Node,id:Some("node".into()) };
    assert!(matches!(call_as(&mut node,"node","foreign-offer",Message::FileOffer(foreign)).await,Message::FileAccept(_)));
    assert!(matches!(call_as(&mut node,"node","foreign-chunk",Message::FileChunk(FileChunk { transfer_id:"foreign".into(),offset:0,data:STANDARD.encode(data) })).await,Message::FileAck(_)));
    assert!(matches!(call_as(&mut node,"node","foreign-done",Message::FileDone(FileDone { transfer_id:"foreign".into() })).await,Message::FileResult(FileResult { ok:true,.. })));
    control.send(&Envelope::new("chat-foreign","control",None,Message::ControlTextInput(ControlTextInput { text:"hello".into(),timeout_secs:None,attachments:vec!["foreign".into()] }))).await.unwrap();
    loop { if let Event::Message(e)=tokio::time::timeout(Duration::from_secs(5),control.next()).await.unwrap().unwrap() { if e.r#ref.as_deref()==Some("chat-foreign") { if let Message::ControlTextReply(reply)=e.message { if reply.kind==ControlTextReplyKind::Error { assert_eq!(reply.message.as_deref(),Some("Adjunto no válido")); break; } } } } }
    let state:String=db.query_row("SELECT state FROM file_transfers WHERE id='foreign'",[],|r|r.get(0)).unwrap(); assert_eq!(state,"received");
    fake.abort(); server.shutdown().await;
}

#[tokio::test]
async fn upload_and_rejections() {
    let (tmp, _store, server, mut link) = fixture().await;
    let data = vec![42; 600 * 1024];
    let mut spoof = offer("spoof", &data); spoof.from.id = Some("other".into());
    assert!(matches!(call(&mut link, "spoof", Message::FileOffer(spoof)).await, Message::FileReject(_)));
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let count: i64 = db.query_row("SELECT count(*) FROM file_transfers WHERE id='spoof'", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
    assert!(matches!(call(&mut link, "offer", Message::FileOffer(offer("upload", &data))).await, Message::FileAccept(FileAccept { offset:0, .. })));
    let wrong = call(&mut link, "wrong", Message::FileChunk(FileChunk { transfer_id:"upload".into(), offset:1, data:STANDARD.encode(b"x") })).await;
    assert!(matches!(wrong, Message::FileReject(ref r) if r.message.contains("offset 0")));
    let received: i64 = db.query_row("SELECT received FROM file_transfers WHERE id='upload'", [], |r| r.get(0)).unwrap();
    assert_eq!(received, 0);
    for (i, chunk) in data.chunks(MAX_FILE_CHUNK_SIZE).enumerate() {
        let reply = call(&mut link, &format!("chunk-{i}"), Message::FileChunk(FileChunk { transfer_id:"upload".into(), offset:(i * MAX_FILE_CHUNK_SIZE) as u64, data:STANDARD.encode(chunk) })).await;
        assert!(matches!(reply, Message::FileAck(FileAck { offset, .. }) if offset == (i * MAX_FILE_CHUNK_SIZE + chunk.len()) as u64));
    }
    assert!(matches!(call(&mut link, "done", Message::FileDone(FileDone { transfer_id:"upload".into() })).await, Message::FileResult(FileResult { ok:true, .. })));
    let state: String = db.query_row("SELECT state FROM file_transfers WHERE id='upload'", [], |r| r.get(0)).unwrap();
    assert_eq!(state, "received");
    server.shutdown().await;
}

#[tokio::test]
async fn node_sender_is_authenticated_and_cannot_modify_control_upload() {
    let (tmp, store, server, mut control) = fixture().await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "node", nova_pki::Role::Node, now).unwrap();
    store.insert_node(&Node { id:"node".into(), display_name:"node".into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:key.spki_fingerprint(), role:Role::Node, status:NodeStatus::Offline, bound_at:now, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    store.insert_certificate(&Certificate { serial:cert.serial.clone(), node_id:"node".into(), role:Role::Node, fingerprint:key.spki_fingerprint(), bundle_sent_at:Some(now), not_before:cert.not_before, not_after:cert.not_after, revoked_at:None, revoke_reason:None }).unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls), nova_link::Config::new("node"));
    let hello = Hello { node_id:"node".into(), client_version:"1".into(), protocol_version:1, os:"linux".into(), child_nodes:vec![], protocol_minor:PROTOCOL_MINOR, app:None, capabilities:None };
    let (mut node, _) = dial.connect(&hello, Some(1)).await.unwrap();
    let data = b"hello";
    assert!(matches!(call(&mut control, "control-offer", Message::FileOffer(offer("control-upload", data))).await, Message::FileAccept(_)));
    let reply = call_as(&mut node, "node", "foreign-chunk", Message::FileChunk(FileChunk { transfer_id:"control-upload".into(), offset:0, data:STANDARD.encode(data) })).await;
    assert!(matches!(reply, Message::FileReject(_)));
    let reply = call_as(&mut node, "node", "foreign-done", Message::FileDone(FileDone { transfer_id:"control-upload".into() })).await;
    assert!(matches!(reply, Message::FileResult(FileResult { ok:false, .. })));
    let reply = call_as(&mut node, "node", "foreign-cancel", Message::FileCancel(FileCancel { transfer_id:"control-upload".into(), reason:"stop".into() })).await;
    assert!(matches!(reply, Message::FileResult(FileResult { ok:false, error:Some(ref e), .. }) if e != "cancelado"));
    let db = rusqlite::Connection::open(tmp.path().join("state/core.db")).unwrap();
    let row: (i64, String) = db.query_row("SELECT received,state FROM file_transfers WHERE id='control-upload'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(row, (0, "receiving".into()));
    let mut node_offer = offer("node-upload", data); node_offer.from = FileParty { kind:FilePartyKind::Node, id:Some("node".into()) };
    assert!(matches!(call_as(&mut node, "node", "node-offer", Message::FileOffer(node_offer)).await, Message::FileAccept(_)));
    assert!(matches!(call_as(&mut node, "node", "node-chunk", Message::FileChunk(FileChunk { transfer_id:"node-upload".into(), offset:0, data:STANDARD.encode(data) })).await, Message::FileAck(FileAck { offset:5, .. })));
    assert!(matches!(call_as(&mut node, "node", "node-done", Message::FileDone(FileDone { transfer_id:"node-upload".into() })).await, Message::FileResult(FileResult { ok:true, .. })));
    let mut cancel_offer = offer("node-cancel", data); cancel_offer.from = FileParty { kind:FilePartyKind::Node, id:Some("node".into()) };
    assert!(matches!(call_as(&mut node, "node", "cancel-offer", Message::FileOffer(cancel_offer)).await, Message::FileAccept(_)));
    assert!(matches!(call_as(&mut node, "node", "cancel", Message::FileCancel(FileCancel { transfer_id:"node-cancel".into(), reason:"stop".into() })).await, Message::FileResult(FileResult { ok:true, error:None, path:None, .. })));
    let state: String = db.query_row("SELECT state FROM file_transfers WHERE id='node-cancel'", [], |r|r.get(0)).unwrap();
    assert_eq!(state, "cancelled");
    assert!(!tmp.path().join("state/files/node-cancel.part").exists());
    server.shutdown().await;
}
