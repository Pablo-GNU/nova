use nova_core::{
    daemon::{init, serve::{self, Config}},
    storage::{Certificate, Node, NodeStatus, Role, Store},
};
use nova_link::{Dialer, Session};
use nova_pki::{Ca, PkiKey};
use nova_proto::Hello;
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
struct TestTime {
    wall: Arc<std::sync::atomic::AtomicI64>,
    monotonic: Arc<std::sync::atomic::AtomicU64>,
}

impl TestTime {
    fn new(wall: i64) -> Self {
        Self {
            wall: Arc::new(std::sync::atomic::AtomicI64::new(wall)),
            monotonic: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    fn source(&self) -> Arc<dyn Fn() -> (i64, Duration) + Send + Sync> {
        let clock = self.clone();
        Arc::new(move || (
            clock.wall.load(std::sync::atomic::Ordering::SeqCst),
            Duration::from_secs(clock.monotonic.load(std::sync::atomic::Ordering::SeqCst)),
        ))
    }

    fn advance(&self, seconds: i64) {
        self.wall.fetch_add(seconds, std::sync::atomic::Ordering::SeqCst);
        self.monotonic.fetch_add(seconds as u64, std::sync::atomic::Ordering::SeqCst);
    }
}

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
    dial_cert(address, ca, peer, &peer.cert).await
}

async fn dial_cert(
    address: std::net::SocketAddr, ca: &Ca, peer: &Peer, cert: &[u8],
) -> Result<Session, String> {
    dial_minor(address, ca, peer, cert, 17).await
}

async fn dial_minor(
    address: std::net::SocketAddr, ca: &Ca, peer: &Peer, cert: &[u8], minor: u64,
) -> Result<Session, String> {
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.to_vec().into()], &peer.key)
        .map_err(|error| error.to_string())?;
    let dialer = Dialer::new(address.to_string(), "127.0.0.1", Arc::new(tls),
        nova_link::Config::new(peer.id));
    let hello = Hello {
        node_id: peer.id.into(), client_version: "test".into(), protocol_version: 1,
        protocol_minor: minor, os: "linux".into(), child_nodes: vec![],
        app: peer.control.then(|| "control".into()),
        capabilities: peer.control.then(|| nova_proto::Capabilities {
            audio_out: Some(Default::default()), ..Default::default()
        }),
    };
    dialer.connect(&hello, Some(1)).await.map(|(session, _)| session)
        .map_err(|error| error.to_string())
}

#[tokio::test]
async fn injected_clock_enforces_client_certificate_expiry_on_each_handshake() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = Ca::load(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let peer = register(&store, &ca, "peer", now, false);
    let expiry = nova_pki::cert_validity(&peer.cert).unwrap().1;
    let clock = TestTime::new(expiry - 1);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_secs(60),
    ).await.unwrap();
    assert!(dial(server.local_addr, &ca, &peer).await.is_ok());
    clock.advance(2);
    assert!(dial(server.local_addr, &ca, &peer).await.is_err());
    server.shutdown().await;
}

#[tokio::test]
async fn reload_retries_after_brief_lock_contention_without_waiting_for_period() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, false);
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(2),
    ).await.unwrap();
    assert!(matches!(nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap(),
        nova_core::daemon::server_cert::Outcome::Renewed(_)));
    let guard = std::fs::OpenOptions::new().read(true).write(true)
        .open(dir.join("server/renew.lock")).unwrap();
    guard.lock().unwrap();
    tokio::time::sleep(Duration::from_millis(2200)).await;
    drop(guard);
    tokio::time::timeout(Duration::from_millis(1500), async {
        loop {
            if dial(server.local_addr, &next, &maple).await.is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("reload waited for the next regular check");
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn startup_serves_current_clients_when_successor_is_unreadable() {
    use std::os::unix::fs::PermissionsExt;
    for problem in ["file", "permission", "half"] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let current = Ca::load(&dir.join("ca")).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        let maple = register(&store, &current, "maple", now, false);
        let path = dir.join("ca/next");
        match problem {
            "file" => std::fs::write(&path, b"not a directory").unwrap(),
            "permission" => {
                let next = Ca::generate_next(now + 60, &current).unwrap();
                next.save_next(&dir.join("ca")).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0)).unwrap();
            }
            "half" => {
                std::fs::create_dir(&path).unwrap();
                std::fs::write(path.join("ca.crt"), b"-----BEGIN CERTIFICATE-----\nMI").unwrap();
            }
            _ => unreachable!(),
        }
        let started = serve::start_with_server_cert_clock(
            Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
            Arc::new(move || now), Duration::from_millis(50),
        ).await;
        if problem == "permission" && started.is_err() {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let server = started.unwrap_or_else(|error| panic!("{problem}: {error}"));
        let result = dial(server.local_addr, &current, &maple).await;
        if problem == "permission" {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert!(result.is_ok(), "{problem}");
        server.shutdown().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn switched_start_accepts_current_clients_and_recovers_successor_trust() {
    use std::os::unix::fs::PermissionsExt;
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
    assert!(matches!(nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap(),
        nova_core::daemon::server_cert::Outcome::Renewed(_)));
    let path = dir.join("ca/next");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0)).unwrap();
    let started = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50),
    ).await;
    if started.is_err() {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let server = started.expect("switched core failed to start");
    let old_ca_client = dial(server.local_addr, &next, &maple).await;
    let next_ca_client = dial(server.local_addr, &next, &magnet).await;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(old_ca_client.is_ok(), "current-CA client was refused");
    assert!(next_ca_client.is_err(), "unreadable CA must not be trusted implicitly");
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if dial(server.local_addr, &next, &magnet).await.is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("successor root was not restored");
    server.shutdown().await;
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

#[cfg(unix)]
struct Noop;

#[cfg(unix)]
impl nova_pair::Announcer for Noop {
    fn announce(&self, _: &nova_pair::Announcement) -> std::io::Result<()> { Ok(()) }
    fn withdraw(&self) {}
}

#[cfg(unix)]
async fn operator_request(dir: &std::path::Path, request: serde_json::Value) -> serde_json::Value {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut socket = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let mut response = String::new();
    BufReader::new(socket).read_line(&mut response).await.unwrap();
    serde_json::from_str(&response).unwrap()
}

#[cfg(unix)]
async fn begin_pair(
    dir: &std::path::Path, client_dir: &std::path::Path, name: &str, app: nova_pair::App,
) -> (nova_pair::PairingClient, nova_pair::Listening) {
    let client = nova_pair::PairingClient::open(client_dir, app, nova_pair::ClientInfo {
        name: name.into(), os: "linux".into(), user: "user".into(),
    }).unwrap();
    let listener = client.start(Arc::new(Noop), "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let response = operator_request(dir, serde_json::json!({
        "id": 1, "op": "node.add", "address": listener.endpoint.to_string(),
    })).await;
    assert_eq!(response["ok"], true, "{response}");
    (client, listener)
}

