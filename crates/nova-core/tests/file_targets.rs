use nova_core::{daemon::{init, serve::{self, Config}}, storage::{Certificate, Node, NodeStatus, Role, Store}};
use nova_link::{Dialer, Event};
use nova_pki::{Ca, PkiKey};
use nova_proto::*;
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};

async fn fixture() -> (tempfile::TempDir, Store, serve::ServeHandle, nova_link::Session) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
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

async fn connect_control_b(tmp: &tempfile::TempDir, store: &Store, server: &serve::ServeHandle) -> nova_link::Session {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let ca = Ca::load(&tmp.path().join("state/ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "control-b", nova_pki::Role::Control, now).unwrap();
    store.insert_node(&Node { id:"control-b".into(), display_name:"control-b".into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:key.spki_fingerprint(), role:Role::Control, status:NodeStatus::Offline, bound_at:now, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    store.insert_certificate(&Certificate { serial:cert.serial.clone(), node_id:"control-b".into(), role:Role::Control, fingerprint:key.spki_fingerprint(), bundle_sent_at:Some(now), not_before:cert.not_before, not_after:cert.not_after, revoked_at:None, revoke_reason:None }).unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls), nova_link::Config::new("control-b"));
    let hello = Hello { node_id:"control-b".into(), client_version:"1".into(), protocol_version:1, os:"linux".into(), child_nodes:vec![], protocol_minor:PROTOCOL_MINOR, app:Some("control".into()), capabilities:Some(Capabilities { audio_out: Some(Default::default()), ..Default::default() }) };
    dial.connect(&hello, Some(1)).await.unwrap().0
}

#[tokio::test]
async fn targets_list_online_nodes_and_other_controls() {
    let (tmp, store, server, mut control) = fixture().await;
    let _node = connect_node(&tmp, &store, &server).await;
    for (id, status) in [("aaa-offline", NodeStatus::Offline), ("revoked", NodeStatus::Revoked)] {
        store.insert_node(&Node { id:id.into(), display_name:id.into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:id.into(), role:Role::Node, status, bound_at:0, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    }
    let mut other = connect_control_b(&tmp, &store, &server).await;
    // A round trip ensures the other control has registered before querying.
    call_as(&mut other, "control-b", "ready-b", Message::ControlAttentionList(ControlAttentionList { all:None })).await;
    let result = call(&mut control, "targets", Message::ControlFilesTargets(ControlFilesTargets {})).await;
    let Message::ControlFilesTargetsResult(result) = result else { panic!("expected targets") };
    assert_eq!(result.nodes, vec![FileTarget { id:"aaa-offline".into(), online:false }, FileTarget { id:"node".into(), online:true }]);
    assert_eq!(result.controls, vec![FileTarget { id:"control-b".into(), online:true }]);
    server.shutdown().await;
}
