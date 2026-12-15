//! Pairing through public APIs only: real loopback sockets, real TLS, fake mDNS (design §4).

use std::sync::{Arc, Mutex};

use nova_core::pairing::{Pairing, PairingConfig, PairingError};
use nova_core::storage::*;
use nova_pair::{
    Announcement, Announcer, App as PApp, ClientInfo, Listening, PairingClient, State,
};
use nova_pki::Ca;

#[derive(Default)]
struct FakeMdns {
    seen: Mutex<Vec<Announcement>>,
    withdrawn: Mutex<bool>,
}
impl Announcer for FakeMdns {
    fn announce(&self, a: &Announcement) -> std::io::Result<()> {
        self.seen.lock().unwrap().push(a.clone());
        Ok(())
    }
    fn withdraw(&self) {
        *self.withdrawn.lock().unwrap() = true;
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

struct Env {
    dir: tempfile::TempDir,
    store: Mutex<Store>,
    ca: Ca,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let store = Mutex::new(Store::open(dir.path().join("db")).unwrap());
        Env {
            dir,
            store,
            ca: Ca::generate(now()).unwrap(),
        }
    }
    fn pairing(&self) -> Pairing<'_> {
        Pairing::new(
            &self.store,
            &self.ca,
            PairingConfig::new(vec!["core.lan:7443".into()]),
        )
    }
    fn client(&self, name: &str, app: PApp) -> PairingClient {
        let info = ClientInfo {
            name: name.into(),
            os: "linux".into(),
            user: "u".into(),
        };
        PairingClient::open(&self.dir.path().join(name), app, info).unwrap()
    }
}

