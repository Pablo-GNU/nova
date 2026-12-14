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
    let node = p.approve("win-desktop", None, now()).await.unwrap();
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
}

#[tokio::test]
async fn control_pairs_with_control_role() {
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
        .approve("win-desktop-control", Some(Role::Control), now())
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
}

#[tokio::test]
async fn control_id_follows_the_control_rule() {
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
    e.pairing().approve(&pend.id, None, now()).await.unwrap();
}

#[tokio::test]
async fn role_mismatch_is_refused_before_contacting_the_client() {
    let e = Env::new();
    let c = e.client("win-desktop", PApp::Client);
    let (l, mdns) = listen(&c).await;
    let a = mdns.seen.lock().unwrap()[0].clone();
    let p = e.pairing();
    p.register(&a, PendingSource::Mdns, now()).unwrap();
    let err = p
        .approve("win-desktop", Some(Role::Control), now())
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
}

#[tokio::test]
async fn expired_pending_cannot_be_approved() {
    let e = Env::new();
    let c = e.client("win-desktop", PApp::Client);
    let (l, mdns) = listen(&c).await;
    let a = mdns.seen.lock().unwrap()[0].clone();
    let p = e.pairing();
    let t0 = now();
    let pend = p.register(&a, PendingSource::Mdns, t0).unwrap();
    assert_eq!(pend.expires_at, t0 + 86_400);
    let err = p.approve("win-desktop", None, t0 + 86_400).await.unwrap_err();
    assert!(matches!(err, PairingError::Expired(_)), "{err}");
    assert_eq!(c.state(), State::Announcing);
    assert!(e.store.lock().unwrap().get_node("win-desktop").is_err());
    l.stop().await;
}

#[tokio::test]
async fn add_by_address_creates_the_same_pending_row() {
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
    p.approve("win-desktop", None, now()).await.unwrap();
    l.wait().await;
    assert_eq!(c.state(), State::Bound);
}

#[tokio::test]
async fn approve_reports_already_bound_and_records_nothing() {
    let e = Env::new();
    let c = e.client("win-desktop", PApp::Client);
    let (l, mdns) = listen(&c).await;
    let a = mdns.seen.lock().unwrap()[0].clone();
    e.pairing()
        .register(&a, PendingSource::Mdns, now())
        .unwrap();
    e.pairing().approve("win-desktop", None, now()).await.unwrap();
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
        id: "win-desktop".into(),
        name: "win-desktop".into(),
        address: "127.0.0.1".into(),
        pairing_endpoint: ep,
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
    let err = p.approve("win-desktop", None, now()).await.unwrap_err();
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
}

#[tokio::test]
async fn failed_record_leaves_no_node_certificate_or_audit() {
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
            "CREATE TRIGGER nope BEFORE INSERT ON audit_log WHEN NEW.action = 'node.approve'
             BEGIN SELECT RAISE(ABORT, 'nope'); END;",
        )
        .unwrap();
    assert!(e.pairing().approve("win-desktop", None, now()).await.is_err());
    let s = e.store.lock().unwrap();
    assert!(s.get_node("win-desktop").is_err());
    assert!(s.list_certificates("win-desktop").unwrap().is_empty());
    assert!(s.get_pending("win-desktop").is_ok());
}
