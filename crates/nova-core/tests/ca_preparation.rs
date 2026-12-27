use nova_core::daemon::{init, serve::{self, Config}};
use std::{sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}}, time::Duration};

type TestClock = Arc<Mutex<(i64, Duration)>>;

fn test_clock(at: i64) -> (TestClock, Arc<AtomicU64>, Arc<dyn Fn() -> (i64, Duration) + Send + Sync>) {
    let clock = Arc::new(Mutex::new((at, Duration::ZERO)));
    let calls = Arc::new(AtomicU64::new(0));
    let source = clock.clone();
    let observed = calls.clone();
    let provider = Arc::new(move || {
        let instant = *source.lock().unwrap();
        observed.fetch_add(1, Ordering::SeqCst);
        instant
    });
    (clock, calls, provider)
}

// A check samples the clock for both the gate and notices; wait for several samples.
async fn wait_checks(calls: &AtomicU64, count: u64) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while calls.load(Ordering::SeqCst) < count {
            tokio::task::yield_now().await;
        }
    }).await.expect("certificate check did not run");
}

async fn wait_next(dir: &std::path::Path) -> bool {
    tokio::time::timeout(Duration::from_secs(3), async {
        while nova_pki::Ca::load_next(&dir.join("ca")).is_err() {
            tokio::task::yield_now().await;
        }
    }).await.is_ok()
}

#[tokio::test]
async fn prepares_at_threshold_without_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(ca.cert_der()).unwrap();
    let threshold = expiry - 3 * 365 * 86_400;
    let (clock, calls, provider) = test_clock(threshold - 86_400);
    let server = serve::start_with_server_cert_clocks(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        provider, Duration::from_millis(50),
    ).await.unwrap();
    assert!(!dir.join("ca/next").exists());
    *clock.lock().unwrap() = (threshold, Duration::from_secs(86_400));
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    assert!(!dir.join("ca/next").exists());
    *clock.lock().unwrap() = (threshold + 86_400, Duration::from_secs(172_800));
    let prepared = wait_next(&dir).await;
    server.shutdown().await;
    assert!(prepared, "next CA was not created after the waiting period");
}

#[tokio::test]
async fn unsynchronized_forward_jump_does_not_start_preparation_wait() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(ca.cert_der()).unwrap();
    let threshold = expiry - 3 * 365 * 86_400;
    let (clock, calls, provider) = test_clock(threshold - 1);
    let synchronized = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sync_source = synchronized.clone();
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        provider, Arc::new(move || sync_source.load(Ordering::SeqCst)), Duration::from_millis(50),
    ).await.unwrap();
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    *clock.lock().unwrap() = (threshold + 86_400, Duration::ZERO);
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    *clock.lock().unwrap() = (threshold + 2 * 86_400, Duration::from_secs(86_400));
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    assert!(!dir.join("ca/next").exists(), "jump started the preparation wait");
    *clock.lock().unwrap() = (threshold + 3 * 86_400, Duration::from_secs(2 * 86_400));
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    assert!(!dir.join("ca/next").exists(), "jump remained untrusted");
    synchronized.store(true, Ordering::SeqCst);
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    *clock.lock().unwrap() = (threshold + 4 * 86_400, Duration::from_secs(3 * 86_400));
    assert!(wait_next(&dir).await);
    server.shutdown().await;
}

#[tokio::test]
async fn unsynchronized_jump_does_not_block_preparation_in_last_year() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(ca.cert_der()).unwrap();
    let at = expiry - 365 * 86_400;
    let (clock, calls, provider) = test_clock(at - 2 * 86_400);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        provider, Arc::new(|| false), Duration::from_millis(50),
    ).await.unwrap();
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    *clock.lock().unwrap() = (at, Duration::ZERO);
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    *clock.lock().unwrap() = (at + 86_400, Duration::from_secs(86_400));
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    *clock.lock().unwrap() = (at + 2 * 86_400, Duration::from_secs(2 * 86_400));
    let prepared = wait_next(&dir).await;
    server.shutdown().await;
    assert!(prepared, "last-year preparation remained blocked");
}

