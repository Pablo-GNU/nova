use nova_core::{renewal::{renew, Presented, Refused}, storage::{Store, Node, NodeStatus, Role, Certificate, CertStatus}};
use nova_pki::{Ca, PkiKey};

const NOW: i64 = 1_800_000_000;
struct Fixture { dir: tempfile::TempDir, store: Store, ca: Ca, key: PkiKey, serial: String }
impl Fixture {
    fn new(role: Role) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db")).unwrap();
        let ca = Ca::generate(NOW - 86400).unwrap();
        let key = PkiKey::generate().unwrap();
        let node = Node { id: "node".into(), display_name: "node".into(), parent_id: None, os: "test".into(), user: "test".into(), host: "test".into(), fingerprint: key.spki_fingerprint(), role, status: NodeStatus::Offline, bound_at: NOW-100, last_seen: Some(NOW-50), client_version: None, inventory_json: None };
        store.insert_node(&node).unwrap();
        let cert = ca.issue_client(&key.csr_der().unwrap(), "node", match role { Role::Node => nova_pki::Role::Node, Role::Control => nova_pki::Role::Control }, NOW-100).unwrap();
        store.insert_certificate(&Certificate { serial: cert.serial.clone(), node_id: "node".into(), role, fingerprint: cert.fingerprint, bundle_sent_at: Some(NOW-100), not_before: cert.not_before, not_after: cert.not_after, revoked_at: None, revoke_reason: None }).unwrap();
        Self { dir, store, ca, key, serial: cert.serial }
    }
    fn call(&self, role: Role, csr: &str, now: i64) -> Result<nova_pair::SignedBundle, Refused> { renew(&self.store, &self.ca, &["core:1".into()], Presented { id: "node", role, serial: &self.serial }, csr, "nonce", now) }
    fn csr(&self) -> String { nova_pair::hex(&self.key.csr_der().unwrap()) }
}
struct Mdns;
impl nova_pair::Announcer for Mdns {
    fn announce(&self, _: &nova_pair::Announcement) -> std::io::Result<()> { Ok(()) }
    fn withdraw(&self) {}
}
#[tokio::test]
async fn paired_client_accepts_renewal() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let dir = tempfile::tempdir().unwrap();
    let client = nova_pair::PairingClient::open(dir.path(), nova_pair::App::Client, nova_pair::ClientInfo { name: "node".into(), os: "test".into(), user: "test".into() }).unwrap();
    let listener = client.start(std::sync::Arc::new(Mdns), "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let mut contact = nova_pair::connect(&listener.endpoint.to_string(), None).await.unwrap();
    let csr = contact.fetch_csr().await.unwrap(); let ca = Ca::generate(now - 86400).unwrap();
    let initial = ca.issue_client(&csr, "node", nova_pki::Role::Node, now - 3600).unwrap();
    let initial_bundle = nova_pair::Bundle { node_id: "node".into(), role: "node".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec!["core:1".into()], ca_cert: nova_pair::hex(ca.cert_der()), client_cert: nova_pair::hex(&initial.der) };
    contact.send_bundle(&initial_bundle.sign(&ca).unwrap()).await.unwrap(); listener.wait().await;
    let store = Store::open(dir.path().join("db")).unwrap();
    store.insert_node(&Node { id: "node".into(), display_name: "node".into(), parent_id: None, os: "test".into(), user: "test".into(), host: "test".into(), fingerprint: client.fingerprint(), role: Role::Node, status: NodeStatus::Offline, bound_at: now - 3600, last_seen: None, client_version: None, inventory_json: None }).unwrap();
    store.insert_certificate(&Certificate { serial: initial.serial.clone(), node_id: "node".into(), role: Role::Node, fingerprint: initial.fingerprint, bundle_sent_at: Some(now - 3600), not_before: initial.not_before, not_after: initial.not_after, revoked_at: None, revoke_reason: None }).unwrap();
    let request = client.renewal_request().unwrap();
    let result = renew(&store, &ca, &["core:1".into()], Presented { id: "node", role: Role::Node, serial: &initial.serial }, &nova_pair::hex(&request.csr), &request.nonce, now).unwrap();
    client.store_renewal(&result, &request.nonce).unwrap();
    assert!(client.dial_credentials().unwrap().unwrap().pending.is_some());
}
#[test]
fn success_node_and_control_preserves_old_state() {
    for (role, app) in [(Role::Node, nova_pair::App::Client), (Role::Control, nova_pair::App::Control)] {
        let f = Fixture::new(role); let old_node = f.store.get_node("node").unwrap(); let old_cert = f.store.get_certificate(&f.serial).unwrap();
        let result = f.call(role, &f.csr(), NOW).unwrap();
        let bundle = result.verify(Some("nonce"), &f.key.spki_fingerprint(), app, NOW).unwrap();
        assert_eq!(bundle.node_id, "node");
        assert_eq!(f.store.get_node("node").unwrap(), old_node); assert_eq!(f.store.get_certificate(&f.serial).unwrap(), old_cert);
        let certs = f.store.list_certificates("node").unwrap(); assert_eq!(certs.len(), 2);
        let new = certs.iter().find(|c| c.serial != f.serial).unwrap();
        let audit = f.store.list_audit().unwrap(); assert_eq!(audit.len(), 1); let a = &audit[0];
        assert_eq!((&*a.actor, &*a.action, a.target_node.as_deref(), &*a.outcome), ("node", "cert.renew", Some("node"), "ok"));
        let p: serde_json::Value = serde_json::from_str(&a.params_json).unwrap(); assert_eq!(p["old_serial"], f.serial); assert_eq!(p["new_serial"], new.serial); assert_eq!(p["not_after"], new.not_after);
    }
}
#[test]
fn refusals_leave_no_trace() {
    let f = Fixture::new(Role::Node);
    let other = PkiKey::generate().unwrap(); let mut bad = f.key.csr_der().unwrap(); *bad.last_mut().unwrap() ^= 1;
    for (role, csr, expected) in [(Role::Control, f.csr(), Refused::Revoked), (Role::Node, nova_pair::hex(&other.csr_der().unwrap()), Refused::KeyMismatch), (Role::Node, "xyz".into(), Refused::InvalidCsr), (Role::Node, nova_pair::hex(&bad), Refused::InvalidCsr)] {
        let nodes = f.store.list_nodes().unwrap(); let certs = f.store.list_certificates("node").unwrap(); let audit = f.store.list_audit().unwrap();
        assert_eq!(f.call(role, &csr, NOW).unwrap_err(), expected); assert_eq!(f.store.list_nodes().unwrap(), nodes); assert_eq!(f.store.list_certificates("node").unwrap(), certs); assert_eq!(f.store.list_audit().unwrap(), audit);
    }
}
#[test]
fn limit_survives_reopen_and_expires() {
    let f = Fixture::new(Role::Node); let csr = f.csr();
    for _ in 0..5 { f.call(Role::Node, &csr, NOW).unwrap(); }
    assert_eq!(f.call(Role::Node, &csr, NOW).unwrap_err(), Refused::RateLimited);
    let reopened = Store::open(f.dir.path().join("db")).unwrap();
    let call = |now| renew(&reopened, &f.ca, &["core:1".into()], Presented { id: "node", role: Role::Node, serial: &f.serial }, &csr, "nonce", now);
    assert_eq!(call(NOW).unwrap_err(), Refused::RateLimited); call(NOW+86400).unwrap();
}
#[test]
fn foreign_unknown_and_revoked_serials_are_refused_without_changes() {
    let f = Fixture::new(Role::Node);
    let mut other = f.store.get_node("node").unwrap(); other.id = "other".into(); f.store.insert_node(&other).unwrap();
    let mut cert = f.store.get_certificate(&f.serial).unwrap(); cert.serial = "other-serial".into(); cert.node_id = other.id; f.store.insert_certificate(&cert).unwrap();
    let nodes = f.store.list_nodes().unwrap(); let certs = f.store.list_certificates("node").unwrap(); let audit = f.store.list_audit().unwrap();
    for (id, serial) in [("node", "other-serial"), ("node", "unknown"), ("missing", &*f.serial)] {
        assert_eq!(renew(&f.store, &f.ca, &["core:1".into()], Presented { id, role: Role::Node, serial }, &f.csr(), "nonce", NOW).unwrap_err(), Refused::Revoked);
        assert_eq!(f.store.list_nodes().unwrap(), nodes); assert_eq!(f.store.list_certificates("node").unwrap(), certs); assert_eq!(f.store.list_audit().unwrap(), audit);
    }
    f.store.revoke_certificate(&f.serial, NOW, "test").unwrap();
    let old = f.store.list_certificates("node").unwrap();
    assert_eq!(f.call(Role::Node, &f.csr(), NOW).unwrap_err(), Refused::Revoked);
    assert_eq!(f.store.list_certificates("node").unwrap(), old); assert_eq!(f.store.list_audit().unwrap(), audit);
}
#[test]
fn limit_is_per_node() {
    let f = Fixture::new(Role::Node); let csr = f.csr();
    let mut node = f.store.get_node("node").unwrap(); node.id = "other".into(); f.store.insert_node(&node).unwrap();
    let mut cert = f.store.get_certificate(&f.serial).unwrap(); cert.node_id = "other".into(); cert.serial = "other-serial".into(); f.store.insert_certificate(&cert).unwrap();
    for _ in 0..5 { f.call(Role::Node, &csr, NOW).unwrap(); }
    assert_eq!(f.call(Role::Node, &csr, NOW).unwrap_err(), Refused::RateLimited);
    renew(&f.store, &f.ca, &["core:1".into()], Presented { id: "other", role: Role::Node, serial: "other-serial" }, &csr, "nonce", NOW).unwrap();
}
#[test]
fn expired_presented_cert_can_renew_and_both_can_be_revoked() {
    let f = Fixture::new(Role::Node); let later = NOW + 31*86400;
    f.call(Role::Node, &f.csr(), later).unwrap();
    f.store.transaction(|s| { s.set_node_status("node", NodeStatus::Revoked)?; for c in s.list_certificates("node")? { s.revoke_certificate(&c.serial, later, "test")?; } Ok(()) }).unwrap();
    for c in f.store.list_certificates("node").unwrap() { assert_eq!(f.store.cert_status(&c.serial).unwrap(), CertStatus::Revoked); }
    assert_eq!(f.call(Role::Node, &f.csr(), later).unwrap_err(), Refused::Revoked);
}
#[test]
fn insert_and_audit_errors_roll_back() {
    for table in ["certificates", "audit_log"] {
        let f = Fixture::new(Role::Node);
        rusqlite::Connection::open(f.dir.path().join("db")).unwrap().execute_batch(&format!("CREATE TRIGGER fail_renew BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'forced'); END;")).unwrap();
        let nodes = f.store.list_nodes().unwrap(); let certs = f.store.list_certificates("node").unwrap(); let audit = f.store.list_audit().unwrap();
        assert_eq!(f.call(Role::Node, &f.csr(), NOW).unwrap_err(), Refused::Unavailable);
        assert_eq!(f.store.list_nodes().unwrap(), nodes); assert_eq!(f.store.list_certificates("node").unwrap(), certs); assert_eq!(f.store.list_audit().unwrap(), audit);
    }
}
#[test]
fn renew_revoke_race_never_leaves_valid_cert() {
    for _ in 0..30 {
        let f = Fixture::new(Role::Node); let path = f.dir.path().join("db"); let csr = f.csr(); let serial = f.serial.clone();
        std::thread::scope(|scope| {
            let path1 = path.clone(); let ca = &f.ca;
            let renewal = scope.spawn(move || { let s = Store::open(path1).unwrap(); renew(&s, ca, &["core:1".into()], Presented { id: "node", role: Role::Node, serial: &serial }, &csr, "nonce", NOW) });
            let revocation = scope.spawn(move || { let s = Store::open(path).unwrap(); s.transaction(|s| { s.set_node_status("node", NodeStatus::Revoked)?; for c in s.list_certificates("node")? { if c.revoked_at.is_none() { s.revoke_certificate(&c.serial, NOW, "test")?; } } Ok(()) }).unwrap(); });
            let result = renewal.join().unwrap(); assert!(result.is_ok() || result.unwrap_err() == Refused::Revoked); revocation.join().unwrap();
        });
        assert_eq!(f.store.get_node("node").unwrap().status, NodeStatus::Revoked);
        for c in f.store.list_certificates("node").unwrap() { assert_eq!(f.store.cert_status(&c.serial).unwrap(), CertStatus::Revoked); }
    }
}
#[test]
fn revoked_node_is_refused() {
    let f = Fixture::new(Role::Node); f.store.set_node_status("node", NodeStatus::Revoked).unwrap();
    assert_eq!(f.call(Role::Node, &f.csr(), NOW).unwrap_err(), Refused::Revoked);
    assert_eq!(f.store.cert_status(&f.serial).unwrap(), CertStatus::Valid);
}
