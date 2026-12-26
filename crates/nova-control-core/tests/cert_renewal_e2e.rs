#![cfg(unix)]

use nova_control_core::{ConnState, ControlClient};
use nova_core::{daemon::{init, serve::{self, Config, ServeHandle}}, storage::{Certificate, Node, NodeStatus, Role, Store}};
use nova_pair::{hex, Announcement, Announcer, App, Bundle, ClientInfo, PairingClient};
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};

const DAY: i64 = 86_400;
const ID: &str = "control";
const WAIT: Duration = Duration::from_secs(10);

struct Mdns;
impl Announcer for Mdns {
    fn announce(&self, _: &Announcement) -> std::io::Result<()> { Ok(()) }
    fn withdraw(&self) {}
}
fn now() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 }
fn info() -> ClientInfo { ClientInfo { name: ID.into(), os: "test".into(), user: "test".into() } }

struct Fixture {
    _tmp: tempfile::TempDir,
    dir: std::path::PathBuf,
    store: Store,
    server: ServeHandle,
    old_serial: String,
}
impl Fixture {
    async fn new(revoked: bool) -> Self {
        Self::with_next(revoked, false).await
    }
    async fn with_next(revoked: bool, with_next: bool) -> Self {
        let t = now();
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("core");
        let dir = tmp.path().join("client");
        init::init(&state, &["127.0.0.1".into()], t - 28 * DAY).unwrap();
        let ca = nova_pki::Ca::load(&state.join("ca")).unwrap();
        if with_next {
            nova_pki::Ca::generate_next(t, &ca).unwrap().save_next(&state.join("ca")).unwrap();
        }
        let store = Store::open(state.join("core.db")).unwrap();
        let pairing = PairingClient::open(&dir, App::Control, info()).unwrap();
        let listener = pairing.start(Arc::new(Mdns), "127.0.0.1:0".parse().unwrap()).await.unwrap();
        let mut contact = nova_pair::connect(&listener.endpoint.to_string(), None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let initial = ca.issue_client(&csr, ID, App::Control.role(), t).unwrap();
        let mut bundle = Bundle { node_id: ID.into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec!["127.0.0.1:1".into()], ca_cert: hex(ca.cert_der()), client_cert: hex(&initial.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        tokio::time::timeout(WAIT, listener.wait()).await.expect("pairing must finish");
        let key = pairing.bound_credentials().unwrap().unwrap().key;
        let issued = t - 27 * DAY;
        let old = ca.issue_client(&csr, ID, App::Control.role(), issued).unwrap();
        store.insert_node(&Node { id: ID.into(), display_name: ID.into(), parent_id: None, os: "test".into(), user: "test".into(), host: "test".into(), fingerprint: key.spki_fingerprint(), role: Role::Control, status: if revoked { NodeStatus::Revoked } else { NodeStatus::Offline }, bound_at: issued, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        store.insert_certificate(&Certificate { serial: old.serial.clone(), node_id: ID.into(), role: Role::Control, fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(issued), not_before: old.not_before, not_after: old.not_after, revoked_at: None, revoke_reason: None }).unwrap();
        let server = serve::start_with_hello_policy(Config { state_dir: state, listen: "127.0.0.1:0".parse().unwrap() }, None, None, Duration::from_secs(60), Duration::from_secs(3), nova_link::HelloPolicy { heartbeat_interval_secs: Some(1), ..Default::default() }).await.unwrap();
        bundle.client_cert = hex(&old.der);
        bundle.core_addrs = vec![server.local_addr.to_string()];
        std::fs::write(dir.join("bound.json"), serde_json::to_vec(&serde_json::json!({"bound_at": issued, "signed": bundle.sign(&ca).unwrap()})).unwrap()).unwrap();
        drop(pairing);
        Self { _tmp: tmp, dir, store, server, old_serial: old.serial }
    }
}

async fn wait_until(message: &str, mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !condition() { tokio::time::sleep(Duration::from_millis(20)).await; }
    }).await.unwrap_or_else(|_| panic!("{message}"));
}
async fn connected(client: &ControlClient) -> tokio::sync::watch::Receiver<ConnState> {
    let mut state = client.connection_state();
    tokio::time::timeout(WAIT, async {
        while *state.borrow_and_update() != ConnState::Connected { state.changed().await.unwrap(); }
    }).await.expect("client must connect to real core");
    state
}

#[tokio::test]
async fn real_core_confirms_control_trust_offer() {
    let f = Fixture::with_next(false, true).await;
    let next = nova_pki::Ca::load_next(&f._tmp.path().join("core/ca")).unwrap();
    let fingerprint = nova_pki::sha384_hex(next.cert_der());
    let client = ControlClient::connect(&f.dir).await.unwrap();
    let _state = connected(&client).await;
    wait_until("control must confirm the successor", || {
        f.store.trust_confirmed(ID, &fingerprint).unwrap()
    }).await;
    assert!(f.dir.join("trust.json").exists());
    assert!(f.store.trust_missing(&fingerprint).unwrap().is_empty());
    tokio::time::timeout(WAIT, client.settings_get()).await.unwrap().unwrap();
    drop(client);
    drop(_state);
    wait_until("control must disconnect", || {
        f.store.get_node(ID).unwrap().status == NodeStatus::Offline
    }).await;
    let client = ControlClient::connect(&f.dir).await.unwrap();
    let state = connected(&client).await;
    tokio::time::timeout(WAIT, client.settings_get()).await.unwrap().unwrap();
    assert_eq!(f.store.list_audit().unwrap().iter()
        .filter(|entry| entry.action == "trust.confirmed").count(), 1);
    assert!(f.store.trust_missing(&fingerprint).unwrap().is_empty());
    drop(client);
    drop(state);
    f.server.shutdown().await;
}

#[tokio::test]
async fn real_core_renews_real_control_client() {
    let f = Fixture::new(false).await;
    wait_until("startup certificate attention must be present before connection", || f.store.list_attention(true).unwrap().iter().any(|a| a.node == ID && a.session == "nova.cert")).await;
    let warning = f.store.list_attention(true).unwrap().into_iter().find(|a| a.node == ID && a.session == "nova.cert").unwrap();
    let old_bound = std::fs::read(f.dir.join("bound.json")).unwrap();
    let client = ControlClient::connect(&f.dir).await.unwrap();
    let state = connected(&client).await;
    wait_until("real client must receive and stage a renewal", || f.dir.join("renewal.json").exists()).await;
    assert!(!state.has_changed().unwrap(), "renewal interrupted the original session");
    assert_eq!(std::fs::read(f.dir.join("bound.json")).unwrap(), old_bound);
    let certs = f.store.list_certificates(ID).unwrap();
    assert_eq!(certs.len(), 2);
    assert!(certs.iter().all(|c| c.revoked_at.is_none()));
    assert!(certs.iter().any(|c| c.serial == f.old_serial));
    let new = certs.iter().find(|c| c.serial != f.old_serial).unwrap();
    assert!((new.not_after - (now() + 30 * DAY)).abs() < 60);
    tokio::time::timeout(WAIT, client.settings_get()).await.expect("ordinary request must finish after renewal").expect("ordinary request must succeed on original session");
    assert!(!state.has_changed().unwrap(), "ordinary request followed an interrupted session");
    wait_until("renewal must resolve certificate attention", || f.store.get_attention(warning.id).unwrap().resolved_at.is_some()).await;
    drop(client);
    drop(state);
    let client = ControlClient::connect(&f.dir).await.unwrap();
    let _state = connected(&client).await;
    wait_until("accepted pending certificate must be promoted", || !f.dir.join("renewal.json").exists()).await;
    let pairing = PairingClient::open(&f.dir, App::Control, info()).unwrap();
    let creds = pairing.bound_credentials().unwrap().unwrap();
    let chain = creds.client_cert_chain.iter().map(|der| der.as_slice().into()).collect::<Vec<_>>();
    let identity = nova_pki::verify_client_chain(&chain, &creds.ca_cert_der, now()).unwrap();
    assert_eq!(identity.serial, new.serial, "promoted credentials must contain the newly issued certificate");
    tokio::time::timeout(WAIT, client.settings_get()).await.expect("reconnected request must finish").expect("reconnected request must succeed");
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(f.store.list_certificates(ID).unwrap().len(), 2, "fresh certificate must not trigger another renewal");
    drop(client);
    f.server.shutdown().await;
}

#[tokio::test]
async fn revoked_control_is_not_renewed() {
    let f = Fixture::new(true).await;
    let before = std::fs::read(f.dir.join("bound.json")).unwrap();
    let client = ControlClient::connect(&f.dir).await.unwrap();
    let mut state = client.connection_state();
    tokio::time::timeout(WAIT, async {
        loop {
            match &*state.borrow_and_update() {
                ConnState::Offline { .. } => break,
                ConnState::Connected => panic!("revoked control must not connect"),
                ConnState::Connecting => {}
            }
            state.changed().await.unwrap();
        }
    }).await.expect("revoked control must be refused");
    tokio::time::sleep(Duration::from_millis(800)).await;
    let certs = f.store.list_certificates(ID).unwrap();
    assert_eq!(certs.len(), 1);
    assert_eq!(certs[0].serial, f.old_serial);
    assert_eq!(std::fs::read(f.dir.join("bound.json")).unwrap(), before);
    assert!(!f.dir.join("renewal.json").exists());
    drop(client);
    f.server.shutdown().await;
}