#[tokio::test]
async fn first_due_check_does_not_create() {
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
    let absent = !dir.join("ca/next").exists();
    server.shutdown().await;
    assert!(absent, "first due check must wait before creating the next CA");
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
    let (clock, _, provider) = test_clock(at);
    let server = serve::start_with_server_cert_clocks(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        provider, Duration::from_millis(50),
    ).await.unwrap();
    assert!(!dir.join("ca/next").exists());
    *clock.lock().unwrap() = (at + 86_400, Duration::from_secs(86_400));
    assert!(wait_next(&dir).await);
    let next = nova_pki::Ca::load_next(&dir.join("ca")).unwrap();
    server.shutdown().await;
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || at + 86_400), Duration::from_secs(60),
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
    let (clock, calls, provider) = test_clock(now);
    let server = serve::start_with_server_cert_clocks(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        provider, Duration::from_millis(50),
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
    let threshold = expiry - 3 * 365 * 86_400;
    let elapsed = (threshold - now) as u64;
    *clock.lock().unwrap() = (threshold, Duration::from_secs(elapsed));
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    *clock.lock().unwrap() = (threshold + 86_400, Duration::from_secs(elapsed + 86_400));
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
    if rustix::process::geteuid().as_raw() == 0 {
        return;
    }
    let (clock, calls, provider) = test_clock(now);
    let server = serve::start_with_server_cert_clocks(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        provider, Duration::from_millis(50),
    ).await.unwrap();
    std::fs::set_permissions(dir.join("ca"), std::fs::Permissions::from_mode(0o500)).unwrap();
    let threshold = expiry - 3 * 365 * 86_400;
    let elapsed = (threshold - now) as u64;
    *clock.lock().unwrap() = (threshold, Duration::from_secs(elapsed));
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    *clock.lock().unwrap() = (threshold + 86_400, Duration::from_secs(elapsed + 86_400));
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 6).await;
    let no_next = !dir.join("ca/next").exists();
    let listening = tokio::net::TcpStream::connect(server.local_addr).await.is_ok();
    std::fs::set_permissions(dir.join("ca"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let retry = wait_next(&dir).await;
    server.shutdown().await;
    assert!(no_next, "read-only CA directory was modified");
    assert!(listening, "core stopped serving");
    assert!(retry, "preparation was not retried");
}

#[tokio::test]
async fn offering_uses_in_memory_server_certificate_start() {
    use nova_core::storage::{Certificate, Node, NodeStatus, Role, Store};
    use nova_link::{Dialer, Event};
    use nova_proto::{Hello, Message};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    nova_pki::Ca::generate_next(now + 60, &ca).unwrap().save_next(&dir.join("ca")).unwrap();
    let key = nova_pki::PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "magnet", nova_pki::Role::Node, now)
        .unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node {
        id: "magnet".into(), display_name: "Magnet".into(), parent_id: None,
        os: "linux".into(), user: "user".into(), host: "host".into(),
        fingerprint: key.spki_fingerprint(), role: Role::Node, status: NodeStatus::Offline,
        bound_at: now, last_seen: None, client_version: None, inventory_json: None,
    }).unwrap();
    store.insert_certificate(&Certificate {
        serial: cert.serial.clone(), node_id: "magnet".into(), role: Role::Node,
        fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now),
        not_before: cert.not_before, not_after: cert.not_after,
        revoked_at: None, revoke_reason: None,
    }).unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    std::fs::write(dir.join("server/server.crt"), b"damaged").unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls),
        nova_link::Config::new("magnet"));
    let hello = Hello { node_id: "magnet".into(), client_version: "test".into(),
        protocol_version: 1, protocol_minor: 17, os: "linux".into(), child_nodes: vec![],
        app: None, capabilities: None };
    let (mut session, _) = dial.connect(&hello, Some(1)).await.unwrap();
    let received = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Event::Message(envelope) = session.next().await.unwrap() {
                if matches!(envelope.message, Message::TrustUpdate(_)) { break; }
            }
        }
    }).await;
    server.shutdown().await;
    assert!(received.is_ok(), "offer depended on re-reading the server certificate");
}

#[tokio::test]
async fn untrusted_clock_leaves_ca_unchanged_and_core_listening() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    let issued = now - 8 * 365 * 86_400;
    init::init(&dir, &["127.0.0.1".into()], issued).unwrap();
    let current = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
    assert!(expiry - now < 3 * 365 * 86_400);
    let (_, calls, provider) = test_clock(issued - 86_400);
    let server = serve::start_with_server_cert_clocks(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        provider, Duration::from_millis(50),
    ).await.unwrap();
    let count = calls.load(Ordering::SeqCst);
    wait_checks(&calls, count + 2).await;
    assert!(!dir.join("ca/next").exists());
    assert_eq!(nova_pki::Ca::load(&dir.join("ca")).unwrap().cert_der(), current.cert_der());
    assert!(tokio::net::TcpStream::connect(server.local_addr).await.is_ok());
    server.shutdown().await;
}
