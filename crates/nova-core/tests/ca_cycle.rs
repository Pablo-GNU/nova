//! Real TLS for a simulated node and control. ESP32 is not simulated here: its host tests
//! include `firmware/esp32/host/test_trust_offer.c`, `test_trust_store.c`, `test_renewal.c`
//! and `test_renewer.c`. The Windows and iPhone apps use `nova-control-core`, which uses
//! `nova-pair` for trust and renewal.
#![cfg(unix)]

use nova_core::daemon::{init, serve::{self, Config}};
use nova_link::{Dialer, Event};
use nova_pair::{App, ClientInfo, PairingClient};
use nova_proto::{Envelope, Hello, Message};
use std::{path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicI64, AtomicU64, Ordering}},
    time::Duration};
use tokio_rustls::rustls::time_provider::TimeProvider;

#[derive(Clone, Debug)]
struct Clock {
    wall: Arc<AtomicI64>,
    monotonic: Arc<AtomicU64>,
}
impl Clock {
    fn new(now: i64) -> Self {
        Self { wall: Arc::new(AtomicI64::new(now)), monotonic: Arc::new(AtomicU64::new(0)) }
    }
    fn now(&self) -> i64 { self.wall.load(Ordering::SeqCst) }
    fn advance(&self, seconds: i64) {
        self.wall.fetch_add(seconds, Ordering::SeqCst);
        self.monotonic.fetch_add(seconds as u64, Ordering::SeqCst);
    }
    fn source(&self) -> Arc<dyn Fn() -> (i64, Duration) + Send + Sync> {
        let clock = self.clone();
        Arc::new(move || (clock.now(), Duration::from_secs(clock.monotonic.load(Ordering::SeqCst))))
    }
}
impl TimeProvider for Clock {
    fn current_time(&self) -> Option<rustls_pki_types::UnixTime> {
        Some(rustls_pki_types::UnixTime::since_unix_epoch(Duration::from_secs(
            self.now().try_into().ok()?,
        )))
    }
}

struct Noop;
impl nova_pair::Announcer for Noop {
    fn announce(&self, _: &nova_pair::Announcement) -> std::io::Result<()> { Ok(()) }
    fn withdraw(&self) {}
}

async fn operator(dir: &Path, request: serde_json::Value) -> serde_json::Value {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut socket = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
    socket.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    let mut response = String::new();
    BufReader::new(socket).read_line(&mut response).await.unwrap();
    serde_json::from_str(&response).unwrap()
}

