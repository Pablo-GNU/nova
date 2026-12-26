use nova_link::{Acceptor, CertStatus, Config, Event, HelloPolicy};
use nova_pair::{Announcement, Announcer, App, Bundle, ClientInfo, PairingClient, hex};
use nova_proto::Message;
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::net::TcpListener;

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
    async fn with_age(days: i64) -> Self {
        let t = now();
        let dir = tempfile::tempdir().unwrap();
        let client = PairingClient::open(dir.path(), App::Control, ClientInfo { name: "control".into(), os: "test".into(), user: "test".into() }).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ca = nova_pki::Ca::generate(t - 12 * 86400).unwrap();
        let key = nova_pki::PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &key, t).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let pairing = client.start(Arc::new(Mdns), "127.0.0.1:0".parse().unwrap()).await.unwrap();
        let mut contact = nova_pair::connect(&pairing.endpoint.to_string(), None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let initial = ca.issue_client(&csr, "control", App::Control.role(), t).unwrap();
        let mut bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![listener.local_addr().unwrap().to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&initial.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.wait().await;
        let issued = t - days * 86400;
        let old = ca.issue_client(&csr, "control", App::Control.role(), issued).unwrap();
        bundle.client_cert = hex(&old.der);
        std::fs::write(dir.path().join("bound.json"), serde_json::to_vec(&serde_json::json!({"bound_at": issued, "signed": bundle.sign(&ca).unwrap()})).unwrap()).unwrap();
        Self { dir, client, ca, listener, acceptor, old_serial: old.serial }
    }
    fn stage(&self) -> String {
        let req = self.client.renewal_request().unwrap();
        let cert = self.ca.issue_client(&req.csr, "control", App::Control.role(), now()).unwrap();
        let b = Bundle { node_id: "control".into(), role: "control".into(), nonce: req.nonce.clone(), core_addrs: vec![self.listener.local_addr().unwrap().to_string()], ca_cert: hex(self.ca.cert_der()), client_cert: hex(&cert.der) };
        self.client.store_renewal(&b.sign(&self.ca).unwrap(), &req.nonce).unwrap();
        cert.serial
    }
    async fn accept(&self) -> nova_link::Session {
        let (socket, _) = tokio::time::timeout(Duration::from_secs(8), self.listener.accept()).await.unwrap().unwrap();
        self.acceptor.accept(socket).await.unwrap()
    }
}

async fn trust_update(
    session: &mut nova_link::Session,
    offer: &nova_pki::TrustOffer,
) -> nova_proto::TrustUpdateResult {
    session.send(&nova_proto::Envelope::new(
        "offer", "control", None, Message::TrustUpdate(nova_proto::TrustUpdate {
            next_ca: hex(&offer.next_ca), signature: hex(&offer.signature),
        }),
    )).await.unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Event::Message(envelope) = session.next().await.unwrap() {
                if let Message::TrustUpdateResult(result) = envelope.message {
                    assert_eq!(envelope.r#ref.as_deref(), Some("offer"));
                    break result;
                }
            }
        }
    }).await.unwrap()
}

async fn settings_barrier(
    client: Arc<nova_control_core::ControlClient>,
    session: &mut nova_link::Session,
) {
    let mut state = client.connection_state();
    tokio::time::timeout(Duration::from_secs(8), async {
        while *state.borrow_and_update() != nova_control_core::ConnState::Connected {
            state.changed().await.unwrap();
        }
    }).await.unwrap();
    let task = tokio::spawn(async move { client.settings_get().await });
    let request = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Event::Message(envelope) = session.next().await.unwrap() {
                if matches!(envelope.message, Message::ControlSettingsGet(_)) {
                    break envelope;
                }
            }
        }
    }).await.unwrap();
    session.send(&nova_proto::Envelope::new(
        "settings", "core", Some(request.id),
        Message::ControlSettingsResult(nova_proto::ControlSettingsResult {
            persona: "neutral".into(),
        }),
    )).await.unwrap();
    assert_eq!(task.await.unwrap().unwrap(), "neutral");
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
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0)).unwrap();
    }
    let client = Arc::new(nova_control_core::ControlClient::connect(f.dir.path()).await.unwrap());
    let mut session = f.accept().await;
    if let Some(serial) = &startup_serial {
        assert_eq!(session.peer().unwrap().serial.as_deref(), Some(serial.as_str()));
    }
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    if startup {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    } else {
        assert!(trust_update(&mut session, &offer).await.ok);
    }
    drop(session);
    let (socket, _) = tokio::time::timeout(Duration::from_secs(8), f.listener.accept())
        .await.unwrap().unwrap();
    let mut session = acceptor.accept(socket).await.expect("successor must be trusted");
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    settings_barrier(client.clone(), &mut session).await;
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
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0)).unwrap();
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
            settings_barrier(client.clone(), &mut session).await;
            assert!(!f.dir.path().join("renewal.json").exists());
        }
    }
}

