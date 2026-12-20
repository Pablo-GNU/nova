#![cfg(unix)]
use nova_control_core::{ordered_core_addresses, pair, ConnState, ControlClient};
use nova_core::{daemon::{init, serve::{self, Config}}, storage::{Certificate, Node, NodeStatus, Role, Store}};
use nova_pair::{connect, hex, App, Bundle};
use nova_pki::Ca;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[test]
fn alternative_is_validated_and_appended_in_order() {
    let paired = vec!["first.example:7443".into(), "second.example:7443".into()];
    assert_eq!(ordered_core_addresses(&paired, Some("100.64.0.1:7443")).unwrap(), ["first.example:7443", "second.example:7443", "100.64.0.1:7443"]);
    assert_eq!(ordered_core_addresses(&paired, None).unwrap(), paired);
    assert_eq!(ordered_core_addresses(&paired, Some("[::1]:7443")).unwrap().last().unwrap(), "[::1]:7443");
    assert_eq!(ordered_core_addresses(&paired, Some("")).unwrap(), paired);
    for bad in ["no-port", "host:0", "host:65536", "bad host:1", "::1:3", "999.999.999.999:7443"] {
        assert!(ordered_core_addresses(&paired, Some(bad)).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn alternative_connects_when_bundle_address_fails() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let core = tmp.path().join("core"); let control = tmp.path().join("control");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        init::init(&core, &["127.0.0.1".into()], now).unwrap();
        let ca = Ca::load(&core.join("ca")).unwrap();
        let store = Store::open(core.join("core.db")).unwrap();
        let server = serve::start(Config { state_dir: core, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let unavailable = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bad = unavailable.local_addr().unwrap(); drop(unavailable);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let path = control.clone();
        let task = tokio::spawn(async move { pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap() });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        store.insert_node(&Node { id: "control".into(), display_name: "control".into(), parent_id: None, os: "test".into(), user: "user".into(), host: "host".into(), fingerprint: announcement.fingerprint.clone(), role: Role::Control, status: NodeStatus::Offline, bound_at: now, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        store.insert_certificate(&Certificate { serial: cert.serial.clone(), node_id: "control".into(), role: Role::Control, fingerprint: announcement.fingerprint, bundle_sent_at: Some(now), not_before: cert.not_before, not_after: cert.not_after, revoked_at: None, revoke_reason: None }).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![bad.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap(); task.await.unwrap();
        let client = ControlClient::connect_with_alternative(&control, Some(&server.local_addr.to_string())).await.unwrap();
        let mut state = client.connection_state();
        while !matches!(*state.borrow_and_update(), ConnState::Connected) { state.changed().await.unwrap(); }
        assert!(client.attention_list(false).await.is_ok());
        server.shutdown().await;
    }).await.unwrap();
}
