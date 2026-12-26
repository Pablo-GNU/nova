use nova_core::daemon::{init, serve::{self, Config}};
use std::{sync::{Arc, atomic::{AtomicI64, Ordering}}, time::Duration};

#[tokio::test]
async fn prepares_at_threshold_without_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(ca.cert_der()).unwrap();
    let threshold = expiry - 3 * 365 * 86_400;
    let clock = Arc::new(AtomicI64::new(threshold - 86_400));
    let source = clock.clone();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || source.load(Ordering::SeqCst)),
        Duration::from_millis(50),
    ).await.unwrap();
    assert!(!dir.join("ca/next").exists());
    clock.store(threshold, Ordering::SeqCst);
    let prepared = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if nova_pki::Ca::load_next(&dir.join("ca")).is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await;
    server.shutdown().await;
    assert!(prepared.is_ok(), "next CA was not created at the threshold");
}

#[tokio::test]
async fn prepares_at_startup() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(ca.cert_der()).unwrap();
    let at = expiry - 3 * 365 * 86_400;
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || at), Duration::from_secs(60),
    ).await.unwrap();
    let next = nova_pki::Ca::load_next(&dir.join("ca")).unwrap();
    server.shutdown().await;
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || at), Duration::from_secs(60),
    ).await.unwrap();
    assert_eq!(nova_pki::Ca::load_next(&dir.join("ca")).unwrap().cert_der(), next.cert_der());
    let store = nova_core::storage::Store::open(dir.join("core.db")).unwrap();
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "ca.next.created").count(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn connected_peer_receives_new_offer() {
    use nova_core::storage::{Certificate, Node, NodeStatus, Role, Store};
    use nova_link::{Dialer, Event};
    use nova_proto::{Hello, Message};

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(ca.cert_der()).unwrap();
    let key = nova_pki::PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "maple", nova_pki::Role::Node, now)
        .unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node {
        id: "maple".into(), display_name: "Maple".into(), parent_id: None,
        os: "linux".into(), user: "user".into(), host: "host".into(),
        fingerprint: key.spki_fingerprint(), role: Role::Node, status: NodeStatus::Offline,
        bound_at: now, last_seen: None, client_version: None, inventory_json: None,
    }).unwrap();
    store.insert_certificate(&Certificate {
        serial: cert.serial.clone(), node_id: "maple".into(), role: Role::Node,
        fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now),
        not_before: cert.not_before, not_after: cert.not_after,
        revoked_at: None, revoke_reason: None,
    }).unwrap();
    let clock = Arc::new(AtomicI64::new(now));
    let source = clock.clone();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || source.load(Ordering::SeqCst)), Duration::from_millis(50),
    ).await.unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls),
        nova_link::Config::new("maple"));
    let hello = Hello {
        node_id: "maple".into(), client_version: "test".into(), protocol_version: 1,
        protocol_minor: 17, os: "linux".into(), child_nodes: vec![], app: None,
        capabilities: None,
    };
    let (mut session, _) = dial.connect(&hello, Some(1)).await.unwrap();
    clock.store(expiry - 3 * 365 * 86_400, Ordering::SeqCst);
    let message = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(envelope) = session.next().await.unwrap() {
                if let Message::TrustUpdate(update) = envelope.message {
                    break update;
                }
            }
        }
    }).await.expect("connected peer did not receive an offer");
    let next = nova_pki::Ca::load_next(&dir.join("ca")).unwrap();
    assert_eq!(message.next_ca, nova_pair::hex(next.cert_der()));
    let duplicate = tokio::time::timeout(Duration::from_millis(250), async {
        loop {
            if let Event::Message(envelope) = session.next().await.unwrap() {
                if matches!(envelope.message, Message::TrustUpdate(_)) {
                    break;
                }
            }
        }
    }).await;
    assert!(duplicate.is_err(), "offer repeated on the same connection");
    let entries = store.list_audit().unwrap();
    assert_eq!(entries.iter().filter(|entry| entry.action == "ca.next.created").count(), 1);
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn read_only_ca_directory_does_not_stop_core() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(ca.cert_der()).unwrap();
    let clock = Arc::new(AtomicI64::new(now));
    let source = clock.clone();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || source.load(Ordering::SeqCst)), Duration::from_millis(50),
    ).await.unwrap();
    std::fs::set_permissions(dir.join("ca"), std::fs::Permissions::from_mode(0o500)).unwrap();
    clock.store(expiry - 3 * 365 * 86_400, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(350)).await;
    let no_next = !dir.join("ca/next").exists();
    let listening = tokio::net::TcpStream::connect(server.local_addr).await.is_ok();
    std::fs::set_permissions(dir.join("ca"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let retry = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if nova_pki::Ca::load_next(&dir.join("ca")).is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await;
    server.shutdown().await;
    assert!(no_next, "read-only CA directory was modified");
    assert!(listening, "core stopped serving");
    assert!(retry.is_ok(), "preparation was not retried");
}

#[tokio::test]
async fn untrusted_clock_leaves_ca_unchanged_and_core_listening() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now - 86_400), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(!dir.join("ca/next").exists());
    assert_eq!(nova_pki::Ca::load(&dir.join("ca")).unwrap().cert_der(), current.cert_der());
    assert!(tokio::net::TcpStream::connect(server.local_addr).await.is_ok());
    server.shutdown().await;
}