async fn listen(c: &PairingClient) -> (Listening, Arc<FakeMdns>) {
    let m = Arc::new(FakeMdns::default());
    let l = c
        .start(m.clone(), "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    (l, m)
}

fn audit_actions(e: &Env) -> Vec<(String, String)> {
    let s = e.store.lock().unwrap();
    s.list_audit()
        .unwrap()
        .into_iter()
        .map(|a| (a.action, a.outcome))
        .collect()
}

#[tokio::test]
async fn node_pairs_end_to_end_and_core_records_everything() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        assert_eq!(c.state(), State::Unpaired);
        let (l, mdns) = listen(&c).await;
        assert_eq!(c.state(), State::Announcing);
        let a = mdns.seen.lock().unwrap()[0].clone();
        assert_eq!(
            (a.app, a.fingerprint.clone()),
            (PApp::Client, c.fingerprint())
        );
        assert!(a.txt().contains(&("app", "client".to_string())));

        let p = e.pairing();
        let pend = p.register(&a, PendingSource::Mdns, now()).unwrap();
        assert_eq!((pend.id.as_str(), pend.app), ("win-desktop", App::Client));
        let node = p
            .approve("win-desktop", &c.fingerprint(), None, now())
            .await
            .unwrap();
        l.wait().await;

        assert_eq!((node.role, c.state()), (Role::Node, State::Bound));
        let st = c.status();
        assert_eq!(st.node_id.as_deref(), Some("win-desktop"));
        assert_eq!(
            st.core_fingerprint,
            Some(nova_pki::sha384_hex(e.ca.cert_der()))
        );
        assert!(*mdns.withdrawn.lock().unwrap());
        assert!(
            tokio::net::TcpStream::connect(a.endpoint.as_str())
                .await
                .is_err(),
            "listener closed"
        );
        let s = e.store.lock().unwrap();
        assert!(s.list_pending(now()).unwrap().is_empty());
        let certs = s.list_certificates("win-desktop").unwrap();
        assert_eq!(certs.len(), 1);
        assert_eq!(s.cert_status(&certs[0].serial).unwrap(), CertStatus::Valid);
        assert!(certs[0].bundle_sent_at.is_some());
        drop(s);
        let acts: Vec<_> = audit_actions(&e).into_iter().map(|a| a.0).collect();
        assert_eq!(acts, ["pairing.pending", "node.approve"]);
        assert!(matches!(
            e.store.lock().unwrap().verify_chain().unwrap(),
            ChainStatus::Valid { .. }
        ));
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn control_pairs_with_control_role() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop-control", PApp::Control);
        let (l, mdns) = listen(&c).await;
        let a = mdns.seen.lock().unwrap()[0].clone();
        assert!(a.txt().contains(&("app", "control".to_string())));
        let p = e.pairing();
        assert_eq!(
            p.register(&a, PendingSource::Mdns, now()).unwrap().app,
            App::Control
        );
        let node = p
            .approve(
                "win-desktop-control",
                &c.fingerprint(),
                Some(Role::Control),
                now(),
            )
            .await
            .unwrap();
        l.wait().await;
        assert_eq!(node.role, Role::Control);
        assert_eq!(c.status().role.as_deref(), Some("control"));
        assert!(e
            .store
            .lock()
            .unwrap()
            .exec_target("win-desktop-control")
            .is_err());
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn control_id_follows_the_control_rule() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("Salón_PC", PApp::Control);
        let (_l, mdns) = listen(&c).await;
        let a = mdns.seen.lock().unwrap()[0].clone();
        let pend = e
            .pairing()
            .register(&a, PendingSource::Mdns, now())
            .unwrap();
        assert!(
            pend.id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{}",
            pend.id
        );
        e.pairing()
            .approve(&pend.id, &pend.fingerprint, None, now())
            .await
            .unwrap();
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn role_mismatch_is_refused_before_contacting_the_client() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (l, mdns) = listen(&c).await;
        let a = mdns.seen.lock().unwrap()[0].clone();
        let p = e.pairing();
        p.register(&a, PendingSource::Mdns, now()).unwrap();
        let err = p
            .approve("win-desktop", &c.fingerprint(), Some(Role::Control), now())
            .await
            .unwrap_err();
        assert!(matches!(err, PairingError::RoleMismatch { .. }), "{err}");
        assert_eq!(c.state(), State::Announcing);
        assert!(e.store.lock().unwrap().get_node("win-desktop").is_err());
        assert_eq!(
            e.store.lock().unwrap().get_pending("win-desktop").unwrap().id,
            "win-desktop"
        );
        assert!(audit_actions(&e)
            .iter()
            .any(|a| a.0 == "node.approve" && a.1.starts_with("refused")));
        l.stop().await;
        assert_eq!(c.state(), State::Unpaired);
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn expired_pending_cannot_be_approved() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (l, mdns) = listen(&c).await;
        let a = mdns.seen.lock().unwrap()[0].clone();
        let p = e.pairing();
        let t0 = now();
        let pend = p.register(&a, PendingSource::Mdns, t0).unwrap();
        assert_eq!(pend.expires_at, t0 + 86_400);
        let err = p
            .approve("win-desktop", &c.fingerprint(), None, t0 + 86_400)
            .await
            .unwrap_err();
        assert!(matches!(err, PairingError::Expired(_)), "{err}");
        assert_eq!(c.state(), State::Announcing);
        assert!(e.store.lock().unwrap().get_node("win-desktop").is_err());
        l.stop().await;
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn add_by_address_creates_the_same_pending_row() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (l, mdns) = listen(&c).await;
        let ep = mdns.seen.lock().unwrap()[0].endpoint.clone();
        let p = e.pairing();
        let pend = p.add(&ep, now()).await.unwrap();
        assert_eq!(
            (pend.source, pend.fingerprint.as_str()),
            (PendingSource::Manual, c.fingerprint().as_str())
        );
        assert_eq!(
            (pend.pairing_endpoint.as_str(), pend.name.as_str()),
            (ep.as_str(), "win-desktop")
        );
        assert_eq!(c.state(), State::Announcing, "add must not bind");
        p.approve("win-desktop", &c.fingerprint(), None, now())
            .await
            .unwrap();
        l.wait().await;
        assert_eq!(c.state(), State::Bound);
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn approve_reports_already_bound_and_records_nothing() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (l, mdns) = listen(&c).await;
        let a = mdns.seen.lock().unwrap()[0].clone();
        e.pairing()
            .register(&a, PendingSource::Mdns, now())
            .unwrap();
        e.pairing()
            .approve("win-desktop", &c.fingerprint(), None, now())
            .await
            .unwrap();
        l.wait().await;

        // Another core, and a socket that still answers although the client is Bound.
        let other = Env::new();
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ep = sock.local_addr().unwrap().to_string();
        let c2 = c.clone();
        tokio::spawn(async move {
            let (s, _) = sock.accept().await.unwrap();
            let _ = c2.serve_connection(s, None).await;
        });
        let p = other.pairing();
        let pend = PendingNode {
            parent_id: None,
            id: "win-desktop".into(),
            name: "win-desktop".into(),
            address: "127.0.0.1".into(),
            pairing_endpoint: ep,
            inventory_json: None,
            os: "linux".into(),
            user: "u".into(),
            fingerprint: c.fingerprint(),
            app: App::Client,
            role: None,
            source: PendingSource::Manual,
            first_seen: now(),
            expires_at: now() + 100,
        };
        other
            .store
            .lock()
            .unwrap()
            .insert_pending(&pend, now())
            .unwrap();
        let err = p
            .approve("win-desktop", &c.fingerprint(), None, now())
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("client already bound to another core"),
            "{err}"
        );
        assert!(other.store.lock().unwrap().get_node("win-desktop").is_err());
        assert!(audit_actions(&other)
            .iter()
            .any(|a| a.0 == "node.approve" && a.1 == "refused: already_bound"));
        assert_eq!(
            c.status().core_fingerprint,
            Some(nova_pki::sha384_hex(e.ca.cert_der()))
        );
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn failed_record_leaves_no_node_certificate_but_audits_the_failure() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (_l, mdns) = listen(&c).await;
        let a = mdns.seen.lock().unwrap()[0].clone();
        e.pairing()
            .register(&a, PendingSource::Mdns, now())
            .unwrap();
        rusqlite::Connection::open(e.dir.path().join("db"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER nope BEFORE INSERT ON audit_log
             WHEN NEW.action = 'node.approve' AND NEW.outcome = 'ok'
             BEGIN SELECT RAISE(ABORT, 'nope'); END;",
            )
            .unwrap();
        assert!(e
            .pairing()
            .approve("win-desktop", &c.fingerprint(), None, now())
            .await
            .is_err());
        let s = e.store.lock().unwrap();
        assert!(s.get_node("win-desktop").is_err());
        assert!(s.list_certificates("win-desktop").unwrap().is_empty());
        assert!(s.get_pending("win-desktop").is_ok());
        // Best-effort audit of the failure, with the serial and fingerprint that were issued.
        let rows = s.list_audit().unwrap();
        let failed: Vec<_> = rows
            .iter()
            .filter(|r| r.action == "node.approve" && r.outcome.starts_with("failed: record"))
            .collect();
        assert_eq!(failed.len(), 1, "{rows:?}");
        assert!(!rows
            .iter()
            .any(|r| r.action == "node.approve" && r.outcome == "ok"));
        let params: serde_json::Value = serde_json::from_str(&failed[0].params_json).unwrap();
        let serial = params["serial"].as_str().unwrap();
        assert!(!serial.is_empty() && params["fingerprint"].as_str().unwrap().len() == 96);
        assert_eq!(s.cert_status(serial).unwrap(), CertStatus::Unknown);
    })
    .await
    .expect("test timed out");
}

