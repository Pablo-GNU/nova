use nova_core::{
    daemon::{init, serve::{self, Config}},
    storage::{Certificate, Node, NodeStatus, Role, Store},
};
use nova_link::{Dialer, Session};
use nova_pki::{Ca, PkiKey};
use nova_proto::Hello;
use std::{sync::Arc, time::Duration};

struct Peer {
    id: &'static str,
    key: PkiKey,
    cert: Vec<u8>,
    control: bool,
    serial: String,
}

fn register(store: &Store, ca: &Ca, id: &'static str, now: i64, control: bool) -> Peer {
    let key = PkiKey::generate().unwrap();
    let pki_role = if control { nova_pki::Role::Control } else { nova_pki::Role::Node };
    let role = if control { Role::Control } else { Role::Node };
    let issued = ca.issue_client(&key.csr_der().unwrap(), id, pki_role, now).unwrap();
    store.insert_node(&Node {
        id: id.into(), display_name: id.into(), parent_id: None, os: "linux".into(),
        user: "user".into(), host: "host".into(), fingerprint: key.spki_fingerprint(),
        role, status: NodeStatus::Offline, bound_at: now,
        last_seen: None, client_version: None, inventory_json: None,
    }).unwrap();
    store.insert_certificate(&Certificate {
        serial: issued.serial.clone(), node_id: id.into(), role,
        fingerprint: issued.fingerprint.clone(), bundle_sent_at: Some(now),
        not_before: issued.not_before, not_after: issued.not_after, revoked_at: None,
        revoke_reason: None,
    }).unwrap();
    Peer { id, key, cert: issued.der, control, serial: issued.serial }
}

async fn dial(address: std::net::SocketAddr, ca: &Ca, peer: &Peer) -> Result<Session, String> {
    let tls = nova_pki::client_config(ca.cert_der(), vec![peer.cert.clone().into()], &peer.key)
        .map_err(|error| error.to_string())?;
    let dialer = Dialer::new(address.to_string(), "127.0.0.1", Arc::new(tls),
        nova_link::Config::new(peer.id));
    let hello = Hello {
        node_id: peer.id.into(), client_version: "test".into(), protocol_version: 1,
        protocol_minor: 17, os: "linux".into(), child_nodes: vec![],
        app: peer.control.then(|| "control".into()),
        capabilities: peer.control.then(|| nova_proto::Capabilities {
            audio_out: Some(Default::default()), ..Default::default()
        }),
    };
    dialer.connect(&hello, Some(1)).await.map(|(session, _)| session)
        .map_err(|error| error.to_string())
}

#[tokio::test]
async fn registered_serial_with_different_key_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let issued = current.issue_client(&key.csr_der().unwrap(), "maple", nova_pki::Role::Node, now)
        .unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node {
        id: "maple".into(), display_name: "Maple".into(), parent_id: None, os: "linux".into(),
        user: "user".into(), host: "host".into(), fingerprint: key.spki_fingerprint(),
        role: Role::Node, status: NodeStatus::Offline, bound_at: now,
        last_seen: None, client_version: None, inventory_json: None,
    }).unwrap();
    store.insert_certificate(&Certificate {
        serial: issued.serial, node_id: "maple".into(), role: Role::Node,
        fingerprint: "different-key".into(), bundle_sent_at: Some(now),
        not_before: issued.not_before, not_after: issued.not_after, revoked_at: None,
        revoke_reason: None,
    }).unwrap();
    let peer = Peer {
        id: "maple", key, cert: issued.der, control: false, serial: String::new(),
    };
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let result = dial(server.local_addr, &current, &peer).await;
    server.shutdown().await;
    assert!(result.is_err(), "serial alone must not authenticate another key");
}

#[tokio::test]
async fn next_ca_is_added_to_running_listener_without_interrupting_existing_session() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, true);
    let magnet = register(&store, &next, "magnet", now, false);
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50),
    ).await.unwrap();
    let mut existing = dial(server.local_addr, &current, &maple).await.unwrap();
    assert!(dial(server.local_addr, &current, &magnet).await.is_err());
    next.save_next(&dir.join("ca")).unwrap();
    let accepted = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(session) = dial(server.local_addr, &current, &magnet).await { break session; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await;
    assert!(accepted.is_ok(), "next CA was not added to the live listener");
    existing.send(&nova_proto::Envelope::new(
        "alive", "maple", None,
        nova_proto::Message::ControlAttentionList(nova_proto::ControlAttentionList { all: None }),
    )).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let nova_link::Event::Message(reply) = existing.next().await.unwrap() {
                if reply.r#ref.as_deref() == Some("alive") {
                    assert!(matches!(
                        reply.message, nova_proto::Message::ControlAttentionListResult(_)
                    ));
                    break;
                }
            }
        }
    }).await.expect("existing session was interrupted");
    server.shutdown().await;
}

#[tokio::test]
async fn switched_server_still_accepts_clients_from_both_authorities() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, false);
    let magnet = register(&store, &next, "magnet", now, true);
    assert!(matches!(
        nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap(),
        nova_core::daemon::server_cert::Outcome::Renewed(_)
    ));
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    assert!(dial(server.local_addr, &next, &maple).await.is_ok());
    assert!(dial(server.local_addr, &next, &magnet).await.is_ok());
    server.shutdown().await;
}

#[tokio::test]
async fn startup_trusts_both_authorities_and_quarantine_removes_only_successor() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, false);
    let magnet = register(&store, &current, "magnet", now, true);
    let maple_next = register(&store, &next, "maple-next", now, false);
    let magnet_next = register(&store, &next, "magnet-next", now, true);
    let replacement = Ca::generate_next(now + 120, &current).unwrap();
    let maple_replacement = register(&store, &replacement, "maple-replacement", now, false);
    let unrelated = Ca::generate(now).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = unrelated.issue_client(
        &key.csr_der().unwrap(), "maple", nova_pki::Role::Node, now,
    ).unwrap();
    let stranger = Peer { id: "maple", key, cert: cert.der, control: false, serial: cert.serial };
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50),
    ).await.unwrap();
    for peer in [&maple, &magnet, &maple_next, &magnet_next] {
        assert!(dial(server.local_addr, &current, peer).await.is_ok(), "{}", peer.id);
    }
    assert!(dial(server.local_addr, &current, &stranger).await.is_err());
    store.revoke_certificate(&maple_next.serial, now, "test").unwrap();
    assert!(dial(server.local_addr, &current, &maple_next).await.is_err());
    assert!(dial(server.local_addr, &current, &magnet_next).await.is_ok());
    std::fs::write(dir.join("ca/next/ca.crt"), b"corrupt").unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if !dir.join("ca/next/ca.crt").exists() && !dir.join("ca/next/ca.key").exists()
                && dial(server.local_addr, &current, &magnet_next).await.is_err()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("quarantined CA remained trusted");
    assert!(dial(server.local_addr, &current, &maple).await.is_ok());
    replacement.save_next(&dir.join("ca")).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if dial(server.local_addr, &current, &maple_replacement).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("replacement CA was not trusted");
    assert!(dial(server.local_addr, &current, &magnet_next).await.is_err());
    server.shutdown().await;
}