struct Device {
    dir: PathBuf,
    client: PairingClient,
    renewer: nova_pair::renewal::Renewer,
}
impl Device {
    async fn pair(core: &Path, dir: PathBuf, name: &str, app: App, clock: &Clock) -> Self {
        let c = clock.clone();
        let client = PairingClient::open_with_trust_clock(&dir, app, ClientInfo {
            name: name.into(), os: "linux".into(), user: "user".into(),
        }, Arc::new(move || c.now())).unwrap();
        let listener = client.start(Arc::new(Noop), "127.0.0.1:0".parse().unwrap())
            .await.unwrap();
        let response = operator(core, serde_json::json!({
            "id": 1, "op": "node.add", "address": listener.endpoint.to_string(),
        })).await;
        assert_eq!(response["ok"], true, "{response}");
        let response = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let response = operator(core, serde_json::json!({
                    "id": 2, "op": "node.approve", "node_id": name,
                    "fingerprint": client.fingerprint(),
                })).await;
                if response["error"]["code"] != "busy" { break response; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        assert_eq!(response["ok"], true, "{response}");
        listener.wait().await;
        let credentials = client.bound_credentials().unwrap().unwrap();
        let renewer = nova_pair::renewal::Renewer::new(client.clone(), &credentials);
        Self { dir, client, renewer }
    }

    async fn visit(&mut self, address: std::net::SocketAddr, clock: &Clock, expect_offer: bool) {
        let selected = self.renewer.dial().unwrap().unwrap();
        let credentials = &selected.credentials;
        let roots: Vec<&[u8]> = credentials.ca_certs.iter().map(Vec::as_slice).collect();
        let chain = credentials.client_cert_chain.iter().cloned().map(Into::into).collect();
        let tls = nova_pki::client_config_with(&roots, chain, &credentials.key,
            Some(Arc::new(clock.clone()))).unwrap();
        let control = credentials.role == "control";
        let hello = Hello {
            node_id: credentials.node_id.clone(), client_version: "test".into(),
            protocol_version: 1, protocol_minor: 17, os: "linux".into(), child_nodes: vec![],
            app: control.then(|| "control".into()),
            capabilities: control.then(|| nova_proto::Capabilities {
                audio_out: Some(Default::default()), ..Default::default()
            }),
        };
        let dialer = Dialer::new(address.to_string(), "127.0.0.1", Arc::new(tls),
            nova_link::Config::new(&credentials.node_id));
        let (mut session, _) = dialer.connect(&hello, Some(1)).await.unwrap();
        self.renewer.accepted(selected.pending.as_ref()).unwrap();
        let renewal = self.renewer.poll(17, clock.now()).unwrap();
        let due = renewal.is_some();
        let request = match renewal {
            Some(request) => {
                self.renewer.sent("probe", clock.now());
                Message::CertRenew(nova_proto::CertRenew {
                    csr: request.csr, nonce: request.nonce,
                })
            }
            None => Message::FileCancel(nova_proto::FileCancel {
                transfer_id: "missing".into(), reason: "probe".into(),
            }),
        };
        session.send(&Envelope::new("probe", &credentials.node_id, None, request)).await.unwrap();
        let mut got_reply = false;
        let mut got_offer = false;
        tokio::time::timeout(Duration::from_secs(3), async {
            while !got_reply || (expect_offer && !got_offer) {
                if let Event::Message(reply) = session.next().await.unwrap() {
                    if reply.r#ref.as_deref() == Some("probe") {
                        if due {
                            let Message::CertRenewResult(result) = reply.message else {
                                panic!("expected renewal reply: {:?}", reply.message);
                            };
                            let bundle: nova_pair::SignedBundle = serde_json::from_str(
                                result.bundle.as_deref().expect("renewal refused"),
                            ).unwrap();
                            let contents: nova_pair::Bundle =
                                serde_json::from_slice(&bundle.bundle).unwrap();
                            let renewed = nova_pair::unhex(&contents.client_cert).unwrap();
                            let old_expiry = nova_pki::cert_validity(
                                &credentials.client_cert_chain[0],
                            ).unwrap().1;
                            let renewed_expiry = nova_pki::cert_validity(&renewed).unwrap().1;
                            assert!(renewed_expiry > old_expiry,
                                "renewal expiry {renewed_expiry} must exceed {old_expiry}; \
                                 simulated now {}", clock.now());
                            match self.renewer.reply("probe",
                                nova_pair::renewal::RenewalReply::Bundle(&bundle), clock.now()) {
                                nova_pair::renewal::RenewalOutcome::Stored => (),
                                nova_pair::renewal::RenewalOutcome::InvalidBundle(error) => {
                                    panic!("invalid renewal: {error}");
                                }
                                _ => panic!("renewal was not stored"),
                            }
                        } else {
                            assert!(matches!(reply.message, Message::FileResult(_)));
                        }
                        got_reply = true;
                    } else if let Message::TrustUpdate(update) = reply.message {
                        let next = nova_pair::unhex(&update.next_ca).unwrap();
                        let signature = nova_pair::unhex(&update.signature).unwrap();
                        let bound = self.client.bound_credentials().unwrap().unwrap();
                        let result = nova_pair::accept_trust_offer(&self.dir, &credentials.key,
                            &bound.ca_cert_der, &next, &signature, clock.now());
                        let reason = match result {
                            Ok(_) => None,
                            Err(nova_pair::TrustError::Invalid) => Some(nova_proto::TrustRefusal::Invalid),
                            Err(nova_pair::TrustError::Storage) => Some(nova_proto::TrustRefusal::Storage),
                        };
                        if expect_offer { assert!(reason.is_none(), "trust offer refused"); }
                        session.send(&Envelope::new("trust-result", &credentials.node_id,
                            Some(reply.id), Message::TrustUpdateResult(nova_proto::TrustUpdateResult {
                                fingerprint: nova_pki::sha384_hex(&next), ok: reason.is_none(), reason,
                            }))).await.unwrap();
                        got_offer = true;
                    }
                }
            }
        }).await.expect("visit did not receive expected messages");
    }
}