async fn two_cores(a: &Env, b: &Env) -> PairingClient {
    let c = a.client("n", PApp::Client);
    let (l, m) = listen(&c).await;
    let ann = m.seen.lock().unwrap()[0].clone();
    for e in [a, b] {
        e.pairing()
            .register(&ann, PendingSource::Mdns, now())
            .unwrap();
    }
    a.pairing()
        .approve("n", &c.fingerprint(), None, now())
        .await
        .unwrap();
    l.wait().await;
    c
}

#[tokio::test]
async fn reset_after_other_bind() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let a = Env::new();
        let b = Env::new();
        let c = two_cores(&a, &b).await;
        c.reset().unwrap();
        let (_l, m) = listen(&c).await;
        let ann = m.seen.lock().unwrap()[0].clone();
        let p = b
            .pairing()
            .register(&ann, PendingSource::Mdns, now())
            .unwrap();
        assert_eq!(p.fingerprint, c.fingerprint());
        b.pairing()
            .approve(&p.id, &p.fingerprint, None, now())
            .await
            .unwrap();
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn approval_refuses_replaced_reviewed_fingerprint() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (_l, mdns) = listen(&c).await;
        let mut ann = mdns.seen.lock().unwrap()[0].clone();
        let p = e.pairing();
        let reviewed = p.register(&ann, PendingSource::Mdns, now()).unwrap();
        ann.fingerprint = nova_pki::PkiKey::generate().unwrap().spki_fingerprint();
        let replacement = p.register(&ann, PendingSource::Mdns, now()).unwrap();
        let err = p
            .approve(&reviewed.id, &reviewed.fingerprint, None, now())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("fingerprint"), "{err}");
        let store = e.store.lock().unwrap();
        assert_eq!(
            store.get_pending(&reviewed.id).unwrap().fingerprint,
            replacement.fingerprint
        );
        assert!(store.get_node(&reviewed.id).is_err());
        assert!(store.list_certificates(&reviewed.id).unwrap().is_empty());
        assert!(store
            .list_audit()
            .unwrap()
            .iter()
            .any(|a| a.action == "node.approve" && a.outcome.contains("fingerprint")));
        assert_eq!(c.state(), State::Announcing);
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn unreachable_add_does_not_suggest_bound() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap().to_string();
        drop(sock);
        let message = e.pairing().add(&addr, now()).await.unwrap_err().to_string();
        assert!(
            message.contains(&addr) && message.contains("unreachable"),
            "{message}"
        );
        assert!(!message.contains("bound"), "{message}");
        assert!(e
            .store
            .lock()
            .unwrap()
            .list_pending(now())
            .unwrap()
            .is_empty());
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn spoofed_fallback_cannot_bind_a_different_key() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (l, mdns) = listen(&c).await;
        let mut ann = mdns.seen.lock().unwrap()[0].clone();
        let p = e.pairing();
        let pending = p.register(&ann, PendingSource::Mdns, now()).unwrap();
        let other = e.client("rogue", PApp::Client);
        let (other_l, other_mdns) = listen(&other).await;
        ann.endpoint = other_mdns.seen.lock().unwrap()[0].endpoint.clone();
        let unchanged = p.register(&ann, PendingSource::Mdns, now()).unwrap();
        assert_eq!(unchanged.pairing_endpoint, pending.pairing_endpoint);
        assert_eq!(unchanged.address, pending.address);
        l.stop().await;
        let err = p
            .approve(&pending.id, &pending.fingerprint, None, now())
            .await
            .unwrap_err();
        assert!(
            matches!(err, PairingError::Pair(nova_pair::PairError::Tls(_))),
            "{err}"
        );
        assert!(audit_actions(&e)
            .iter()
            .any(|a| a.0 == "node.approve" && a.1.starts_with("failed:")));
        assert!(e
            .store
            .lock()
            .unwrap()
            .list_certificates(&pending.id)
            .unwrap()
            .is_empty());
        assert_eq!(other.state(), State::Announcing);
        assert!(e.store.lock().unwrap().get_node(&pending.id).is_err());
        assert_eq!(
            e.store
                .lock()
                .unwrap()
                .get_pending(&pending.id)
                .unwrap()
                .fingerprint,
            pending.fingerprint
        );
        other_l.stop().await;
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn replacement_during_exchange_does_not_consume_new_pending() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (l, mdns) = listen(&c).await;
        let mut ann = mdns.seen.lock().unwrap()[0].clone();
        let target = ann.endpoint.clone();
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        ann.endpoint = proxy.local_addr().unwrap().to_string();
        let p = e.pairing();
        let reviewed = p.register(&ann, PendingSource::Mdns, now()).unwrap();
        let mut replacement = ann.clone();
        replacement.fingerprint = nova_pki::PkiKey::generate().unwrap().spki_fingerprint();
        let (result, ()) = tokio::join!(
            p.approve(&reviewed.id, &reviewed.fingerprint, None, now()),
            async {
                let (mut client, _) = proxy.accept().await.unwrap();
                p.register(&replacement, PendingSource::Mdns, now())
                    .unwrap();
                let mut upstream = tokio::net::TcpStream::connect(target).await.unwrap();
                tokio::io::copy_bidirectional(&mut client, &mut upstream)
                    .await
                    .unwrap();
            }
        );
        let err = result.unwrap_err();
        assert!(err.to_string().contains("fingerprint"), "{err}");
        l.wait().await;
        assert_eq!(c.state(), State::Bound);
        let s = e.store.lock().unwrap();
        assert_eq!(
            s.get_pending("win-desktop").unwrap().fingerprint,
            replacement.fingerprint
        );
        assert!(s.get_node("win-desktop").is_err());
        assert!(s.list_certificates("win-desktop").unwrap().is_empty());
        let audit = s.list_audit().unwrap();
        let failure = audit
            .iter()
            .find(|a| a.action == "node.approve" && a.outcome.contains("fingerprint"))
            .unwrap();
        let params: serde_json::Value = serde_json::from_str(&failure.params_json).unwrap();
        let serial = params["serial"].as_str().unwrap();
        assert!(!serial.is_empty());
        assert_eq!(s.cert_status(serial).unwrap(), CertStatus::Unknown);
        assert!(!audit
            .iter()
            .any(|a| a.action == "node.approve" && a.outcome == "ok"));
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn reachable_same_key_fallback_pairs() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (l, mdns) = listen(&c).await;
        let mut ann = mdns.seen.lock().unwrap()[0].clone();
        let real_endpoint = ann.endpoint.clone();
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        ann.endpoint = closed.local_addr().unwrap().to_string();
        drop(closed);
        let p = e.pairing();
        let pending = p.register(&ann, PendingSource::Mdns, now()).unwrap();
        ann.endpoint = real_endpoint;
        p.register(&ann, PendingSource::Mdns, now()).unwrap();
        let node = p
            .approve(&pending.id, &pending.fingerprint, None, now())
            .await
            .unwrap();
        l.wait().await;
        assert_eq!(node.fingerprint, pending.fingerprint);
        assert_eq!(c.state(), State::Bound);
        let s = e.store.lock().unwrap();
        assert!(s.get_pending(&pending.id).is_err());
        let certs = s.list_certificates(&pending.id).unwrap();
        assert_eq!(certs.len(), 1);
        assert_eq!(s.cert_status(&certs[0].serial).unwrap(), CertStatus::Valid);
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn reached_same_core_unrecorded_requires_reset_and_audits() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (l, mdns) = listen(&c).await;
        let ann = mdns.seen.lock().unwrap()[0].clone();
        let p = e.pairing();
        p.register(&ann, PendingSource::Mdns, now()).unwrap();
        let db = rusqlite::Connection::open(e.dir.path().join("db")).unwrap();
        db.execute_batch("CREATE TRIGGER nope BEFORE INSERT ON audit_log WHEN NEW.action = 'node.approve' AND NEW.outcome = 'ok' BEGIN SELECT RAISE(ABORT, 'nope'); END;").unwrap();
        assert!(p.approve("win-desktop", &c.fingerprint(), None, now()).await.is_err());
        l.wait().await;
        db.execute_batch("DROP TRIGGER nope").unwrap();
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut retry = ann.clone();
        retry.endpoint = sock.local_addr().unwrap().to_string();
        p.register(&retry, PendingSource::Mdns, now()).unwrap();
        let c2 = c.clone();
        let served = tokio::spawn(async move { c2.serve_connection(sock.accept().await.unwrap().0, None).await });
        let err = p.approve("win-desktop", &c.fingerprint(), None, now()).await.unwrap_err();
        assert!(matches!(err, PairingError::BoundUnrecorded));
        let msg = err.to_string();
        assert!(msg.contains("bound to this core") && msg.contains("unrecorded") && msg.contains("nova-client reset") && msg.contains("re-approve"), "{msg}");
        served.await.unwrap().unwrap();
        let s = e.store.lock().unwrap();
        assert!(s.get_node("win-desktop").is_err());
        assert!(s.get_pending("win-desktop").is_ok());
        assert!(s.list_certificates("win-desktop").unwrap().is_empty());
        assert!(s.list_audit().unwrap().iter().any(|a| a.action == "node.approve" && a.outcome.contains("bound to this core") && a.outcome.contains("nova-client reset")));
    }).await.expect("test timed out");
}