#[cfg(unix)]
async fn finish_pair(
    dir: &std::path::Path, client: &nova_pair::PairingClient, listener: nova_pair::Listening,
    id: &str,
) {
    let response = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let response = operator_request(dir, serde_json::json!({
                "id": 2, "op": "node.approve", "node_id": id,
                "fingerprint": client.fingerprint(),
            })).await;
            if response["error"]["code"] != "busy" { break response; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("pairing remained busy");
    assert_eq!(response["ok"], true, "{response}");
    listener.wait().await;
}

#[cfg(unix)]
async fn dial_bound(
    address: std::net::SocketAddr, client: &nova_pair::PairingClient,
) -> Result<Session, String> {
    let bound = client.bound_credentials().unwrap().unwrap();
    let chain = bound.client_cert_chain.into_iter().map(Into::into).collect();
    let tls = nova_pki::client_config(&bound.ca_cert_der, chain, &bound.key)
        .map_err(|error| error.to_string())?;
    let dialer = Dialer::new(address.to_string(), "127.0.0.1", Arc::new(tls),
        nova_link::Config::new(&bound.node_id));
    let control = bound.role == "control";
    let hello = Hello {
        node_id: bound.node_id, client_version: "test".into(), protocol_version: 1,
        protocol_minor: 17, os: "linux".into(), child_nodes: vec![],
        app: control.then(|| "control".into()),
        capabilities: control.then(|| nova_proto::Capabilities {
            audio_out: Some(Default::default()), ..Default::default()
        }),
    };
    dialer.connect(&hello, Some(1)).await.map(|(session, _)| session)
        .map_err(|error| error.to_string())
}

#[cfg(unix)]
#[tokio::test]
async fn pairings_follow_presented_ca_across_switch_and_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let server = serve::start_with_server_cert_clock(
        config(), Arc::new(move || now), Duration::from_millis(50),
    ).await.unwrap();
    for (name, app) in [("maple-before", nova_pair::App::Client),
        ("magnet-before", nova_pair::App::Control)]
    {
        let (client, listener) = begin_pair(&dir, &tmp.path().join(name), name, app).await;
        finish_pair(&dir, &client, listener, name).await;
        assert_eq!(
            client.status().core_fingerprint, Some(nova_pki::sha384_hex(current.cert_der()))
        );
        assert!(dial_bound(server.local_addr, &client).await.is_ok());
    }
    let (crossing, listener) = begin_pair(
        &dir, &tmp.path().join("maple-crossing"), "maple-crossing", nova_pair::App::Client,
    ).await;
    let guard = std::fs::OpenOptions::new().read(true).write(true)
        .open(dir.join("server/renew.lock")).unwrap();
    guard.lock().unwrap();
    let refused = operator_request(&dir, serde_json::json!({
        "id": 2, "op": "node.approve", "node_id": "maple-crossing",
        "fingerprint": crossing.fingerprint(),
    })).await;
    assert_eq!(refused["error"]["code"], "busy");
    assert_eq!(refused["error"]["message"], "El certificado está cambiando; vuelve a intentarlo");
    assert_eq!(crossing.state(), nova_pair::State::Announcing);
    let store = Store::open(dir.join("core.db")).unwrap();
    assert!(store.get_pending("maple-crossing").is_ok());
    assert!(store.get_node("maple-crossing").is_err());
    drop(guard);
    assert!(matches!(
        nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap(),
        nova_core::daemon::server_cert::Outcome::Renewed(_)
    ));
    let key = PkiKey::generate().unwrap();
    let cert = next.issue_client(&key.csr_der().unwrap(), "maple-probe", nova_pki::Role::Node, now)
        .unwrap();
    let tls = nova_pki::client_config(next.cert_der(), vec![cert.der.into()], &key).unwrap();
    let tls = Arc::new(tls);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let tcp = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
            let name = rustls_pki_types::ServerName::try_from("127.0.0.1").unwrap();
            if tokio_rustls::TlsConnector::from(tls.clone()).connect(name, tcp).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch was not loaded");
    finish_pair(&dir, &crossing, listener, "maple-crossing").await;
    assert_eq!(crossing.status().core_fingerprint, Some(nova_pki::sha384_hex(next.cert_der())));
    assert!(dial_bound(server.local_addr, &crossing).await.is_ok());
    for (name, app) in [("maple-after", nova_pair::App::Client),
        ("magnet-after", nova_pair::App::Control)]
    {
        let (client, listener) = begin_pair(&dir, &tmp.path().join(name), name, app).await;
        finish_pair(&dir, &client, listener, name).await;
        assert_eq!(client.status().core_fingerprint, Some(nova_pki::sha384_hex(next.cert_der())));
        assert!(dial_bound(server.local_addr, &client).await.is_ok());
    }
    server.shutdown().await;
    let restarted = serve::start_with_server_cert_clock(
        config(), Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    assert!(dial_bound(restarted.local_addr, &crossing).await.is_ok());
    let (client, listener) = begin_pair(
        &dir, &tmp.path().join("magnet-restart"), "magnet-restart", nova_pair::App::Control,
    ).await;
    finish_pair(&dir, &client, listener, "magnet-restart").await;
    assert_eq!(client.status().core_fingerprint, Some(nova_pki::sha384_hex(next.cert_der())));
    let mut session = dial_bound(restarted.local_addr, &client).await.unwrap();
    let credentials = client.bound_credentials().unwrap().unwrap();
    let (renewed_ca, _) = renewal_with(&mut session, &credentials.node_id, &credentials.key).await;
    assert!(renewed_ca == nova_pair::hex(next.cert_der()), "new pairing was downgraded");
    restarted.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn pairing_in_flight_at_switch_fails_before_binding() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50),
    ).await.unwrap();
    let client = nova_pair::PairingClient::open(
        &tmp.path().join("maple"), nova_pair::App::Client, nova_pair::ClientInfo {
            name: "maple".into(), os: "linux".into(), user: "user".into(),
        },
    ).unwrap();
    let listener = client.start(Arc::new(Noop), "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy.local_addr().unwrap();
    let target = listener.endpoint;
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate_worker = gate.clone();
    let (started, accepted) = tokio::sync::oneshot::channel();
    let relay = tokio::spawn(async move {
        let (mut first, _) = proxy.accept().await.unwrap();
        let mut remote = tokio::net::TcpStream::connect(target).await.unwrap();
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut first, &mut remote).await;
        });
        let (mut second, _) = proxy.accept().await.unwrap();
        let _ = started.send(());
        gate_worker.notified().await;
        let mut remote = tokio::net::TcpStream::connect(target).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut second, &mut remote).await;
    });
    let added = operator_request(&dir, serde_json::json!({
        "id": 1, "op": "node.add", "address": proxy_addr.to_string(),
    })).await;
    assert_eq!(added["ok"], true, "{added}");
    let request_dir = dir.clone();
    let fingerprint = client.fingerprint();
    let approval = tokio::spawn(async move {
        operator_request(&request_dir, serde_json::json!({
            "id": 2, "op": "node.approve", "node_id": "maple", "fingerprint": fingerprint,
        })).await
    });
    tokio::time::timeout(Duration::from_secs(3), accepted).await.unwrap().unwrap();
    let switched = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match nova_core::daemon::server_cert::switch_server_cert(&dir, now) {
                Err(nova_core::daemon::init::Error::RenewalBusy) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                result => break result,
            }
        }
    }).await.expect("manual switch remained busy");
    gate.notify_one();
    let response = approval.await.unwrap();
    assert!(matches!(switched, Ok(nova_core::daemon::server_cert::Outcome::Renewed(_))),
        "manual switch failed: {switched:?}");
    assert_eq!(response["ok"], false, "{response}");
    assert_eq!(response["error"]["code"], "conflict");
    assert_eq!(
        response["error"]["message"],
        "El certificado cambió; comienza el emparejamiento de nuevo"
    );
    assert_eq!(client.state(), nova_pair::State::Announcing);
    let store = Store::open(dir.join("core.db")).unwrap();
    assert!(store.get_node("maple").is_err());
    assert!(store.get_pending("maple").is_ok());
    relay.await.unwrap();
    let added = operator_request(&dir, serde_json::json!({
        "id": 3, "op": "node.add", "address": listener.endpoint.to_string(),
    })).await;
    assert_eq!(added["ok"], true, "{added}");
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let response = operator_request(&dir, serde_json::json!({
                "id": 4, "op": "node.approve", "node_id": "maple",
                "fingerprint": client.fingerprint(),
            })).await;
            if response["ok"] == true { break; }
            assert_eq!(response["error"]["code"], "busy", "{response}");
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("retry after the switch failed");
    listener.wait().await;
    assert_eq!(client.status().core_fingerprint, Some(nova_pki::sha384_hex(next.cert_der())));
    assert!(dial_bound(server.local_addr, &client).await.is_ok());
    server.shutdown().await;
}

async fn renewal_ca(session: &mut Session, peer: &Peer) -> (String, Vec<u8>) {
    renewal_with(session, peer.id, &peer.key).await
}

async fn renewal_with(session: &mut Session, id: &str, key: &PkiKey) -> (String, Vec<u8>) {
    let request = nova_proto::Envelope::new(
        "renew", id, None,
        nova_proto::Message::CertRenew(nova_proto::CertRenew {
            csr: nova_pair::hex(&key.csr_der().unwrap()), nonce: "nonce".into(),
        }),
    );
    session.send(&request).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let nova_link::Event::Message(reply) = session.next().await.unwrap() {
                if reply.r#ref.as_deref() == Some("renew") {
                    let nova_proto::Message::CertRenewResult(result) = reply.message else {
                        panic!("expected renewal result");
                    };
                    let signed: nova_pair::SignedBundle =
                        serde_json::from_str(result.bundle.as_ref().unwrap()).unwrap();
                    let bundle: nova_pair::Bundle = serde_json::from_slice(&signed.bundle).unwrap();
                    let cert = (0..bundle.client_cert.len()).step_by(2)
                        .map(|i| u8::from_str_radix(&bundle.client_cert[i..i + 2], 16).unwrap())
                        .collect();
                    return (bundle.ca_cert, cert);
                }
            }
        }
    }).await.expect("renewal timed out")
}

#[tokio::test]
async fn renewal_after_switch_uses_confirmation_for_each_device() {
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
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let before = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let mut session = dial(before.local_addr, &current, &maple).await.unwrap();
    let (before_ca, before_cert) = renewal_ca(&mut session, &maple).await;
    assert!(before_ca == nova_pair::hex(current.cert_der()), "early renewal changed CA");
    assert!(dial_cert(before.local_addr, &current, &maple, &before_cert).await.is_ok());
    before.shutdown().await;
    assert!(matches!(
        nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap(),
        nova_core::daemon::server_cert::Outcome::Renewed(_)
    ));
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let mut confirmed = dial(server.local_addr, &next, &maple).await.unwrap();
    let mut unconfirmed = dial(server.local_addr, &next, &magnet).await.unwrap();
    let (confirmed_ca, confirmed_cert) = renewal_ca(&mut confirmed, &maple).await;
    let (unconfirmed_ca, unconfirmed_cert) = renewal_ca(&mut unconfirmed, &magnet).await;
    assert!(confirmed_ca == nova_pair::hex(next.cert_der()), "confirmed used the wrong CA");
    assert!(unconfirmed_ca == nova_pair::hex(current.cert_der()), "unconfirmed used the wrong CA");
    assert!(dial_cert(server.local_addr, &next, &maple, &confirmed_cert).await.is_ok());
    assert!(dial_cert(server.local_addr, &next, &magnet, &unconfirmed_cert).await.is_ok());
    server.shutdown().await;
}