async fn visit_both(
    node: &mut Device, control: &mut Device, address: std::net::SocketAddr, clock: &Clock,
    offer: bool,
) {
    tokio::join!(node.visit(address, clock, offer), control.visit(address, clock, offer));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_node_and_control_visit_with_real_tls() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let clock = Clock::new(now);
    let config = Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() };
    let server = serve::start_with_server_cert_clocks_and_sync(
        config, clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    let mut node = Device::pair(&dir, tmp.path().join("node"), "node", App::Client, &clock).await;
    let mut control = Device::pair(&dir, tmp.path().join("control"), "control", App::Control,
        &clock).await;
    let identities = [node.client.fingerprint(), control.client.fingerprint()];
    let initial_store = nova_core::storage::Store::open(dir.join("core.db")).unwrap();
    let pairings = initial_store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "node.add").count();
    node.visit(server.local_addr, &clock, false).await;
    control.visit(server.local_addr, &clock, false).await;
    assert!(node.dir.join("bound.json").exists());
    assert!(control.dir.join("bound.json").exists());
    clock.advance(11 * 86_400);
    node.visit(server.local_addr, &clock, false).await;
    control.visit(server.local_addr, &clock, false).await;
    assert!(node.client.dial_credentials().unwrap().unwrap().pending.is_some());
    assert!(control.client.dial_credentials().unwrap().unwrap().pending.is_some());
    node.visit(server.local_addr, &clock, false).await;
    control.visit(server.local_addr, &clock, false).await;
    assert!(node.client.dial_credentials().unwrap().unwrap().pending.is_none());
    assert!(control.client.dial_credentials().unwrap().unwrap().pending.is_none());
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let expiry = nova_pki::cert_validity(ca.cert_der()).unwrap().1;
    while clock.now() + 29 * 86_400 < expiry - 3 * 365 * 86_400 - 5 * 86_400 {
        clock.advance(29 * 86_400);
        visit_both(&mut node, &mut control, server.local_addr, &clock, false).await;
    }
    while clock.now() < expiry - 3 * 365 * 86_400 - 5 * 86_400 {
        clock.advance(5 * 86_400);
        visit_both(&mut node, &mut control, server.local_addr, &clock, false).await;
    }
    clock.advance(5 * 86_400);
    node.visit(server.local_addr, &clock, false).await;
    control.visit(server.local_addr, &clock, false).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    clock.advance(5 * 86_400);
    node.visit(server.local_addr, &clock, false).await;
    control.visit(server.local_addr, &clock, false).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while !dir.join("ca/next/ca.crt").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("successor was not prepared");
    let next = nova_pki::Ca::load_next(&dir.join("ca")).unwrap();
    let fingerprint = nova_pki::sha384_hex(next.cert_der());
    node.visit(server.local_addr, &clock, true).await;
    control.visit(server.local_addr, &clock, true).await;
    let store = nova_core::storage::Store::open(dir.join("core.db")).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.trust_confirmed("node", &fingerprint).unwrap()
                && store.trust_confirmed("control", &fingerprint).unwrap() { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("trust confirmations not recorded");
    assert!(node.dir.join("trust.json").exists());
    assert!(control.dir.join("trust.json").exists());
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_setting("ca.switch.agreed").unwrap()
                .is_some_and(|value| !value.is_empty()) { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("switch agreement did not begin");
    clock.advance(86_400);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.list_audit().unwrap().iter()
                .any(|entry| entry.action == "ca.server.switch") { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("server certificate did not switch");
    node.visit(server.local_addr, &clock, true).await;
    control.visit(server.local_addr, &clock, true).await;
    while clock.now() + 29 * 86_400 < expiry - 5 * 86_400 {
        clock.advance(29 * 86_400);
        visit_both(&mut node, &mut control, server.local_addr, &clock, false).await;
    }
    clock.advance(expiry - clock.now() - 60);
    node.visit(server.local_addr, &clock, false).await;
    control.visit(server.local_addr, &clock, false).await;
    clock.advance(61);
    node.visit(server.local_addr, &clock, false).await;
    control.visit(server.local_addr, &clock, false).await;
    server.shutdown().await;
    let restarted = serve::start_with_server_cert_clocks_and_sync(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        clock.source(), Arc::new(|| true), Duration::from_millis(50),
    ).await.unwrap();
    assert_eq!(nova_pki::Ca::load(&dir.join("ca")).unwrap().cert_der(), next.cert_der());
    node.visit(restarted.local_addr, &clock, false).await;
    control.visit(restarted.local_addr, &clock, false).await;
    assert_eq!(node.client.bound_credentials().unwrap().unwrap().ca_cert_der, next.cert_der());
    assert_eq!(control.client.bound_credentials().unwrap().unwrap().ca_cert_der, next.cert_der());
    let second_expiry = nova_pki::cert_validity(next.cert_der()).unwrap().1;
    while clock.now() + 29 * 86_400 < second_expiry - 3 * 365 * 86_400 - 5 * 86_400 {
        clock.advance(29 * 86_400);
        visit_both(&mut node, &mut control, restarted.local_addr, &clock, false).await;
    }
    while clock.now() < second_expiry - 3 * 365 * 86_400 + 5 * 86_400 {
        clock.advance(5 * 86_400);
        visit_both(&mut node, &mut control, restarted.local_addr, &clock, false).await;
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while !dir.join("ca/next/ca.crt").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("third CA was not prepared");
    let audits = store.list_audit().unwrap();
    assert_eq!(audits.iter().filter(|entry| entry.action == "ca.server.switch").count(), 1);
    assert_eq!(audits.iter().filter(|entry| entry.action == "ca.retired").count(), 1);
    assert_eq!(audits.iter().filter(|entry| entry.action == "node.add").count(), pairings);
    assert_eq!(store.list_nodes().unwrap().len(), 2);
    assert_eq!(node.client.status().node_id.as_deref(), Some("node"));
    assert_eq!(control.client.status().node_id.as_deref(), Some("control"));
    assert_eq!([node.client.fingerprint(), control.client.fingerprint()], identities);
    assert!(!store.list_attention(true).unwrap().iter().any(|entry| {
        let text = format!("{} {}", entry.title, entry.detail.as_deref().unwrap_or(""));
        text.to_lowercase().contains("pair") || text.to_lowercase().contains("emparej")
    }));
    restarted.shutdown().await;
}