#[tokio::test]
async fn all_listeners_close() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let a = e.client("pc", PApp::Client);
        let b = e.client("pc", PApp::Client);
        let (l, m) = listen(&a).await;
        let n = Arc::new(FakeMdns::default());
        let other = b.start(n.clone(), "127.0.0.1:0".parse().unwrap()).await;
        let p = e.pairing();
        let row = p
            .register(&m.seen.lock().unwrap()[0], PendingSource::Mdns, now())
            .unwrap();
        p.approve("pc", &row.fingerprint, None, now())
            .await
            .unwrap();
        l.wait().await;
        let dir = e.dir.path().join("pc");
        let s = PairingClient::inspect(&dir, PApp::Client).unwrap();
        assert_eq!(s.state, State::Bound);
        assert_eq!(s.fingerprint, row.fingerprint);
        assert_eq!(
            s.core_fingerprint,
            Some(nova_pki::sha384_hex(e.ca.cert_der()))
        );
        assert!(other.is_err(), "second listener must be refused");
        assert!(n.seen.lock().unwrap().is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn expiry_has_audit() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let (l, m) = listen(&e.client("Desk._A", PApp::Control)).await;
        let p = e.pairing();
        let r = p
            .register(&m.seen.lock().unwrap()[0], PendingSource::Mdns, now())
            .unwrap();
        l.stop().await;
        assert_eq!(r.id, "desk--a");
        assert_eq!(r.expires_at - r.first_seen, 86400);
        assert!(matches!(
            p.approve(&r.id, &r.fingerprint, None, r.expires_at).await,
            Err(PairingError::Expired(_))
        ));
        assert!(audit_actions(&e)
            .iter()
            .any(|(a, o)| a == "node.approve" && o.contains("expired")));
    })
    .await
    .unwrap();
}