#[tokio::test]
async fn daemon_switches_live_after_both_roles_confirm() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp() - 86_400;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, false);
    let magnet = register(&store, &current, "magnet", now, true);
    let clock = TestTime::new(now);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    let mut node = dial(server.local_addr, &current, &maple).await.unwrap();
    let mut control = dial(server.local_addr, &current, &magnet).await.unwrap();
    let fp = nova_pki::sha384_hex(next.cert_der());
    store.confirm_trust("maple", &fp, now).unwrap();
    store.confirm_trust("magnet", &fp, now).unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    clock.advance(86_400);
    let tls = nova_pki::client_config(
        next.cert_der(), vec![maple.cert.clone().into()], &maple.key,
    ).unwrap();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let tcp = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
            let name = rustls_pki_types::ServerName::try_from("127.0.0.1").unwrap();
            if connector.connect(name, tcp).await.is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("daemon never switched");
    let (ca, renewed) = renewal_ca(&mut node, &maple).await;
    assert!(ca == nova_pair::hex(next.cert_der()), "node session did not survive");
    assert!(dial_cert(server.local_addr, &next, &maple, &renewed).await.is_ok());
    control.send(&nova_proto::Envelope::new(
        "alive", "magnet", None,
        nova_proto::Message::ControlAttentionList(nova_proto::ControlAttentionList { all: None }),
    )).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let nova_link::Event::Message(reply) = control.next().await.unwrap() {
                if reply.r#ref.as_deref() == Some("alive") { break; }
            }
        }
    }).await.expect("control session did not survive");
    assert!(dial(server.local_addr, &next, &magnet).await.is_ok());
    let leaf = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(nova_core::daemon::server_cert::load(&dir).unwrap().der, leaf);
    let audits = store.list_audit().unwrap();
    let switches: Vec<_> = audits.iter()
        .filter(|entry| entry.action == "ca.server.switch").collect();
    assert_eq!(switches.len(), 1);
    let details: serde_json::Value = serde_json::from_str(&switches[0].params_json).unwrap();
    assert_eq!(details["reason"], "all_confirmed");
    assert_eq!(details["total"], 2);
    assert_eq!(details["missing"], 0);
    server.shutdown().await;
    let restarted = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now + 86_400), Duration::from_secs(60),
    ).await.unwrap();
    assert!(dial(restarted.local_addr, &next, &maple).await.is_ok());
    restarted.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn expired_ca_is_retired_after_the_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp() - 86_400;
    init::init(&dir, &["127.0.0.1".into()], now - (10 * 365 - 3) * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "maple", now, false);
    let successor_peer = register(&store, &next, "magnet", now, true);
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    store.confirm_trust("magnet", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let clock = TestTime::new(now);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    clock.advance(86_400);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch did not occur");
    tokio::time::sleep(Duration::from_millis(200)).await;
    clock.advance(expiry - now - 86_400 + 1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.retired"));
    assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), current.cert_der());
    server.shutdown().await;
    store.set_setting("ca.switch.agreed", &serde_json::json!({"seen": expiry - 1}).to_string())
        .unwrap();
    let restarted = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "ca.retired").count(), 1);
    assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), next.cert_der());
    let old_id = nova_pki::sha384_hex(current.cert_der());
    assert!(dir.join("ca/retired").join(format!("{old_id}.crt")).exists());
    assert!(!dir.join("ca").join(format!("{old_id}.key.dying")).exists());
    assert!(!dir.join("ca/next").exists());
    assert_eq!(store.get_setting("ca.switch.agreed").unwrap().as_deref(), Some(""));
    assert!(!store.trust_confirmed("magnet", &nova_pki::sha384_hex(next.cert_der())).unwrap());
    let mut session = dial(restarted.local_addr, &next, &successor_peer).await.unwrap();
    let (issuer, _) = renewal_ca(&mut session, &successor_peer).await;
    assert_eq!(issuer, nova_pair::hex(next.cert_der()));
    let (client, listener) = begin_pair(
        &dir, &tmp.path().join("new-client"), "new-client", nova_pair::App::Client,
    ).await;
    finish_pair(&dir, &client, listener, "new-client").await;
    assert_eq!(client.status().core_fingerprint, Some(nova_pki::sha384_hex(next.cert_der())));
    assert!(dial_bound(restarted.local_addr, &client).await.is_ok());
    restarted.shutdown().await;
    let third = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "ca.retired").count(), 1);
    third.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn startup_retirement_requires_expiry_synchronization_and_forward_clock() {
    for case in 0..4 {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        init::init(&dir, &["127.0.0.1".into()], now - (10 * 365 - 1) * 86_400).unwrap();
        let current = Ca::load(&dir.join("ca")).unwrap();
        let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
        let next = Ca::generate_next(now, &current).unwrap();
        next.save_next(&dir.join("ca")).unwrap();
        nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        if case == 2 {
            store.append_audit(&nova_core::storage::NewAuditEntry {
                ts: expiry + 100, actor: "core".into(), action: "test.clock".into(),
                target_node: None, params_json: "{}".into(), outcome: "ok".into(),
            }).unwrap();
        }
        if case == 3 {
            store.set_setting("ca.retire.ready", &nova_pki::sha384_hex(next.cert_der())).unwrap();
        }
        let at = if case == 0 { expiry - 1 } else { expiry + 1 };
        let server = serve::start_with_server_cert_clocks_and_sync(
            Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
            TestTime::new(at).source(), Arc::new(move || case != 1 && case != 3),
            Duration::from_secs(60),
        ).await.unwrap();
        assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), current.cert_der());
        assert_eq!(Ca::load_next(&dir.join("ca")).unwrap().cert_der(), next.cert_der());
        assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.retired"));
        server.shutdown().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn synchronized_start_before_expiry_clears_stale_ready_mark() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - (10 * 365 - 1) * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let expiry = nova_pki::cert_validity(current.cert_der()).unwrap().1;
    let next = Ca::generate_next(now, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.set_setting("ca.retire.ready", &nova_pki::sha384_hex(current.cert_der())).unwrap();
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        TestTime::new(expiry - 1).source(), Arc::new(|| true), Duration::from_secs(60),
    ).await.unwrap();
    assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), current.cert_der());
    assert_eq!(Ca::load_next(&dir.join("ca")).unwrap().cert_der(), next.cert_der());
    assert_eq!(store.get_setting("ca.retire.ready").unwrap().as_deref(), Some(""));
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.retired"));
    server.shutdown().await;
}

#[cfg(unix)]
#[test]
fn unsynchronized_retirement_wait_is_logged_once() {
    const CHILD: &str = "NOVA_RETIRE_WAIT_LOG_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "unsynchronized_retirement_wait_is_logged_once", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.matches("CA retirement waits: clock is not synchronized").count(), 1,
            "{stderr}");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - (10 * 365 - 1) * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let expiry = nova_pki::cert_validity(current.cert_der()).unwrap().1;
    let next = Ca::generate_next(now, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let server = serve::start_with_server_cert_clocks_and_sync(
            Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
            TestTime::new(expiry + 1).source(), Arc::new(|| false), Duration::from_millis(50),
        ).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), current.cert_der());
        server.shutdown().await;
    });
}

#[cfg(unix)]
#[tokio::test]
async fn synchronized_running_core_marks_retirement_for_unsynchronized_start() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - (10 * 365 - 1) * 86_400).unwrap();
    let old = Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(old.cert_der()).unwrap();
    let next = Ca::generate_next(now, &old).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let clock = TestTime::new(now);
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let server = serve::start_with_server_cert_clocks_and_sync(
        config(), clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    clock.advance(expiry - now + 1);
    let fingerprint = nova_pki::sha384_hex(old.cert_der());
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.retire.ready").unwrap().as_deref()
                == Some(fingerprint.as_str()) { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("synchronized worker did not record retirement readiness");
    server.shutdown().await;
    let server = serve::start_with_server_cert_clocks_and_sync(
        config(), clock.source(), Arc::new(|| false), Duration::from_secs(60),
    ).await.unwrap();
    assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), next.cert_der());
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "ca.retired").count(), 1);
    assert_eq!(store.get_setting("ca.retire.ready").unwrap().as_deref(), Some(""));
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn startup_retries_retirement_when_audit_is_unavailable() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - (10 * 365 - 1) * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
    let next = Ca::generate_next(now, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let peer = register(&store, &next, "magnet", now, true);
    store.set_setting("test.retirement.block", "yes").unwrap();
    let sql = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    sql.execute_batch("CREATE TRIGGER test_retirement_block BEFORE INSERT ON audit_log \
        WHEN NEW.action = 'ca.retired' AND EXISTS (SELECT 1 FROM settings \
        WHERE key = 'test.retirement.block' AND value = 'yes') \
        BEGIN SELECT RAISE(FAIL, 'test audit refusal'); END;").unwrap();
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let clock = TestTime::new(expiry + 1);
    let server = serve::start_with_server_cert_clocks_and_sync(
        config(), clock.source(), Arc::new(|| true), Duration::from_secs(60),
    ).await.unwrap();
    assert!(dir.join("ca/retire.json").exists());
    assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), next.cert_der());
    assert!(dial(server.local_addr, &next, &peer).await.is_ok());
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.retired"));
    server.shutdown().await;
    store.set_setting("test.retirement.block", "no").unwrap();
    let server = serve::start_with_server_cert_clocks_and_sync(
        config(), clock.source(), Arc::new(|| true), Duration::from_secs(60),
    ).await.unwrap();
    assert!(!dir.join("ca/retire.json").exists());
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "ca.retired").count(), 1);
    assert!(dial(server.local_addr, &next, &peer).await.is_ok());
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn staging_error_keeps_core_usable_until_next_start() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - (10 * 365 - 1) * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
    let next = Ca::generate_next(now, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let peer = register(&store, &next, "maple", expiry + 1, false);
    symlink("missing", dir.join("ca/promoted")).unwrap();
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let clock = TestTime::new(expiry + 1);
    let server = serve::start_with_server_cert_clocks_and_sync(
        config(), clock.source(), Arc::new(|| true), Duration::from_secs(60),
    ).await.unwrap();
    assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), current.cert_der());
    assert!(dial(server.local_addr, &next, &peer).await.is_ok());
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.retired"));
    server.shutdown().await;
    std::fs::remove_file(dir.join("ca/promoted")).unwrap();
    let server = serve::start_with_server_cert_clocks_and_sync(
        config(), clock.source(), Arc::new(|| true), Duration::from_secs(60),
    ).await.unwrap();
    assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), next.cert_der());
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "ca.retired").count(), 1);
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn startup_completes_interrupted_retirement() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap();
    let old = nova_pki::sha384_hex(current.cert_der());
    let new = nova_pki::sha384_hex(next.cert_der());
    std::fs::create_dir(dir.join("ca/retired")).unwrap();
    std::fs::write(dir.join("ca/retire.json"),
        serde_json::json!({"old": old, "new": new}).to_string()).unwrap();
    std::fs::rename(dir.join("ca/ca.key"), dir.join("ca").join(format!("{old}.key.dying")))
        .unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        TestTime::new(now).source(), Arc::new(|| false), Duration::from_secs(60),
    ).await.unwrap();
    assert_eq!(Ca::load(&dir.join("ca")).unwrap().cert_der(), next.cert_der());
    assert!(!dir.join("ca/retire.json").exists());
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "ca.retired").count(), 1);
    server.shutdown().await;
    std::fs::write(dir.join("ca/retire.json"),
        serde_json::json!({"old": old, "new": new}).to_string()).unwrap();
    let restarted = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        TestTime::new(now).source(), Arc::new(|| false), Duration::from_secs(60),
    ).await.unwrap();
    assert!(!dir.join("ca/retire.json").exists());
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "ca.retired").count(), 1);
    restarted.shutdown().await;
}

