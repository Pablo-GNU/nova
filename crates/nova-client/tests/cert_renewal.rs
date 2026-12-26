use nova_link::{Acceptor, CertStatus, Config, Event, HelloPolicy};
use nova_pair::{Announcement, Announcer, App, Bundle, ClientInfo, PairingClient, hex};
use nova_proto::Message;
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::{net::TcpListener, sync::oneshot};

struct Mdns;
impl Announcer for Mdns {
    fn announce(&self, _: &Announcement) -> std::io::Result<()> { Ok(()) }
    fn withdraw(&self) {}
}
fn now() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 }
struct Fixture {
    dir: tempfile::TempDir,
    client: PairingClient,
    ca: nova_pki::Ca,
    listener: TcpListener,
    acceptor: Acceptor,
    old_serial: String,
}
impl Fixture {
    async fn new() -> Self { Self::with_age(11).await }
    async fn with_age(days: i64) -> Self { Self::with_issued(now() - days * 86400).await }
    async fn with_issued(issued: i64) -> Self {
        let t = now();
        let dir = tempfile::tempdir().unwrap();
        let client = PairingClient::open(dir.path(), App::Client, ClientInfo { name: "node".into(), os: "test".into(), user: "test".into() }).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ca = nova_pki::Ca::generate(issued.min(t - 12 * 86400) - 86400).unwrap();
        let key = nova_pki::PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &key, t).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let pairing = client.start(Arc::new(Mdns), "127.0.0.1:0".parse().unwrap()).await.unwrap();
        let mut contact = nova_pair::connect(&pairing.endpoint.to_string(), None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let initial = ca.issue_client(&csr, "node", App::Client.role(), t).unwrap();
        let mut bundle = Bundle { node_id: "node".into(), role: "node".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![listener.local_addr().unwrap().to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&initial.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.wait().await;
        let old = ca.issue_client(&csr, "node", App::Client.role(), issued).unwrap();
        bundle.client_cert = hex(&old.der);
        std::fs::write(dir.path().join("bound.json"), serde_json::to_vec(&serde_json::json!({"bound_at": issued, "signed": bundle.sign(&ca).unwrap()})).unwrap()).unwrap();
        Self { dir, client, ca, listener, acceptor, old_serial: old.serial }
    }
    fn stage(&self) -> String {
        let req = self.client.renewal_request().unwrap();
        let cert = self.ca.issue_client(&req.csr, "node", App::Client.role(), now()).unwrap();
        let b = Bundle { node_id: "node".into(), role: "node".into(), nonce: req.nonce.clone(), core_addrs: vec![self.listener.local_addr().unwrap().to_string()], ca_cert: hex(self.ca.cert_der()), client_cert: hex(&cert.der) };
        self.client.store_renewal(&b.sign(&self.ca).unwrap(), &req.nonce).unwrap();
        cert.serial
    }
    fn spawn(&self) -> (oneshot::Sender<()>, tokio::task::JoinHandle<Result<(), String>>) {
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(nova_client::run::pair_then_serve_with_child(self.client.clone(), "127.0.0.1:0".parse().unwrap(), Arc::new(Mdns), async { let _ = stopped.await; }, None));
        (stop, task)
    }
    fn spawn_with_state(
        &self,
    ) -> (oneshot::Sender<()>, tokio::task::JoinHandle<Result<(), String>>) {
        let (stop, stopped) = oneshot::channel();
        let client = self.client.clone();
        let dir = self.dir.path().to_owned();
        let task = tokio::spawn(async move {
            nova_client::run::pair_then_serve_with_state_dir(
                client, "127.0.0.1:0".parse().unwrap(), Arc::new(Mdns),
                async {
                    let _ = stopped.await;
                }, None, &dir,
            ).await
        });
        (stop, task)
    }
    async fn accept(&self) -> nova_link::Session {
        let (socket, _) = tokio::time::timeout(Duration::from_secs(8), self.listener.accept()).await.unwrap().unwrap();
        self.acceptor.accept(socket).await.unwrap()
    }
}

async fn send_offer(
    session: &mut nova_link::Session,
    offer: &nova_pki::TrustOffer,
) -> nova_proto::TrustUpdateResult {
    session.send(&nova_proto::Envelope::new(
        "offer", "node", None, Message::TrustUpdate(nova_proto::TrustUpdate {
            next_ca: hex(&offer.next_ca), signature: hex(&offer.signature),
        }),
    )).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(envelope) = session.next().await.unwrap() {
                if let Message::TrustUpdateResult(result) = envelope.message {
                    assert_eq!(envelope.r#ref.as_deref(), Some("offer"));
                    return result;
                }
            }
        }
    }).await.unwrap()
}