#[test]
fn no_key_on_read() {
    let e = Env::new();
    let c = e.client("pc", PApp::Client);
    let dir = e.dir.path().join("pc");
    let key = dir.join("identity.pem");
    let expected = c.status();
    std::fs::remove_file(&key).unwrap();
    assert!(PairingClient::inspect(&dir, PApp::Client).is_err());
    assert!(!key.exists());
    assert_eq!(c.fingerprint(), expected.fingerprint);
    assert_eq!(c.status(), expected);
    assert!(!key.exists());
}

#[test]
fn mapped_cgnat() {
    let local = Some("::ffff:100.64.0.0".parse().unwrap());
    for last in ["100.64.0.0", "100.127.255.255"] {
        let peer = format!("::ffff:{last}").parse().unwrap();
        assert!(nova_pair::is_lan_via(peer, local));
        assert!(!nova_pair::is_lan_via(
            peer,
            Some("192.0.2.1".parse().unwrap())
        ));
    }
    for ip in ["100.63.255.255", "100.128.0.0"] {
        assert!(!nova_pair::is_lan_via(ip.parse().unwrap(), local));
    }
}

#[tokio::test]
async fn operator_input_and_refusal_audit() {
    let e = Env::new();
    let c = e.client("pc", PApp::Client);
    let (l, m) = listen(&c).await;
    let p = e.pairing();
    let row = p
        .register(&m.seen.lock().unwrap()[0], PendingSource::Mdns, now())
        .unwrap();
    assert!(p
        .approve("missing", &row.fingerprint, None, now())
        .await
        .is_err());
    assert!(p
        .approve("pc", "xyz", None, now())
        .await
        .unwrap_err()
        .to_string()
        .contains("96 hex"));
    let formatted = row
        .fingerprint
        .as_bytes()
        .chunks(2)
        .map(|c| std::str::from_utf8(c).unwrap().to_uppercase())
        .collect::<Vec<_>>()
        .join(": ");
    p.approve("pc", &formatted, None, now()).await.unwrap();
    l.wait().await;
    let audit = audit_actions(&e);
    assert!(audit
        .iter()
        .any(|(a, o)| a == "node.approve" && o.contains("not found")));
    assert!(audit
        .iter()
        .any(|(a, o)| a == "node.approve" && o.contains("96 hex")));
}