#[tokio::test]
async fn missing_or_old_control_waits_until_last_year() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp() - 86_400;
    init::init(&dir, &["127.0.0.1".into()], now - 9 * 365 * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, false);
    let magnet = register(&store, &current, "magnet", now, true);
    let clock = TestTime::new(now - 100);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    let _node = dial(server.local_addr, &current, &maple).await.unwrap();
    let control = dial_minor(server.local_addr, &current, &magnet, &magnet.cert, 16)
        .await.unwrap();
    let fp = nova_pki::sha384_hex(next.cert_der());
    store.confirm_trust("maple", &fp, now - 100).unwrap();
    let old = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(nova_core::daemon::server_cert::load(&dir).unwrap().der == old);
    store.confirm_trust("magnet", &fp, now - 100).unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(nova_core::daemon::server_cert::load(&dir).unwrap().der == old);
    drop(control);
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(nova_core::daemon::server_cert::load(&dir).unwrap().der == old);
    clock.advance(100);
    tokio::time::sleep(Duration::from_millis(160)).await;
    clock.advance(86_400);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if dial(server.local_addr, &next, &maple).await.is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("last-year switch did not happen");
    assert!(dial(server.local_addr, &current, &magnet).await.is_err());
    let audits = store.list_audit().unwrap();
    let entries: Vec<_> = audits.iter()
        .filter(|entry| entry.action == "ca.server.switch").collect();
    assert_eq!(entries.len(), 1);
    let details: serde_json::Value = serde_json::from_str(&entries[0].params_json).unwrap();
    assert_eq!(details["reason"], "last_year");
    assert_eq!(details["missing"], 1);
    let notice = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(item) = store.list_attention(true).unwrap().into_iter().find(|item| {
                item.node == "magnet" && item.detail.as_deref()
                    == Some("magnet tendrá que vincularse otra vez.")
            }) { break item; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("last-year attention was not updated");
    assert_eq!(notice.node, "magnet");
    drop(_node);
    clock.advance(91 * 86_400);
    let notice = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(item) = store.list_attention(true).unwrap().into_iter().find(|item| {
                item.node == "maple" && item.detail.as_deref()
                    .is_some_and(|text| text.contains("Conéctalo a Nova"))
            }) { break item; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("confirmed offline device received the wrong attention");
    assert!(!notice.detail.unwrap().contains("vincularse otra vez"));
    server.shutdown().await;
}

#[tokio::test]
async fn unconfirmed_last_year_device_requires_pairing_again() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 9 * 365 * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    Ca::generate_next(now + 60, &current).unwrap().save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
    let at = expiry - 365 * 86_400;
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        TestTime::new(at).source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter().any(|item| {
                item.node == "peer" && item.detail.as_deref()
                    == Some("peer tendrá que vincularse otra vez.")
            }) { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("unconfirmed device did not receive the pairing warning");
    server.shutdown().await;
}

#[tokio::test]
async fn restart_after_backup_recovers_and_ignores_child_nodes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp() - 86_400;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, false);
    store.insert_node(&Node {
        id: "maple/wsl".into(), display_name: "Maple WSL".into(), parent_id: Some("maple".into()),
        os: "linux".into(), user: "user".into(), host: "host".into(),
        fingerprint: "child".into(), role: Role::Node, status: NodeStatus::Offline,
        bound_at: now, last_seen: None, client_version: None, inventory_json: None,
    }).unwrap();
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let old = std::fs::read(dir.join("server/server.crt")).unwrap();
    std::fs::write(dir.join("server/server.crt.auto.bak"), &old).unwrap();
    let clock = TestTime::new(now);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    clock.advance(86_400);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if dial(server.local_addr, &next, &maple).await.is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch did not recover from backup-only state");
    assert_eq!(std::fs::read(dir.join("server/server.crt.auto.bak")).unwrap(), old);
    let entries = store.list_audit().unwrap();
    assert_eq!(entries.iter().filter(|entry| entry.action == "ca.server.switch").count(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn audit_failure_restores_old_leaf_and_retries() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp() - 86_400;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, false);
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    store.set_setting("test.block_switch", "1").unwrap();
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    db.execute_batch("CREATE TRIGGER test_switch_audit_failure BEFORE INSERT ON audit_log
        WHEN NEW.action = 'ca.server.switch' AND
        (SELECT value FROM settings WHERE key = 'test.block_switch') = '1'
        BEGIN SELECT RAISE(ABORT, 'test audit failure'); END;").unwrap();
    drop(db);
    let original = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    let clock = TestTime::new(now);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    clock.advance(86_400);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch.intent") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch intent was not recorded");
    let guard = std::fs::OpenOptions::new().read(true).write(true)
        .open(dir.join("server/renew.lock")).unwrap();
    guard.lock().unwrap();
    assert_eq!(nova_core::daemon::server_cert::load(&dir).unwrap().der, original);
    assert!(dial(server.local_addr, &current, &maple).await.is_ok());
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch"));
    store.set_setting("test.block_switch", "0").unwrap();
    drop(guard);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if dial(server.local_addr, &next, &maple).await.is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch did not retry after audit failure");
    let audit = store.list_audit().unwrap();
    assert_eq!(audit.iter().filter(|entry| entry.action == "ca.server.switch").count(), 1);
    assert_eq!(audit.iter().filter(|entry| entry.action == "ca.server.switch.intent").count(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn forward_clock_jump_does_not_trigger_last_year() {
    use std::sync::atomic::{AtomicI64, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 8 * 365 * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _maple = register(&store, &current, "maple", now, false);
    let clock = Arc::new(AtomicI64::new(now));
    let source = clock.clone();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || source.load(Ordering::SeqCst)), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    clock.store(now + 366 * 86_400, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch"));
    server.shutdown().await;
}

#[tokio::test]
async fn noncredible_clock_does_not_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 2_000).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let server_key = PkiKey::load(&dir.join("server/server.key")).unwrap();
    let leaf = current.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
    std::fs::write(dir.join("server/server.crt"), pem::encode(&pem::Pem::new(
        "CERTIFICATE", leaf.der,
    ))).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now - 1_000, false);
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let original = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now - 1000), Duration::from_millis(50),
    ).await.unwrap();
    assert!(dial(server.local_addr, &current, &maple).await.is_ok());
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(nova_core::daemon::server_cert::load(&dir).unwrap().der, original);
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch"));
    server.shutdown().await;
}