async fn session_barrier(session: &mut nova_link::Session) {
    session.send(&nova_proto::Envelope::new(
        "fs", "node", None, Message::FsList(nova_proto::FsList { path: ".".into() }),
    )).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(envelope) = session.next().await.unwrap() {
                if envelope.r#ref.as_deref() == Some("fs") {
                    assert!(matches!(envelope.message, Message::FsResult(_)));
                    break;
                }
            }
        }
    }).await.unwrap();
}

#[cfg(unix)]
async fn successor_reconnect(unreadable: bool, startup: bool, damaged: bool) {
    use std::os::unix::fs::PermissionsExt;
    if (unreadable || startup) && rustix::process::geteuid().is_root() {
        eprintln!("skipping unreadable trust test as root");
        return;
    }
    let f = Fixture::with_age(1).await;
    let next = nova_pki::Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let key = nova_pki::PkiKey::generate().unwrap();
    let leaf = next.issue_server(&["127.0.0.1".into()], &key, now()).unwrap();
    let roots = [f.ca.cert_der(), next.cert_der()];
    let tls = nova_pki::server_config_with(&roots, vec![leaf.der.into()], &key, None).unwrap();
    let acceptor = Acceptor::with_trust(
        tls, roots.iter().map(|ca| ca.to_vec()).collect(), Config::new("core"),
        Arc::new(|_| CertStatus::Valid), Arc::new(now),
    );
    let path = f.dir.path().join("trust.json");
    let startup_serial = startup.then(|| f.stage());
    if startup {
        let identity = f.client.bound_credentials().unwrap().unwrap().key;
        nova_pair::accept_trust_offer(
            f.dir.path(), &identity, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
        ).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    let (stop, task) = f.spawn_with_state();
    let mut session = f.accept().await;
    if let Some(serial) = &startup_serial {
        assert_eq!(session.peer().unwrap().serial.as_deref(), Some(serial.as_str()));
    }
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    if startup {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    } else {
        assert!(send_offer(&mut session, &offer).await.ok);
    }
    drop(session);
    let (socket, _) = tokio::time::timeout(Duration::from_secs(8), f.listener.accept())
        .await.unwrap().unwrap();
    let mut session = acceptor.accept(socket).await.expect("successor must be trusted");
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    session_barrier(&mut session).await;
    if unreadable || damaged {
        let serial = f.stage();
        let cases = if unreadable {
            vec![Vec::new()]
        } else {
            vec![b"invalid trust".to_vec(), br#"{"version":2,"links":[]}"#.to_vec(),
                vec![b' '; 256 * 1024 + 1]]
        };
        for value in cases {
            if unreadable {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            } else {
                std::fs::write(&path, value).unwrap();
            }
            drop(session);
            let (socket, _) = tokio::time::timeout(Duration::from_secs(8), f.listener.accept())
                .await.unwrap().unwrap();
            let result = acceptor.accept(socket).await;
            if unreadable {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            session = result.expect("previous successor trust must survive damaged trust");
            assert_eq!(session.peer().unwrap().serial.as_deref(), Some(serial.as_str()));
            session.serve_hello(&HelloPolicy::default()).await.unwrap();
            session_barrier(&mut session).await;
            assert!(!f.dir.path().join("renewal.json").exists());
        }
    }
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn node_recovers_successor_after_clock_corrections_with_unreadable_trust() {
    use std::sync::atomic::{AtomicI64, Ordering};
    let f = Fixture::with_age(0).await;
    let next = nova_pki::Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let identity = f.client.bound_credentials().unwrap().unwrap().key;
    nova_pair::accept_trust_offer(
        f.dir.path(), &identity, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
    ).unwrap();
    let before = nova_pki::cert_validity(next.cert_der()).unwrap().0 - 1;
    let clock = Arc::new(AtomicI64::new(before));
    let test_clock = clock.clone();
    let node = PairingClient::open_with_trust_clock(
        f.dir.path(), App::Client,
        ClientInfo { name: "node".into(), os: "test".into(), user: "test".into() },
        Arc::new(move || test_clock.load(Ordering::SeqCst)),
    ).unwrap();
    let credentials = node.bound_credentials().unwrap().unwrap();
    assert_eq!(credentials.ca_certs.len(), 1);
    assert_eq!(credentials.ca_certs_all.len(), 2);
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(nova_client::run::pair_then_serve_with_child(
        node, "127.0.0.1:0".parse().unwrap(), Arc::new(Mdns),
        async { let _ = stopped.await; }, None,
    ));
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    session_barrier(&mut session).await;
    let path = f.dir.path().join("trust.json");
    std::fs::rename(&path, f.dir.path().join("saved-trust")).unwrap();
    std::fs::create_dir(&path).unwrap();
    clock.store(now(), Ordering::SeqCst);
    drop(session);
    let key = nova_pki::PkiKey::generate().unwrap();
    let leaf = next.issue_server(&["127.0.0.1".into()], &key, now()).unwrap();
    let roots = [f.ca.cert_der(), next.cert_der()];
    let tls = nova_pki::server_config_with(&roots, vec![leaf.der.into()], &key, None).unwrap();
    let acceptor = Acceptor::with_trust(
        tls, roots.iter().map(|ca| ca.to_vec()).collect(), Config::new("core"),
        Arc::new(|_| CertStatus::Valid), Arc::new(now),
    );
    let (socket, _) = tokio::time::timeout(Duration::from_secs(8), f.listener.accept())
        .await.unwrap().unwrap();
    let mut session = acceptor.accept(socket).await.expect("clock correction restores successor");
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    session_barrier(&mut session).await;
    clock.store(before, Ordering::SeqCst);
    drop(session);
    let (socket, _) = tokio::time::timeout(Duration::from_secs(8), f.listener.accept())
        .await.unwrap().unwrap();
    clock.store(now(), Ordering::SeqCst);
    assert!(acceptor.accept(socket).await.is_err(), "in-flight dial used the earlier clock");
    let (socket, _) = tokio::time::timeout(Duration::from_secs(8), f.listener.accept())
        .await.unwrap().unwrap();
    let mut session = acceptor.accept(socket).await.expect("retry restores successor");
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    session_barrier(&mut session).await;
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn node_rebuilds_after_reduced_trust_clears_failed_dialers() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let f = Fixture::with_age(1).await;
    let next = nova_pki::Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let identity = f.client.bound_credentials().unwrap().unwrap().key;
    nova_pair::accept_trust_offer(
        f.dir.path(), &identity, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
    ).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let test_calls = calls.clone();
    let node = PairingClient::open_with_trust_clock(
        f.dir.path(), App::Client,
        ClientInfo { name: "node".into(), os: "test".into(), user: "test".into() },
        Arc::new(move || { test_calls.fetch_add(1, Ordering::SeqCst); now() }),
    ).unwrap();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(nova_client::run::pair_then_serve_with_child(
        node, "127.0.0.1:0".parse().unwrap(), Arc::new(Mdns),
        async { let _ = stopped.await; }, None,
    ));
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    session_barrier(&mut session).await;
    let req = f.client.renewal_request().unwrap();
    let cert = f.ca.issue_client(&req.csr, "node", App::Client.role(), now()).unwrap();
    let bad = Bundle {
        node_id: "node".into(), role: "node".into(), nonce: req.nonce.clone(),
        core_addrs: vec!["invalid".into()], ca_cert: hex(f.ca.cert_der()),
        client_cert: hex(&cert.der),
    };
    f.client.store_renewal(&bad.sign(&f.ca).unwrap(), &req.nonce).unwrap();
    std::fs::remove_file(f.dir.path().join("trust.json")).unwrap();
    let before = calls.load(Ordering::SeqCst);
    drop(session);
    tokio::time::timeout(Duration::from_secs(8), async {
        while calls.load(Ordering::SeqCst) < before + 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("failed rebuild must clear stale dialers and retry");
    assert!(tokio::time::timeout(Duration::from_millis(250), f.listener.accept()).await.is_err(),
        "stale dialers must not connect before valid credentials are staged");
    let serial = f.stage();
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(serial.as_str()));
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    session_barrier(&mut session).await;
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn node_answers_while_trust_lock_is_held() {
    use std::io::{BufRead, Write};
    use std::process::{Command, Stdio};
    const CHILD: &str = "NOVA_TEST_TRUST_LOCK_HOLDER";
    if let Some(dir) = std::env::var_os(CHILD) {
        let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
            .open(std::path::PathBuf::from(dir).join("state.lock")).unwrap();
        file.try_lock().unwrap();
        println!("locked");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        return;
    }
    let f = Fixture::with_age(0).await;
    let state = tempfile::tempdir().unwrap();
    let path = state.path().to_owned();
    let client = f.client.clone();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        nova_client::run::pair_then_serve_with_state_dir(
            client, "127.0.0.1:0".parse().unwrap(), Arc::new(Mdns),
            async { let _ = stopped.await; }, None, &path,
        ).await
    });
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    session_barrier(&mut session).await;
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "node_answers_while_trust_lock_is_held", "--nocapture"])
        .env(CHILD, state.path()).stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    while !lines.next().unwrap().unwrap().contains("locked") {}
    let next = nova_pki::Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    session.send(&nova_proto::Envelope::new(
        "offer", "node", None, Message::TrustUpdate(nova_proto::TrustUpdate {
            next_ca: hex(&offer.next_ca), signature: hex(&offer.signature),
        }),
    )).await.unwrap();
    let responsive = tokio::time::timeout(Duration::from_millis(500),
        session_barrier(&mut session)).await;
    assert!(child.wait().unwrap().success());
    assert!(responsive.is_ok(), "node must answer while trust lock is held");
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(envelope) = session.next().await.unwrap() {
                if let Message::TrustUpdateResult(result) = envelope.message { break result; }
            }
        }
    }).await.unwrap();
    assert!(result.ok, "trust offer must succeed after the lock is released");
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn running_node_discards_removed_authority() {
    let f = Fixture::with_age(0).await;
    let next = nova_pki::Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let key = nova_pki::PkiKey::generate().unwrap();
    let leaf = next.issue_server(&["127.0.0.1".into()], &key, now()).unwrap();
    let roots = [f.ca.cert_der(), next.cert_der()];
    let tls = nova_pki::server_config_with(&roots, vec![leaf.der.into()], &key, None).unwrap();
    let acceptor = Acceptor::with_trust(
        tls, roots.iter().map(|ca| ca.to_vec()).collect(), Config::new("core"),
        Arc::new(|_| CertStatus::Valid), Arc::new(now),
    );
    let (stop, task) = f.spawn_with_state();
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    assert!(send_offer(&mut session, &offer).await.ok);
    drop(session);
    let (socket, _) = tokio::time::timeout(Duration::from_secs(8), f.listener.accept())
        .await.unwrap().unwrap();
    let mut session = acceptor.accept(socket).await.unwrap();
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    session_barrier(&mut session).await;
    std::fs::remove_file(f.dir.path().join("trust.json")).unwrap();
    drop(session);
    let (socket, _) = tokio::time::timeout(Duration::from_secs(8), f.listener.accept())
        .await.unwrap().unwrap();
    assert!(acceptor.accept(socket).await.is_err());
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    session_barrier(&mut session).await;
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn running_node_reconnects_to_successor() {
    successor_reconnect(false, false, false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn running_node_keeps_successor_on_trust_read_error() {
    successor_reconnect(true, false, false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn node_retries_unreadable_trust_after_startup() {
    successor_reconnect(false, true, false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn running_node_keeps_successor_on_damaged_trust() {
    successor_reconnect(false, false, true).await;
}

#[tokio::test]
async fn damaged_offer_is_refused_and_the_session_goes_on() {
    let f = Fixture::new().await;
    let next = nova_pki::Ca::generate_next(now(), &f.ca).unwrap();
    let mut offer = f.ca.sign_offer(next.cert_der()).unwrap();
    offer.signature[0] ^= 1;
    let (stop, task) = f.spawn_with_state();
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    let result = send_offer(&mut session, &offer).await;
    assert!(!result.ok);
    assert_eq!(result.reason, Some(nova_proto::TrustRefusal::Invalid));
    assert_eq!(result.fingerprint, nova_pki::sha384_hex(next.cert_der()));
    session_barrier(&mut session).await;
    assert!(!f.dir.path().join("trust.json").exists());
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn read_only_state_answers_storage() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        eprintln!("skipping read-only state test as root");
        return;
    }
    let f = Fixture::new().await;
    let next = nova_pki::Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let (stop, task) = f.spawn_with_state();
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    std::fs::set_permissions(f.dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let result = send_offer(&mut session, &offer).await;
    assert!(!result.ok);
    assert_eq!(result.reason, Some(nova_proto::TrustRefusal::Storage));
    session_barrier(&mut session).await;
    assert!(!f.dir.path().join("trust.json").exists());
    std::fs::set_permissions(f.dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let result = send_offer(&mut session, &offer).await;
    assert!(result.ok);
    assert_eq!(result.reason, None);
    assert!(f.dir.path().join("trust.json").exists());
    session_barrier(&mut session).await;
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn due_certificate_sends_request_after_connection() {
    let f = Fixture::new().await;
    let (stop, task) = f.spawn();
    let before = std::fs::read(f.dir.path().join("bound.json")).unwrap();
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(f.old_serial.as_str()));
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    let request = tokio::time::timeout(Duration::from_secs(3), async {
        loop { if let Event::Message(e) = session.next().await.unwrap() { if matches!(e.message, Message::CertRenew(_)) { break e; } } }
    }).await.expect("due certificate must send a renewal request");
    let Message::CertRenew(payload) = request.message else { unreachable!() };
    let csr = (0..payload.csr.len()).step_by(2).map(|i| u8::from_str_radix(&payload.csr[i..i+2], 16).unwrap()).collect::<Vec<_>>();
    let cert = f.ca.issue_client(&csr, "node", App::Client.role(), now()).unwrap();
    let bundle = Bundle { node_id: "node".into(), role: "node".into(), nonce: payload.nonce, core_addrs: vec![f.listener.local_addr().unwrap().to_string()], ca_cert: hex(f.ca.cert_der()), client_cert: hex(&cert.der) }.sign(&f.ca).unwrap();
    session.send(&nova_proto::Envelope::new("reply", "core", Some(request.id), Message::CertRenewResult(nova_proto::CertRenewResult { bundle: Some(serde_json::to_string(&bundle).unwrap()), reason: None }))).await.unwrap();
    session.send(&nova_proto::Envelope::new("fs", "node", None, Message::FsList(nova_proto::FsList { path: ".".into() }))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async { loop { if let Event::Message(e) = session.next().await.unwrap() { if e.r#ref.as_deref() == Some("fs") { assert!(matches!(e.message, Message::FsResult(_))); break; } } } }).await.unwrap();
    assert!(f.dir.path().join("renewal.json").exists());
    assert_eq!(std::fs::read(f.dir.path().join("bound.json")).unwrap(), before);
    drop(session);
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(cert.serial.as_str()));
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async { loop { if std::fs::read(f.dir.path().join("bound.json")).unwrap() != before { break; } tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    assert!(!f.dir.path().join("renewal.json").exists());
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn refused_pending_certificate_falls_back() {
    let f = Fixture::new().await;
    let pending = f.stage();
    let old = f.old_serial.clone();
    let t = now();
    let key = nova_pki::PkiKey::generate().unwrap();
    let server = f.ca.issue_server(&["127.0.0.1".into()], &key, t).unwrap();
    let tls = nova_pki::server_config(f.ca.cert_der(), vec![server.der.into()], &key).unwrap();
    let reject = Acceptor::new(tls, f.ca.cert_der().to_vec(), Config::new("core"), Arc::new(move |id| if id.serial == pending { CertStatus::Revoked } else { CertStatus::Valid }));
    let (stop, task) = f.spawn();
    let (socket, _) = tokio::time::timeout(Duration::from_secs(5), f.listener.accept()).await.unwrap().unwrap();
    assert!(reject.accept(socket).await.is_err(), "pending cert must be tried first");
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(old.as_str()));
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    assert!(f.dir.path().join("renewal.json").exists());
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn not_enrolled_pending_survives_old_expiry_and_is_promoted() {
    let f = Fixture::with_issued(now() - 30 * 86400 + 8).await;
    let pending = f.stage();
    let before = std::fs::read(f.dir.path().join("renewal.json")).unwrap();
    let key = nova_pki::PkiKey::generate().unwrap();
    let server = f.ca.issue_server(&["127.0.0.1".into()], &key, now()).unwrap();
    let tls = nova_pki::server_config(f.ca.cert_der(), vec![server.der.into()], &key).unwrap();
    let rejected = pending.clone();
    let reject = Acceptor::new(tls, f.ca.cert_der().to_vec(), Config::new("core"), Arc::new(move |id| if id.serial == rejected { CertStatus::Unknown } else { CertStatus::Valid }));
    let (stop, task) = f.spawn();
    let (socket, _) = tokio::time::timeout(Duration::from_secs(5), f.listener.accept()).await.unwrap().unwrap();
    assert!(reject.accept(socket).await.is_err());
    let mut old = f.accept().await;
    assert_eq!(old.peer().unwrap().serial.as_deref(), Some(f.old_serial.as_str()));
    old.serve_hello(&HelloPolicy::default()).await.unwrap();
    assert_eq!(std::fs::read(f.dir.path().join("renewal.json")).unwrap(), before);
    tokio::time::sleep(Duration::from_secs(9)).await;
    drop(old);
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(pending.as_str()));
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.dir.path().join("renewal.json").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("accepted pending certificate must be promoted");
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn fresh_certificate_does_not_request_renewal() {
    let f = Fixture::with_age(0).await;
    let (stop, task) = f.spawn();
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    let no_request = tokio::time::timeout(Duration::from_millis(800), async {
        loop { if let Event::Message(e) = session.next().await.unwrap() { assert!(!matches!(e.message, Message::CertRenew(_))); } }
    }).await;
    assert!(no_request.is_err());
    assert!(!f.dir.path().join("renewal.json").exists());
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn refusal_without_pending_is_final() {
    let f = Fixture::new().await;
    let key = nova_pki::PkiKey::generate().unwrap();
    let server = f.ca.issue_server(&["127.0.0.1".into()], &key, now()).unwrap();
    let tls = nova_pki::server_config(f.ca.cert_der(), vec![server.der.into()], &key).unwrap();
    let reject = Acceptor::new(tls, f.ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Revoked));
    let (_stop, task) = f.spawn();
    let (socket, _) = tokio::time::timeout(Duration::from_secs(5), f.listener.accept()).await.unwrap().unwrap();
    assert!(reject.accept(socket).await.is_err());
    let error = tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap().unwrap_err();
    assert!(error.contains("core refused client certificate"));
}

#[tokio::test]
async fn pending_certificate_is_used_after_reopening_pairing_client() {
    let f = Fixture::new().await;
    let serial = f.stage();
    let reopened = PairingClient::open(f.dir.path(), App::Client, ClientInfo { name: "node".into(), os: "test".into(), user: "test".into() }).unwrap();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(nova_client::run::pair_then_serve_with_child(reopened, "127.0.0.1:0".parse().unwrap(), Arc::new(Mdns), async { let _ = stopped.await; }, None));
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(serial.as_str()));
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn refusals_delay_requests_across_reconnections() {
    for use_error in [false, true] {
        let f = Fixture::new().await;
        let (stop, task) = f.spawn();
        let mut session = f.accept().await;
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        let request = tokio::time::timeout(Duration::from_secs(5), async {
            loop { if let Event::Message(e) = session.next().await.unwrap() { if matches!(e.message, Message::CertRenew(_)) { break e; } } }
        }).await.unwrap();
        let reply = if use_error {
            Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Busy, message: "busy".into(), r#ref: Some(request.id.clone()) })
        } else {
            Message::CertRenewResult(nova_proto::CertRenewResult { bundle: None, reason: Some(nova_proto::CertRenewReason::RateLimited) })
        };
        session.send(&nova_proto::Envelope::new("reply", "core", Some(request.id), reply)).await.unwrap();
        session.send(&nova_proto::Envelope::new("fs", "node", None, Message::FsList(nova_proto::FsList { path: ".".into() }))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async { loop { if let Event::Message(e) = session.next().await.unwrap() { if e.r#ref.as_deref() == Some("fs") { break; } } } }).await.unwrap();
        drop(session);
        for _ in 0..2 {
            let mut session = f.accept().await;
            session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(500), async {
                loop { if let Event::Message(e) = session.next().await.unwrap() { assert!(!matches!(e.message, Message::CertRenew(_))); } }
            }).await.is_err());
        }
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn network_failure_keeps_pending_certificate() {
    let f = Fixture::new().await;
    let serial = f.stage();
    let (stop, task) = f.spawn();
    let (socket, _) = tokio::time::timeout(Duration::from_secs(5), f.listener.accept()).await.unwrap().unwrap();
    drop(socket);
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(serial.as_str()));
    assert!(f.dir.path().join("renewal.json").exists());
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}