#[tokio::test]
async fn repeated_fallback_and_failed_add_audit() {
    let e = Env::new();
    let c = e.client("pc", PApp::Client);
    let (l, m) = listen(&c).await;
    let mut ann = m.seen.lock().unwrap()[0].clone();
    let p = e.pairing();
    p.register(&ann, PendingSource::Mdns, now()).unwrap();
    ann.endpoint = "127.0.0.1:1".into();
    p.register(&ann, PendingSource::Mdns, now()).unwrap();
    let count = audit_actions(&e).len();
    p.register(&ann, PendingSource::Mdns, now()).unwrap();
    assert_eq!(audit_actions(&e).len(), count);
    let err = p.add("127.0.0.1:1", now()).await.unwrap_err();
    assert!(matches!(err, PairingError::AddUnreachable { .. }));
    assert!(audit_actions(&e)
        .iter()
        .any(|(a, o)| a == "node.add" && o.contains("unreachable")));
    l.stop().await;
}

#[tokio::test]
async fn duplicate_peer_is_visible_and_listener_can_restart() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("pc", PApp::Client);
        let other = e.client("pc", PApp::Client);
        let (l, _) = listen(&c).await;
        assert!(other
            .start(
                Arc::new(FakeMdns::default()),
                "127.0.0.1:0".parse().unwrap()
            )
            .await
            .is_err());
        let first = tokio::net::TcpStream::connect(l.endpoint).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let _second = tokio::net::TcpStream::connect(l.endpoint).await.unwrap();
        while l.accept_errors().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(l.accept_errors()[0].contains("127.0.0.1"));
        drop(first);
        l.stop().await;
        let (again, _) = listen(&other).await;
        again.stop().await;
    })
    .await
    .unwrap();
}