#[tokio::test]
async fn control_recovers_successor_after_clock_corrections_with_unreadable_trust() {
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
    let client = Arc::new(nova_control_core::ControlClient::connect_with_trust_clock(
        f.dir.path(), Arc::new(move || test_clock.load(Ordering::SeqCst)),
    ).await.unwrap());
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    settings_barrier(client.clone(), &mut session).await;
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
    settings_barrier(client.clone(), &mut session).await;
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
    settings_barrier(client.clone(), &mut session).await;
}

#[tokio::test]
async fn control_rebuilds_after_reduced_trust_clears_failed_dialers() {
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
    let client = Arc::new(nova_control_core::ControlClient::connect_with_trust_clock(
        f.dir.path(), Arc::new(move || { test_calls.fetch_add(1, Ordering::SeqCst); now() }),
    ).await.unwrap());
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    settings_barrier(client.clone(), &mut session).await;
    let req = f.client.renewal_request().unwrap();
    let cert = f.ca.issue_client(&req.csr, "control", App::Control.role(), now()).unwrap();
    let bad = Bundle {
        node_id: "control".into(), role: "control".into(), nonce: req.nonce.clone(),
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
    settings_barrier(client.clone(), &mut session).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn control_answers_while_trust_lock_is_held() {
    use std::io::{BufRead, Write};
    use std::process::{Command, Stdio};
    const CHILD: &str = "NOVA_TEST_CONTROL_TRUST_LOCK";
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
    let client = Arc::new(nova_control_core::ControlClient::connect(f.dir.path()).await.unwrap());
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    settings_barrier(client.clone(), &mut session).await;
    let other = tempfile::tempdir().unwrap();
    struct Restore(std::path::PathBuf, std::path::PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::rename(&self.1, &self.0);
        }
    }
    let original = f.dir.path().with_extension("original");
    std::fs::rename(f.dir.path(), &original).unwrap();
    let _restore = Restore(f.dir.path().to_owned(), original);
    std::os::unix::fs::symlink(other.path(), f.dir.path()).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "control_answers_while_trust_lock_is_held", "--nocapture"])
        .env(CHILD, other.path()).stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    while !lines.next().unwrap().unwrap().contains("locked") {}
    let next = nova_pki::Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    session.send(&nova_proto::Envelope::new(
        "offer", "control", None, Message::TrustUpdate(nova_proto::TrustUpdate {
            next_ca: hex(&offer.next_ca), signature: hex(&offer.signature),
        }),
    )).await.unwrap();
    let responsive = tokio::time::timeout(Duration::from_millis(500),
        settings_barrier(client.clone(), &mut session)).await;
    assert!(child.wait().unwrap().success());
    assert!(responsive.is_ok(), "control must answer while trust lock is held");
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Message(envelope) = session.next().await.unwrap() {
                if let Message::TrustUpdateResult(result) = envelope.message { break result; }
            }
        }
    }).await.unwrap();
    assert!(result.ok, "trust offer must succeed after the lock is released");
}