#[tokio::test]
async fn switch_wait_survives_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    store.confirm_trust("peer", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let original = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let first = serve::start_with_server_cert_clocks_and_sync(
        config(), TestTime::new(now).source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("initial agreement was not saved");
    first.shutdown().await;
    let second = serve::start_with_server_cert_clocks_and_sync(
        config(), TestTime::new(now + 25 * 3600).source(), Arc::new(|| true),
        Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if nova_core::daemon::server_cert::load(&dir).unwrap().der != original { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch did not survive restart");
    second.shutdown().await;
}

#[tokio::test]
async fn persisted_wait_boundary_and_success_clear_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    store.confirm_trust("peer", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let original = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let first = serve::start_with_server_cert_clocks_and_sync(
        config(), TestTime::new(now).source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    first.shutdown().await;
    let second = serve::start_with_server_cert_clocks_and_sync(
        config(), TestTime::new(now + 86_399).source(), Arc::new(|| true),
        Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(nova_core::daemon::server_cert::load(&dir).unwrap().der, original);
    second.shutdown().await;
    let sync_dir = dir.clone();
    let synchronized = Arc::new(move || {
        let store = Store::open(sync_dir.join("core.db")).unwrap();
        !store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.server.switch")
    });
    let third = serve::start_with_server_cert_clocks_and_sync(
        config(), TestTime::new(now + 86_400).source(), synchronized,
        Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if nova_core::daemon::server_cert::load(&dir).unwrap().der != original { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch did not pass at exactly 86400 seconds");
    third.shutdown().await;
    assert_eq!(store.get_setting("ca.switch.agreed").unwrap().as_deref(), Some(""));
}

#[tokio::test]
async fn two_hours_daily_switches_across_restarts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    store.confirm_trust("peer", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let original = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    for day in 0..3 {
        let clock = TestTime::new(now + day * 86_400);
        let server = serve::start_with_server_cert_clocks_and_sync(
            Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
            clock.source(), Arc::new(|| true), Duration::from_millis(50),
        ).await.unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        clock.advance(2 * 3600);
        tokio::time::sleep(Duration::from_millis(250)).await;
        let switched = nova_core::daemon::server_cert::load(&dir).unwrap().der != original;
        server.shutdown().await;
        if switched { return; }
    }
    panic!("daily restarts prevented the switch");
}

#[tokio::test]
async fn persisted_wait_clears_on_stay() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    let fp = nova_pki::sha384_hex(next.cert_der());
    store.confirm_trust("peer", &fp, now).unwrap();
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        TestTime::new(now).source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    let _missing = register(&store, &current, "missing", now, false);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().as_deref() == Some("") { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("stay did not clear the agreement");
    server.shutdown().await;
}

#[tokio::test]
async fn suspended_time_remains_excluded_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    store.confirm_trust("peer", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let original = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    let clock = TestTime::new(now);
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let server = serve::start_with_server_cert_clocks_and_sync(
        config(), clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    clock.wall.fetch_add(8 * 3600, std::sync::atomic::Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(250)).await;
    server.shutdown().await;
    let saved: serde_json::Value = serde_json::from_str(
        &store.get_setting("ca.switch.agreed").unwrap().unwrap(),
    ).unwrap();
    assert_eq!(saved["elapsed"], 0);
    assert_eq!(saved["seen"], now + 8 * 3600);
    let restarted = serve::start_with_server_cert_clocks_and_sync(
        config(), TestTime::new(now + 86_400).source(), Arc::new(|| true),
        Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(nova_core::daemon::server_cert::load(&dir).unwrap().der, original);
    restarted.shutdown().await;
}

#[tokio::test]
async fn unavailable_successor_clears_and_restarts_agreement() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    store.confirm_trust("peer", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let original = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    let clock = TestTime::new(now);
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let server = serve::start_with_server_cert_clocks_and_sync(
        config(), clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    std::fs::rename(dir.join("ca/next"), dir.join("ca/next-held")).unwrap();
    clock.wall.fetch_add(8 * 3600, std::sync::atomic::Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;
    server.shutdown().await;
    assert_eq!(store.get_setting("ca.switch.agreed").unwrap().as_deref(), Some(""));
    std::fs::rename(dir.join("ca/next-held"), dir.join("ca/next")).unwrap();
    let restart_clock = TestTime::new(now + 86_400);
    let restarted = serve::start_with_server_cert_clocks_and_sync(
        config(), restart_clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    restart_clock.advance(86_399);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(nova_core::daemon::server_cert::load(&dir).unwrap().der, original);
    restart_clock.advance(1);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("new agreement did not switch after 24 hours");
    restarted.shutdown().await;
}

#[tokio::test]
async fn failed_suspension_write_retries_before_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    store.confirm_trust("peer", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let original = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    let clock = TestTime::new(now);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    store.set_setting("test.block.adjustment", "yes").unwrap();
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    db.execute_batch("CREATE TRIGGER test_adjustment_failure BEFORE UPDATE ON settings
        WHEN NEW.key = 'ca.switch.agreed' AND EXISTS (
            SELECT 1 FROM settings WHERE key = 'test.block.adjustment' AND value = 'yes'
        ) BEGIN SELECT RAISE(ABORT, 'test adjustment failure'); END;").unwrap();
    drop(db);
    clock.wall.fetch_add(8 * 3600, std::sync::atomic::Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(250)).await;
    clock.advance(16 * 3600);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(nova_core::daemon::server_cert::load(&dir).unwrap().der, original);
    let saved: serde_json::Value = serde_json::from_str(
        &store.get_setting("ca.switch.agreed").unwrap().unwrap(),
    ).unwrap();
    assert_eq!(saved["elapsed"], 0);
    store.set_setting("test.block.adjustment", "no").unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let saved = store.get_setting("ca.switch.agreed").unwrap().unwrap();
            let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
            if saved["elapsed"] == 16 * 3600 { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("agreement write was not retried");
    assert_eq!(nova_core::daemon::server_cert::load(&dir).unwrap().der, original);
    clock.advance(8 * 3600);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("proven time was lost after failed writes");
    server.shutdown().await;
}

#[tokio::test]
async fn failed_clear_blocks_new_agreement_until_cleared() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    let fp = nova_pki::sha384_hex(next.cert_der());
    store.confirm_trust("peer", &fp, now).unwrap();
    let clock = TestTime::new(now);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    store.set_setting("test.block.clear", "yes").unwrap();
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    db.execute_batch("CREATE TRIGGER test_clear_failure BEFORE UPDATE ON settings
        WHEN NEW.key = 'ca.switch.agreed' AND NEW.value = '' AND EXISTS (
            SELECT 1 FROM settings WHERE key = 'test.block.clear' AND value = 'yes'
        ) BEGIN SELECT RAISE(ABORT, 'test clear failure'); END;").unwrap();
    drop(db);
    let _missing = register(&store, &current, "missing", now, false);
    tokio::time::sleep(Duration::from_millis(200)).await;
    store.confirm_trust("missing", &fp, now).unwrap();
    clock.advance(86_400);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch"));
    store.set_setting("test.block.clear", "no").unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch"));
    clock.advance(86_399);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch"));
    clock.advance(1);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch did not resume after clearing and a new 24 hours");
    server.shutdown().await;
}

#[tokio::test]
async fn failed_clear_after_switch_does_not_reuse_agreement() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let peer = register(&store, &current, "peer", now, false);
    let fp = nova_pki::sha384_hex(next.cert_der());
    store.confirm_trust("peer", &fp, now).unwrap();
    let original = std::fs::read(dir.join("server/server.crt")).unwrap();
    store.set_setting("ca.switch.agreed", &serde_json::json!({
        "fingerprint": fp, "reason": "all_confirmed", "elapsed": 86_399, "seen": now,
    }).to_string()).unwrap();
    store.set_setting("test.block.clear", "yes").unwrap();
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    db.execute_batch("CREATE TRIGGER test_clear_failure BEFORE UPDATE ON settings
        WHEN NEW.key = 'ca.switch.agreed' AND NEW.value = '' AND EXISTS (
            SELECT 1 FROM settings WHERE key = 'test.block.clear' AND value = 'yes'
        ) BEGIN SELECT RAISE(ABORT, 'test clear failure'); END;").unwrap();
    drop(db);
    let clock = TestTime::new(now);
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let server = serve::start_with_server_cert_clocks_and_sync(
        config(), clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    clock.advance(1);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if dial(server.local_addr, &next, &peer).await.is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("successful switch was not loaded after clear failed");
    assert!(store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()));
    server.shutdown().await;
    std::fs::write(dir.join("server/server.crt"), original).unwrap();
    let restart_clock = TestTime::new(now + 25 * 3600);
    let restarted = serve::start_with_server_cert_clocks_and_sync(
        config(), restart_clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|e| e.action == "ca.server.switch").count(), 1);
    store.set_setting("test.block.clear", "no").unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(store.list_audit().unwrap().iter()
        .filter(|e| e.action == "ca.server.switch").count(), 1);
    restart_clock.advance(86_400);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter()
                .filter(|e| e.action == "ca.server.switch").count() == 2 { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("new agreement did not switch after 24 hours");
    restarted.shutdown().await;
}

async fn assert_suspension_does_not_count(seconds: i64, lose_sync: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    store.confirm_trust("peer", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let clock = TestTime::new(now);
    let sync = Arc::new(AtomicBool::new(true));
    let sync_source = sync.clone();
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(move || sync_source.load(Ordering::SeqCst)),
        Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    if lose_sync {
        sync.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    clock.wall.fetch_add(seconds, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(200)).await;
    sync.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(200)).await;
    clock.advance(86_400 - seconds);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch"));
    server.shutdown().await;
}

#[tokio::test]
async fn short_suspension_is_not_agreement() {
    assert_suspension_does_not_count(1800, false).await;
}

#[tokio::test]
async fn unsynchronized_suspension_is_not_agreement() {
    assert_suspension_does_not_count(8 * 3600, true).await;
}

#[tokio::test]
async fn synchronized_suspension_is_not_agreement() {
    assert_suspension_does_not_count(8 * 3600, false).await;
}

#[tokio::test]
async fn unsynchronized_stay_resets_agreement() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    let fp = nova_pki::sha384_hex(next.cert_der());
    store.confirm_trust("peer", &fp, now).unwrap();
    let clock = TestTime::new(now);
    let sync = Arc::new(AtomicBool::new(true));
    let sync_source = sync.clone();
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(move || sync_source.load(Ordering::SeqCst)),
        Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    sync.store(false, Ordering::SeqCst);
    let _missing = register(&store, &current, "missing", now, false);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().as_deref() == Some("") { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("unsynchronized stay did not clear the agreement");
    clock.advance(86_400);
    tokio::time::sleep(Duration::from_millis(200)).await;
    store.confirm_trust("missing", &fp, now + 86_400).unwrap();
    sync.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch"));
    server.shutdown().await;
}

async fn unreadable_material_breaks_agreement(problem: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    store.confirm_trust("peer", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let clock = TestTime::new(now);
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let server = serve::start_with_server_cert_clocks_and_sync(
        config(), clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    let key = if problem == "next" { dir.join("ca/next/ca.key") }
        else { dir.join("server/server.key") };
    let held = dir.join("held.key");
    std::fs::rename(&key, &held).unwrap();
    clock.advance(3600);
    tokio::time::sleep(Duration::from_millis(300)).await;
    server.shutdown().await;
    if problem == "next" {
        next.save_next(&dir.join("ca")).unwrap();
    } else {
        std::fs::rename(&held, &key).unwrap();
    }
    let restarted_clock = TestTime::new(now + 86_400);
    let restarted = serve::start_with_server_cert_clocks_and_sync(
        config(), restarted_clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch"));
    restarted_clock.advance(86_400);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch did not resume after a new 24 hours");
    restarted.shutdown().await;
}

#[tokio::test]
async fn unreadable_next_breaks_agreement() {
    unreadable_material_breaks_agreement("next").await;
}

#[tokio::test]
async fn unreadable_server_key_breaks_agreement() {
    unreadable_material_breaks_agreement("server").await;
}

async fn malformed_agreement_recovers(missing_successor: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    store.confirm_trust("peer", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let clock = TestTime::new(now);
    let config = || Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    if missing_successor {
        let server = serve::start_with_server_cert_clocks_and_sync(
            config(), clock.source(), Arc::new(|| true), Duration::from_millis(50),
        ).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if store.get_setting("ca.switch.agreed").unwrap().is_some_and(|s| !s.is_empty()) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }).await.unwrap();
        std::fs::rename(dir.join("ca/next"), dir.join("ca/next-held")).unwrap();
        let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
        db.execute_batch("INSERT OR REPLACE INTO settings(key,value)
            VALUES ('ca.switch.agreed', x'ff')").unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if matches!(store.get_setting("ca.switch.agreed"), Ok(Some(s)) if s.is_empty()) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }).await.expect("malformed agreement was not cleared");
        std::fs::rename(dir.join("ca/next-held"), dir.join("ca/next")).unwrap();
        wait_for_fresh_agreement_and_switch(&store, &clock).await;
        server.shutdown().await;
    } else {
        let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
        db.execute_batch("INSERT OR REPLACE INTO settings(key,value)
            VALUES ('ca.switch.agreed', x'ff')").unwrap();
        let server = serve::start_with_server_cert_clocks_and_sync(
            config(), clock.source(), Arc::new(|| true), Duration::from_millis(50),
        ).await.unwrap();
        wait_for_fresh_agreement_and_switch(&store, &clock).await;
        server.shutdown().await;
    }
}

async fn wait_for_fresh_agreement_and_switch(store: &Store, clock: &TestTime) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(Some(value)) = store.get_setting("ca.switch.agreed") {
                if serde_json::from_str::<serde_json::Value>(&value).is_ok() { break; }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("fresh agreement was not recorded");
    clock.advance(86_399);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch"));
    clock.advance(1);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|e| e.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("fresh agreement did not switch after 24 hours");
}

#[tokio::test]
async fn malformed_agreement_does_not_prevent_recovery() {
    malformed_agreement_recovers(true).await;
}

#[tokio::test]
async fn malformed_agreement_at_start_does_not_prevent_recovery() {
    malformed_agreement_recovers(false).await;
}

#[tokio::test]
async fn audit_read_failure_ends_agreement() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "peer", now, false);
    let fp = nova_pki::sha384_hex(next.cert_der());
    store.confirm_trust("peer", &fp, now).unwrap();
    store.set_setting("ca.switch.agreed", &serde_json::json!({
        "fingerprint": fp, "reason": "all_confirmed", "elapsed": 86_399, "seen": now,
    }).to_string()).unwrap();
    let clock = TestTime::new(now);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(500),
    ).await.unwrap();
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    db.execute_batch("ALTER TABLE audit_log RENAME TO test_held_audit_log").unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap().as_deref() == Some("") { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("audit read failure did not clear the agreement");
    db.execute_batch("ALTER TABLE test_held_audit_log RENAME TO audit_log").unwrap();
    wait_for_fresh_agreement_and_switch(&store, &clock).await;
    server.shutdown().await;
}

#[tokio::test]
async fn no_successor_does_not_write_agreement() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    db.execute_batch("CREATE TABLE test_agreement_writes (n INTEGER);
        CREATE TRIGGER test_agreement_insert AFTER INSERT ON settings
        WHEN NEW.key = 'ca.switch.agreed' BEGIN INSERT INTO test_agreement_writes VALUES (1); END;
        CREATE TRIGGER test_agreement_update AFTER UPDATE ON settings
        WHEN NEW.key = 'ca.switch.agreed' BEGIN INSERT INTO test_agreement_writes VALUES (1); END;")
        .unwrap();
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        TestTime::new(now).source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    server.shutdown().await;
    let count: i64 = db.query_row("SELECT count(*) FROM test_agreement_writes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn persisted_switch_wait_rejects_invalid_or_untrusted_evidence() {
    for case in ["early", "future", "damaged", "unsynchronized", "fingerprint", "reason",
        "negative", "negative_seen"]
    {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = chrono::Utc::now().timestamp();
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let current = Ca::load(&dir.join("ca")).unwrap();
        let next = Ca::generate_next(now + 60, &current).unwrap();
        next.save_next(&dir.join("ca")).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        let _peer = register(&store, &current, "peer", now, false);
        let fp = nova_pki::sha384_hex(next.cert_der());
        store.confirm_trust("peer", &fp, now).unwrap();
        let at = now + if case == "early" { 2 * 3600 } else { 25 * 3600 };
        let seen = if case == "future" { at + 1 }
            else if case == "negative_seen" { -1 } else { now };
        let fingerprint = if case == "fingerprint" { "other" } else { &fp };
        let reason = if case == "reason" { "last_year" } else { "all_confirmed" };
        let value = if case == "damaged" { "damaged".to_owned() } else {
            let elapsed = if case == "negative" { -1 } else { 0 };
            serde_json::json!({"fingerprint": fingerprint, "reason": reason,
                "elapsed": elapsed, "seen": seen}).to_string()
        };
        store.set_setting("ca.switch.agreed", &value).unwrap();
        let original = nova_core::daemon::server_cert::load(&dir).unwrap().der;
        let synced = case != "unsynchronized";
        let server = serve::start_with_server_cert_clocks_and_sync(
            Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
            TestTime::new(at).source(), Arc::new(move || synced), Duration::from_millis(50),
        ).await.unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        server.shutdown().await;
        assert_eq!(nova_core::daemon::server_cert::load(&dir).unwrap().der, original, "{case}");
        let saved = store.get_setting("ca.switch.agreed").unwrap().unwrap();
        let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
        let expected = if case == "early" { 2 * 3600 } else { 0 };
        assert_eq!(saved["elapsed"], expected, "{case}");
        assert_eq!(saved["fingerprint"], fp, "{case}");
        assert_eq!(saved["reason"], "all_confirmed", "{case}");
        if synced {
            assert_eq!(saved["seen"], at, "{case}");
        } else {
            assert!(saved["seen"].is_null(), "{case}");
        }
    }
}

#[tokio::test]
async fn switch_requires_two_checks_at_least_one_day_apart() {
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "maple", now, false);
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let wall = Arc::new(AtomicI64::new(now));
    let mono = Arc::new(AtomicU64::new(0));
    let wall_clock = wall.clone();
    let monotonic_clock = mono.clone();
    let original = nova_core::daemon::server_cert::load(&dir).unwrap().der;
    let server = serve::start_with_server_cert_clocks(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || (wall_clock.load(Ordering::SeqCst),
            Duration::from_secs(monotonic_clock.load(Ordering::SeqCst)))),
        Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(nova_core::daemon::server_cert::load(&dir).unwrap().der == original,
        "switch happened before the 24-hour check");
    wall.store(now + 86_400, Ordering::SeqCst);
    mono.store(86_400, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if nova_core::daemon::server_cert::load(&dir).unwrap().der != original { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch did not happen after both clocks advanced");
    server.shutdown().await;
}

#[tokio::test]
async fn unsynchronized_future_start_recovers_after_clock_correction() {
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "maple", now, false);
    let wall = Arc::new(AtomicI64::new(now + 9 * 365 * 86_400));
    let mono = Arc::new(AtomicU64::new(0));
    let wall_clock = wall.clone();
    let monotonic_clock = mono.clone();
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || (wall_clock.load(Ordering::SeqCst),
            Duration::from_secs(monotonic_clock.load(Ordering::SeqCst)))),
        Arc::new(|| false), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    wall.fetch_add(86_400, Ordering::SeqCst);
    mono.store(86_400, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.server.switch"));
    wall.store(now, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(160)).await;
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    wall.store(now + 86_400, Ordering::SeqCst);
    mono.store(172_800, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("rotation did not resume after correction");
    server.shutdown().await;
}

async fn assert_clock_reanchors(start_offset: i64, correction: i64) {
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "maple", now, false);
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let wall = Arc::new(AtomicI64::new(now + start_offset));
    let mono = Arc::new(AtomicU64::new(0));
    let wall_clock = wall.clone();
    let monotonic_clock = mono.clone();
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || (wall_clock.load(Ordering::SeqCst),
            Duration::from_secs(monotonic_clock.load(Ordering::SeqCst)))),
        Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    wall.store(now + correction, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.server.switch"));
    wall.store(now + correction + 86_400, Ordering::SeqCst);
    mono.store(86_400, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("rotation did not resume after clock correction");
    server.shutdown().await;
}

#[tokio::test]
async fn late_ntp_correction_reanchors_without_restart() {
    assert_clock_reanchors(7200, 0).await;
}

#[tokio::test]
async fn synchronized_overnight_suspends_do_not_restart_switch_wait() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp() - 4 * 86_400;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _maple = register(&store, &current, "maple", now, false);
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let clock = TestTime::new(now);
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    for day in 0..2 {
        clock.advance(8 * 3600);
        tokio::time::sleep(Duration::from_millis(120)).await;
        clock.wall.fetch_add(8 * 3600, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(120)).await;
        clock.advance(8 * 3600);
        tokio::time::sleep(Duration::from_millis(120)).await;
        if day == 0 {
            assert!(!store.list_audit().unwrap().iter()
                .any(|entry| entry.action == "ca.server.switch"), "sleep counted toward wait");
        }
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("overnight suspension repeatedly restarted the switch wait");
    server.shutdown().await;
}

#[tokio::test]
async fn two_hour_suspend_reanchors_without_restart() {
    assert_clock_reanchors(0, 7200).await;
}

async fn assert_last_year_evidence(synchronized: bool, days_left: i64) {
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    let age = (10 * 365 - days_left) * 86_400;
    init::init(&dir, &["127.0.0.1".into()], now - age).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _peer = register(&store, &current, "maple", now, false);
    let wall = Arc::new(AtomicI64::new(now));
    let mono = Arc::new(AtomicU64::new(0));
    let wall_clock = wall.clone();
    let monotonic_clock = mono.clone();
    let server = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || (wall_clock.load(Ordering::SeqCst),
            Duration::from_secs(monotonic_clock.load(Ordering::SeqCst)))),
        Arc::new(move || synchronized), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.server.switch"));
    wall.store(now + 86_400, Ordering::SeqCst);
    mono.store(86_400, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("eligible last-year switch did not happen");
    server.shutdown().await;
}

#[tokio::test]
async fn synchronized_last_year_switch_waits_for_double_check() {
    assert_last_year_evidence(true, 365).await;
}

#[tokio::test]
async fn unsynchronized_clock_can_switch_within_90_days_after_double_check() {
    assert_last_year_evidence(false, 90).await;
}

#[cfg(unix)]
#[tokio::test]
async fn failed_protocol_write_does_not_close_control_session() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let magnet = register(&store, &current, "magnet", now, true);
    store.confirm_trust("magnet", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    db.execute_batch("CREATE TRIGGER test_protocol_failure BEFORE INSERT ON settings
        WHEN NEW.key = 'ca.rotation.protocol.magnet'
        BEGIN SELECT RAISE(ABORT, 'test protocol failure'); END;").unwrap();
    drop(db);
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let mut control = dial(server.local_addr, &current, &magnet).await.unwrap();
    control.send(&nova_proto::Envelope::new(
        "alive", "magnet", None,
        nova_proto::Message::ControlAttentionList(nova_proto::ControlAttentionList { all: None }),
    )).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let nova_link::Event::Message(reply) = control.next().await.unwrap() {
                if reply.r#ref.as_deref() == Some("alive") { break; }
            }
        }
    }).await.expect("control session was closed after storage failure");
    let response = operator_request(&dir, serde_json::json!({"id": 1, "op": "node.list"})).await;
    assert_eq!(response["rotation"]["confirmed"], 0);
    assert_eq!(response["rotation"]["missing"][0]["reason"], "pending");
    server.shutdown().await;
}

#[tokio::test]
async fn successor_load_error_preserves_live_trust_until_real_absence() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &next, "maple", now, false);
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50),
    ).await.unwrap();
    assert!(dial(server.local_addr, &current, &maple).await.is_ok());
    std::fs::rename(dir.join("ca/next"), dir.join("ca/next-held")).unwrap();
    std::fs::write(dir.join("ca/next"), b"not a directory").unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(dial(server.local_addr, &current, &maple).await.is_ok(), "last good CA lost");
    std::fs::rename(dir.join("ca/next"), dir.join("ca/next-invalid")).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if dial(server.local_addr, &current, &maple).await.is_err() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("absent CA remained trusted");
    server.shutdown().await;
}

#[tokio::test]
async fn renewal_waits_for_brief_certificate_lock_contention() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, false);
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let mut node = dial(server.local_addr, &current, &maple).await.unwrap();
    let guard = std::fs::OpenOptions::new().read(true).write(true)
        .open(dir.join("server/renew.lock")).unwrap();
    guard.lock().unwrap();
    let release = async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        drop(guard);
    };
    let ((ca, _), ()) = tokio::join!(renewal_ca(&mut node, &maple), release);
    assert!(ca == nova_pair::hex(current.cert_der()));
    server.shutdown().await;
}

#[tokio::test]
async fn renewal_gives_up_after_two_seconds_without_closing_session() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let magnet = register(&store, &current, "magnet", now, true);
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let mut control = dial(server.local_addr, &current, &magnet).await.unwrap();
    let guard = std::fs::OpenOptions::new().read(true).write(true)
        .open(dir.join("server/renew.lock")).unwrap();
    guard.lock().unwrap();
    control.send(&nova_proto::Envelope::new("renew-timeout", "magnet", None,
        nova_proto::Message::CertRenew(nova_proto::CertRenew {
            csr: nova_pair::hex(&magnet.key.csr_der().unwrap()), nonce: "nonce".into(),
        }))).await.unwrap();
    let started = tokio::time::Instant::now();
    let reply = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let nova_link::Event::Message(reply) = control.next().await.unwrap() {
                if reply.r#ref.as_deref() == Some("renew-timeout") { break reply; }
            }
        }
    }).await.expect("renewal did not time out");
    assert!(started.elapsed() >= Duration::from_millis(1900));
    assert!(matches!(reply.message, nova_proto::Message::CertRenewResult(result)
        if result.reason == Some(nova_proto::CertRenewReason::Unavailable) && result.bundle.is_none()));
    assert_eq!(store.list_certificates("magnet").unwrap().len(), 1);
    drop(guard);
    let (ca, _) = renewal_ca(&mut control, &magnet).await;
    assert!(ca == nova_pair::hex(current.cert_der()));
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn pairing_reports_material_error_as_internal_not_busy() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let (client, listener) = begin_pair(
        &dir, &tmp.path().join("maple"), "maple", nova_pair::App::Client,
    ).await;
    std::fs::rename(dir.join("server/server.key"), dir.join("server/server.key-held")).unwrap();
    let response = operator_request(&dir, serde_json::json!({
        "id": 2, "op": "node.approve", "node_id": "maple", "fingerprint": client.fingerprint(),
    })).await;
    assert_eq!(response["error"]["code"], "internal", "{response}");
    assert_eq!(client.state(), nova_pair::State::Announcing);
    listener.stop().await;
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn operator_omits_rotation_when_none_exists() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let response = operator_request(&dir, serde_json::json!({"id": 1, "op": "node.list"})).await;
    assert!(response.get("rotation").is_none(), "{response}");
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn operator_reports_preparing_distributing_and_switched() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 8 * 365 * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50),
    ).await.unwrap();
    let request = || serde_json::json!({"id": 1, "op": "node.list"});
    let preparing = operator_request(&dir, request()).await;
    assert_eq!(preparing["rotation"]["phase"], "preparing");
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let distributing = operator_request(&dir, request()).await;
    assert_eq!(distributing["rotation"]["phase"], "distributing");
    assert!(matches!(nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap(),
        nova_core::daemon::server_cert::Outcome::Renewed(_)));
    let switched = operator_request(&dir, request()).await;
    assert_eq!(switched["rotation"]["phase"], "switched");
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn operator_reports_rotation_and_missing_devices() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _maple = register(&store, &current, "maple", now, false);
    let _magnet = register(&store, &current, "magnet", now, true);
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    store.set_setting("ca.rotation.protocol.magnet", "16").unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let response = operator_request(&dir, serde_json::json!({"id": 1, "op": "node.list"})).await;
    assert_eq!(response["rotation"], serde_json::json!({
        "phase": "distributing", "confirmed": 1,
        "missing": [{"name": "magnet", "reason": "unsupported"}]
    }));
    server.shutdown().await;
}

#[tokio::test]
async fn rotation_attention_starts_exactly_two_years_before_expiry() {
    use std::sync::atomic::{AtomicI64, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
    let at = expiry - 2 * 365 * 86_400 - 1;
    let next = Ca::generate_next(at, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _maple = register(&store, &current, "maple", now, false);
    let wall = Arc::new(AtomicI64::new(at));
    let source = wall.clone();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || source.load(Ordering::SeqCst)), Duration::from_millis(50),
    ).await.unwrap();
    assert!(!store.list_attention(true).unwrap().iter()
        .any(|item| item.session.starts_with("nova.ca.rotation.device:")));
    wall.store(at + 1, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter()
                .any(|item| item.session.starts_with("nova.ca.rotation.device:")) { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("attention did not start at the two-year boundary");
    server.shutdown().await;
}

#[tokio::test]
async fn rotation_attention_is_created_and_cleared_on_confirmation() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 8 * 365 * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _maple = register(&store, &current, "maple", now, false);
    let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
    let date = chrono::DateTime::from_timestamp(expiry, 0).unwrap()
        .with_timezone(&chrono_tz::Europe::Madrid).format("%d/%m/%Y");
    let expected = format!("maple aún no ha recibido el certificado principal nuevo. \
        Conéctalo a Nova antes del {date}.");
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_attention(true).unwrap().iter()
                .any(|item| item.detail.as_deref() == Some(expected.as_str())) { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("rotation attention missing");
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if !store.list_attention(true).unwrap().iter()
                .any(|item| item.detail.as_deref() == Some(expected.as_str())) { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("rotation attention not cleared");
    server.shutdown().await;
}

#[tokio::test]
async fn trust_confirmation_reconciles_using_current_clock_between_checks() {
    use std::sync::atomic::{AtomicI64, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 8 * 365 * 86_400 - 200).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, false);
    let wall = Arc::new(AtomicI64::new(now - 100));
    let source = wall.clone();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || source.load(Ordering::SeqCst)), Duration::from_secs(60),
    ).await.unwrap();
    assert!(store.list_attention(true).unwrap().iter()
        .any(|item| item.session.starts_with("nova.ca.rotation.device:")));
    let mut node = dial(server.local_addr, &current, &maple).await.unwrap();
    wall.store(now + 5, Ordering::SeqCst);
    node.send(&nova_proto::Envelope::new("trust-result", "maple", None,
        nova_proto::Message::TrustUpdateResult(nova_proto::TrustUpdateResult {
            fingerprint: nova_pki::sha384_hex(next.cert_der()), ok: true, reason: None,
        }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if !store.list_attention(true).unwrap().iter()
                .any(|item| item.session.starts_with("nova.ca.rotation.device:")) { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("attention used the previous check's time");
    server.shutdown().await;
}

#[tokio::test]
async fn trust_confirmation_wakes_rotation_attention_without_waiting_for_periodic_check() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 8 * 365 * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let maple = register(&store, &current, "maple", now, false);
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(|| chrono::Utc::now().timestamp()), Duration::from_secs(60),
    ).await.unwrap();
    assert!(store.list_attention(true).unwrap().iter()
        .any(|item| item.session.starts_with("nova.ca.rotation.device:")));
    let mut node = dial(server.local_addr, &current, &maple).await.unwrap();
    node.send(&nova_proto::Envelope::new("trust-result", "maple", None,
        nova_proto::Message::TrustUpdateResult(nova_proto::TrustUpdateResult {
            fingerprint: nova_pki::sha384_hex(next.cert_der()), ok: true, reason: None,
        }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if !store.list_attention(true).unwrap().iter()
                .any(|item| item.session.starts_with("nova.ca.rotation.device:")) { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("confirmation did not wake attention reconciliation");
    server.shutdown().await;
}

#[tokio::test]
async fn stale_confirmation_has_specific_attention_text() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 8 * 365 * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _maple = register(&store, &current, "maple", now, false);
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now - 91 * 86_400)
        .unwrap();
    let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
    let date = chrono::DateTime::from_timestamp(expiry, 0).unwrap()
        .with_timezone(&chrono_tz::Europe::Madrid).format("%d/%m/%Y");
    let expected = format!("maple lleva mucho sin conectarse. Conéctalo a Nova antes del {date}.");
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    assert!(store.list_attention(true).unwrap().iter()
        .any(|item| item.detail.as_deref() == Some(expected.as_str())), "stale notice missing");
    server.shutdown().await;
}

#[tokio::test]
async fn rotation_attention_updates_and_respects_dismissal() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 8 * 365 * 86_400).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let _maple = register(&store, &current, "maple", now, false);
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50),
    ).await.unwrap();
    let rotation_items = || store.list_attention(true).unwrap().into_iter()
        .filter(|item| item.session.starts_with("nova.ca.rotation.device:")).collect::<Vec<_>>();
    let first = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(item) = rotation_items().into_iter().next() { break item; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(rotation_items().len(), 1);
    assert_eq!(rotation_items()[0].id, first.id);
    assert_eq!(rotation_items()[0].updated_at, first.updated_at);
    store.set_setting("ca.rotation.protocol.maple", "16").unwrap();
    assert_eq!(first.title, first.detail.clone().unwrap());
    let changed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(item) = rotation_items().into_iter().next() {
                if item.detail.as_deref().is_some_and(|text| text.contains("necesita actualizar")) {
                    break item;
                }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    assert_eq!(changed.id, first.id);
    assert_eq!(changed.title, changed.detail.clone().unwrap());
    let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
    let date = chrono::DateTime::from_timestamp(expiry, 0).unwrap()
        .with_timezone(&chrono_tz::Europe::Madrid).format("%d/%m/%Y");
    assert_eq!(changed.detail.as_deref(),
        Some(format!("maple necesita actualizar Nova antes del {date}.").as_str()));
    store.resolve_attention(changed.id, "dismissed", now).unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(rotation_items().is_empty());
    store.set_setting("ca.rotation.protocol.maple", "17").unwrap();
    let reopened = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(item) = rotation_items().into_iter().next() { break item; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.unwrap();
    assert_ne!(reopened.id, first.id);
    assert_eq!(reopened.detail, first.detail);
    store.set_node_status("maple", NodeStatus::Revoked).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if rotation_items().is_empty() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("revoked device attention was not cleared");
    server.shutdown().await;
}

#[tokio::test]
async fn restart_reconciles_a_switch_intent_after_certificate_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let params = serde_json::json!({"reason": "all_confirmed", "total": 1,
        "confirmed": 1, "missing": 0, "fingerprint": nova_pki::sha384_hex(next.cert_der())});
    let intent = store.append_audit(&nova_core::storage::NewAuditEntry {
        ts: now, actor: "core".into(), action: "ca.server.switch.intent".into(),
        target_node: None, params_json: params.to_string(), outcome: "pending".into(),
    }).unwrap();
    assert!(matches!(nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap(),
        nova_core::daemon::server_cert::Outcome::Renewed(_)));
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter().any(|entry| entry.action == "ca.server.switch") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("switch intent was not reconciled");
    let entries = store.list_audit().unwrap();
    let completed: Vec<_> = entries.iter().filter(|entry| entry.action == "ca.server.switch").collect();
    assert_eq!(completed.len(), 1);
    let details: serde_json::Value = serde_json::from_str(&completed[0].params_json).unwrap();
    assert_eq!(details["intent_seq"], intent.seq);
    assert_eq!(details["reason"], "all_confirmed");
    server.shutdown().await;
}

#[tokio::test]
async fn restart_reconciles_multiple_intents_without_duplicate_switch_audit() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    for reason in ["all_confirmed", "last_year"] {
        let params = serde_json::json!({"reason": reason, "total": 1,
            "confirmed": 0, "missing": 1, "fingerprint": nova_pki::sha384_hex(next.cert_der())});
        store.append_audit(&nova_core::storage::NewAuditEntry {
            ts: now, actor: "core".into(), action: "ca.server.switch.intent".into(),
            target_node: None, params_json: params.to_string(), outcome: "pending".into(),
        }).unwrap();
    }
    assert!(matches!(nova_core::daemon::server_cert::switch_server_cert(&dir, now).unwrap(),
        nova_core::daemon::server_cert::Outcome::Renewed(_)));
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let audit = store.list_audit().unwrap();
    assert_eq!(audit.iter().filter(|entry| entry.action == "ca.server.switch").count(), 1);
    assert_eq!(audit.iter().filter(|entry| entry.action == "ca.server.switch.cancelled").count(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn restart_cancels_intent_if_certificate_was_not_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = Ca::load(&dir.join("ca")).unwrap();
    let next = Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let params = serde_json::json!({"reason": "all_confirmed", "total": 1,
        "confirmed": 1, "missing": 0, "fingerprint": nova_pki::sha384_hex(next.cert_der())});
    let intent = store.append_audit(&nova_core::storage::NewAuditEntry {
        ts: now, actor: "core".into(), action: "ca.server.switch.intent".into(),
        target_node: None, params_json: params.to_string(), outcome: "pending".into(),
    }).unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let entries = store.list_audit().unwrap();
    let cancelled = entries.iter().find(|entry| entry.action == "ca.server.switch.cancelled")
        .expect("unexecuted intent was not cancelled");
    let details: serde_json::Value = serde_json::from_str(&cancelled.params_json).unwrap();
    assert_eq!(details["intent_seq"], intent.seq);
    assert!(!entries.iter().any(|entry| entry.action == "ca.server.switch"));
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