#[test]
fn rollback_guard() {
    let e = Env::new();
    let db = e.dir.path().join("db");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER stop BEFORE INSERT ON settings
         WHEN NEW.key='stop'
         BEGIN SELECT RAISE(ROLLBACK,'stop'); END;",
        )
        .unwrap();
    let hash = || nova_pki::sha384_hex(&std::fs::read(&db).unwrap());
    let old = hash();
    let s = e.store.lock().unwrap();
    assert!(s
        .transaction(|s| {
            assert!(s.set_setting("stop", "x").is_err());
            assert!(s.set_setting("next", "y").is_err());
            assert!(s.expire_queued(1).is_err());
            assert!(s.purge_expired_pending(1).is_err());
            Ok(())
        })
        .is_err());
    assert_eq!(hash(), old);
}

/// Another core approves the same pending entry after the client Bound to core A: the listener
/// is gone for good, so core B gets the "unreachable" answer (user decision, L30), and audits it.
#[tokio::test]
async fn second_core_after_bind_gets_unreachable_and_audits_it() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let a = Env::new();
        let b = Env::new();
        let c = two_cores(&a, &b).await;
        let err = b
            .pairing()
            .approve("n", &c.fingerprint(), None, now())
            .await
            .unwrap_err();
        assert!(matches!(err, PairingError::Unreachable { .. }), "{err:?}");
        let m = err.to_string();
        assert!(
            m.contains("unreachable")
                && m.contains("powered off")
                && m.contains("already bound to another core")
                && m.contains("nova-client status"),
            "{m}"
        );
        assert!(audit_actions(&b)
            .iter()
            .any(|r| r.0 == "node.approve" && r.1 == "failed: unreachable"));
        let s = b.store.lock().unwrap();
        assert!(s.get_node("n").is_err() && s.get_pending("n").is_ok());
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn reset_replaces_the_stale_pending_row_and_audits_it() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let a = Env::new();
        let b = Env::new();
        let c = two_cores(&a, &b).await;
        let old_fp = b
            .store
            .lock()
            .unwrap()
            .get_pending("n")
            .unwrap()
            .fingerprint;
        c.reset().unwrap();
        let (_l, m) = listen(&c).await;
        let ann = m.seen.lock().unwrap()[0].clone();
        let p = b
            .pairing()
            .register(&ann, PendingSource::Mdns, now())
            .unwrap();
        assert_eq!(p.fingerprint, c.fingerprint());
        assert_ne!(p.fingerprint, old_fp);
        {
            let s = b.store.lock().unwrap();
            assert_eq!(s.list_pending(now()).unwrap().len(), 1);
            assert_eq!(s.get_pending("n").unwrap().fingerprint, c.fingerprint());
        }
        assert!(audit_actions(&b).iter().any(|r| r.0 == "pairing.pending"
            && r.1.starts_with("replaced:")
            && r.1.contains(&old_fp)));
        // The same announcement again changes nothing.
        b.pairing()
            .register(&ann, PendingSource::Mdns, now())
            .unwrap();
        assert_eq!(
            audit_actions(&b)
                .iter()
                .filter(|r| r.1.starts_with("replaced:"))
                .count(),
            1
        );
        // Core A already has a node "n": the new announcement stays a conflict there.
        let err = a
            .pairing()
            .register(&ann, PendingSource::Mdns, now())
            .unwrap_err();
        assert!(matches!(err, PairingError::Conflict(_)), "{err:?}");
        assert!(audit_actions(&a)
            .iter()
            .any(|(action, outcome)| action == "pairing.pending"
                && outcome == "refused: conflict: a node with id n already exists"));
        assert!(a
            .store
            .lock()
            .unwrap()
            .list_pending(now())
            .unwrap()
            .is_empty());
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn reannounce_keeps_primary_and_pins_fallback() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let e = Env::new();
        let c = e.client("win-desktop", PApp::Client);
        let (l, mdns) = listen(&c).await;
        let mut ann = mdns.seen.lock().unwrap()[0].clone();
        let first = e
            .pairing()
            .register(&ann, PendingSource::Mdns, now())
            .unwrap();
        ann.endpoint = "192.168.9.9:7000".into();
        let moved = e
            .pairing()
            .register(&ann, PendingSource::Mdns, now())
            .unwrap();
        assert_eq!(
            (moved.pairing_endpoint.as_str(), moved.address.as_str()),
            (first.pairing_endpoint.as_str(), first.address.as_str())
        );
        assert_eq!(
            (moved.first_seen, moved.expires_at),
            (first.first_seen, first.expires_at)
        );
        assert_eq!(
            e.store.lock().unwrap().list_pending(now()).unwrap().len(),
            1
        );
        // Announcing the real endpoint again leaves the primary usable.
        ann.endpoint = l.endpoint.to_string();
        e.pairing()
            .register(&ann, PendingSource::Mdns, now())
            .unwrap();
        e.pairing()
            .approve("win-desktop", &c.fingerprint(), None, now())
            .await
            .unwrap();
        l.wait().await;
    })
    .await
    .expect("test timed out");
}