#[cfg(unix)]
#[tokio::test]
async fn running_control_reconnects_to_successor() {
    successor_reconnect(false, false, false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn running_control_keeps_successor_on_trust_read_error() {
    successor_reconnect(true, false, false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn control_retries_unreadable_trust_after_startup() {
    successor_reconnect(false, true, false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn running_control_keeps_successor_on_damaged_trust() {
    successor_reconnect(false, false, true).await;
}

#[tokio::test]
async fn damaged_control_offer_keeps_session_alive() {
    let f = Fixture::with_age(0).await;
    let next = nova_pki::Ca::generate_next(now(), &f.ca).unwrap();
    let mut offer = f.ca.sign_offer(next.cert_der()).unwrap();
    offer.signature[0] ^= 1;
    let client = Arc::new(nova_control_core::ControlClient::connect(f.dir.path()).await.unwrap());
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    let result = trust_update(&mut session, &offer).await;
    assert!(!result.ok);
    assert_eq!(result.reason, Some(nova_proto::TrustRefusal::Invalid));
    assert!(!f.dir.path().join("trust.json").exists());
    settings_barrier(client, &mut session).await;
}

#[tokio::test]
async fn due_certificate_sends_request_after_connection() {
    let f = Fixture::new().await;
    let client = Arc::new(nova_control_core::ControlClient::connect(f.dir.path()).await.unwrap());
    let before = std::fs::read(f.dir.path().join("bound.json")).unwrap();
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(f.old_serial.as_str()));
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    let request = tokio::time::timeout(Duration::from_secs(3), async {
        loop { if let Event::Message(e) = session.next().await.unwrap() { if matches!(e.message, Message::CertRenew(_)) { break e; } } }
    }).await.expect("due certificate must send a renewal request");
    let Message::CertRenew(payload) = request.message else { unreachable!() };
    let csr = (0..payload.csr.len()).step_by(2).map(|i| u8::from_str_radix(&payload.csr[i..i+2], 16).unwrap()).collect::<Vec<_>>();
    let cert = f.ca.issue_client(&csr, "control", App::Control.role(), now()).unwrap();
    let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: payload.nonce, core_addrs: vec![f.listener.local_addr().unwrap().to_string()], ca_cert: hex(f.ca.cert_der()), client_cert: hex(&cert.der) }.sign(&f.ca).unwrap();
    session.send(&nova_proto::Envelope::new("renew-reply", "core", Some(request.id), Message::CertRenewResult(nova_proto::CertRenewResult { bundle: Some(serde_json::to_string(&bundle).unwrap()), reason: None }))).await.unwrap();
    let task_client = client.clone();
    let task = tokio::spawn(async move { task_client.settings_get().await });
    let ordinary = tokio::time::timeout(Duration::from_secs(5), async {
        loop { if let Event::Message(e) = session.next().await.unwrap() { if matches!(e.message, Message::ControlSettingsGet(_)) { break e; } } }
    }).await.unwrap();
    session.send(&nova_proto::Envelope::new("settings-reply", "core", Some(ordinary.id), Message::ControlSettingsResult(nova_proto::ControlSettingsResult { persona: "neutral".into() }))).await.unwrap();
    assert_eq!(task.await.unwrap().unwrap(), "neutral");
    assert!(f.dir.path().join("renewal.json").exists());
    assert_eq!(std::fs::read(f.dir.path().join("bound.json")).unwrap(), before);
    drop(session);
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(cert.serial.as_str()));
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.dir.path().join("renewal.json").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    assert_ne!(std::fs::read(f.dir.path().join("bound.json")).unwrap(), before);
}

#[test]
fn renewal_error_is_not_logged_as_unmatched() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "renewal_refusals_do_not_retry_or_disturb_ordinary_requests", "--nocapture"])
        .output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "fixture failed: {stderr}");
    assert!(!stderr.contains("unmatched core error:"), "renewal error was not consumed: {stderr}");
    assert!(stderr.contains("renewal failed: Unavailable"), "missing renewal outcome: {stderr}");
}

#[tokio::test]
async fn renewal_refusals_do_not_retry_or_disturb_ordinary_requests() {
    for use_error in [false, true] {
        let f = Fixture::new().await;
        let client = Arc::new(nova_control_core::ControlClient::connect(f.dir.path()).await.unwrap());
        let mut session = f.accept().await;
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        let request = tokio::time::timeout(Duration::from_secs(5), async {
            loop { if let Event::Message(e) = session.next().await.unwrap() { if matches!(e.message, Message::CertRenew(_)) { break e; } } }
        }).await.unwrap();
        let task_client = client.clone();
        let task = tokio::spawn(async move { task_client.settings_get().await });
        let ordinary = tokio::time::timeout(Duration::from_secs(5), async {
            loop { if let Event::Message(e) = session.next().await.unwrap() { if matches!(e.message, Message::ControlSettingsGet(_)) { break e; } } }
        }).await.unwrap();
        let reply = if use_error {
            Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Busy, message: "busy".into(), r#ref: Some(request.id.clone()) })
        } else {
            Message::CertRenewResult(nova_proto::CertRenewResult { bundle: None, reason: Some(nova_proto::CertRenewReason::RateLimited) })
        };
        session.send(&nova_proto::Envelope::new("renew-error", "core", Some(request.id), reply)).await.unwrap();
        session.send(&nova_proto::Envelope::new("settings-reply", "core", Some(ordinary.id), Message::ControlSettingsResult(nova_proto::ControlSettingsResult { persona: "neutral".into() }))).await.unwrap();
        assert_eq!(task.await.unwrap().unwrap(), "neutral");
        drop(session);
        for _ in 0..2 {
            let mut session = f.accept().await;
            session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(500), async {
                loop { if let Event::Message(e) = session.next().await.unwrap() { assert!(!matches!(e.message, Message::CertRenew(_))); } }
            }).await.is_err());
        }
    }
}

#[tokio::test]
async fn staged_certificate_is_dialed_first() {
    let f = Fixture::new().await;
    let serial = f.stage();
    let _client = nova_control_core::ControlClient::connect(f.dir.path()).await.unwrap();
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(serial.as_str()));
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.dir.path().join("renewal.json").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("accepted pending certificate must be promoted");
}

#[tokio::test]
async fn fresh_certificate_sends_no_request() {
    let f = Fixture::with_age(0).await;
    let _client = nova_control_core::ControlClient::connect(f.dir.path()).await.unwrap();
    let mut session = f.accept().await;
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(800), async {
        loop { if let Event::Message(e) = session.next().await.unwrap() { assert!(!matches!(e.message, Message::CertRenew(_))); } }
    }).await.is_err());
}

#[tokio::test]
async fn network_failure_keeps_staged_certificate() {
    let f = Fixture::new().await;
    let serial = f.stage();
    let _client = nova_control_core::ControlClient::connect(f.dir.path()).await.unwrap();
    let (socket, _) = tokio::time::timeout(Duration::from_secs(8), f.listener.accept()).await.unwrap().unwrap();
    drop(socket);
    let mut session = f.accept().await;
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(serial.as_str()));
    assert!(f.dir.path().join("renewal.json").exists());
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
}

#[tokio::test]
async fn refused_staged_certificate_falls_back() {
    let f = Fixture::new().await;
    let pending = f.stage();
    let key = nova_pki::PkiKey::generate().unwrap();
    let server = f.ca.issue_server(&["127.0.0.1".into()], &key, now()).unwrap();
    let tls = nova_pki::server_config(f.ca.cert_der(), vec![server.der.into()], &key).unwrap();
    let reject = Acceptor::new(tls, f.ca.cert_der().to_vec(), Config::new("core"), Arc::new(move |id| if id.serial == pending { CertStatus::Revoked } else { CertStatus::Valid }));
    let _client = nova_control_core::ControlClient::connect(f.dir.path()).await.unwrap();
    let (socket, _) = tokio::time::timeout(Duration::from_secs(5), f.listener.accept()).await.unwrap().unwrap();
    assert!(reject.accept(socket).await.is_err());
    let mut session = tokio::time::timeout(Duration::from_millis(900), f.accept()).await.expect("fallback must not back off");
    assert_eq!(session.peer().unwrap().serial.as_deref(), Some(f.old_serial.as_str()));
    session.serve_hello(&HelloPolicy::default()).await.unwrap();
    assert!(f.dir.path().join("renewal.json").exists());
}
