use nova_core::{daemon::{init, serve::{self, Config, ServeHandle}}, storage::{Certificate, Node, NodeStatus, Role, Store}};
use nova_link::{Dialer, Event, Session};
use nova_pki::{Ca, PkiKey};
use nova_proto::{CertRenew, CertRenewReason, ControlAttentionList, Envelope, Hello, Message};
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};

fn now() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 }

struct Identity { id: String, role: Role, key: PkiKey, cert: Vec<u8> }
struct Fixture { _tmp: tempfile::TempDir, dir: std::path::PathBuf, ca: Ca, store: Store, server: ServeHandle }
impl Fixture {
    async fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], now()).unwrap();
        let ca = Ca::load(&dir.join("ca")).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        let server = serve::start_with_hello_policy(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }, None, None, Duration::from_secs(60), Duration::from_secs(3), nova_link::HelloPolicy { heartbeat_interval_secs: Some(1), ..Default::default() }).await.unwrap();
        Self { _tmp: tmp, dir, ca, store, server }
    }
    fn enroll(&self, id: &str, role: Role) -> Identity {
        let key = PkiKey::generate().unwrap();
        let pki_role = if role == Role::Control { nova_pki::Role::Control } else { nova_pki::Role::Node };
        let cert = self.ca.issue_client(&key.csr_der().unwrap(), id, pki_role, now()).unwrap();
        self.store.insert_node(&Node { id: id.into(), display_name: id.into(), parent_id: None, os: "linux".into(), user: "u".into(), host: "h".into(), fingerprint: key.spki_fingerprint(), role, status: NodeStatus::Offline, bound_at: now(), last_seen: None, client_version: None, inventory_json: None }).unwrap();
        self.store.insert_certificate(&Certificate { serial: cert.serial.clone(), node_id: id.into(), role, fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now()), not_before: cert.not_before, not_after: cert.not_after, revoked_at: None, revoke_reason: None }).unwrap();
        Identity { id: id.into(), role, key, cert: cert.der }
    }
    async fn dial(&self, who: &Identity, cert: &[u8], minor: u64) -> Result<Session, nova_link::LinkError> {
        let tls = nova_pki::client_config(self.ca.cert_der(), vec![cert.to_vec().into()], &who.key).unwrap();
        let dial = Dialer::new(self.server.local_addr.to_string(), "127.0.0.1", Arc::new(tls), nova_link::Config::new(&who.id));
        let control = who.role == Role::Control;
        let hello = Hello { node_id: who.id.clone(), client_version: "1".into(), protocol_version: 1, os: "linux".into(), child_nodes: vec![], protocol_minor: minor, app: control.then(|| "control".into()), capabilities: control.then(|| nova_proto::Capabilities { audio_out: Some(Default::default()), ..Default::default() }) };
        dial.connect(&hello, Some(1)).await.map(|(session, _)| session)
    }
}
fn renew(who: &Identity, id: &str, envelope_node: &str) -> Envelope {
    Envelope::new(id, envelope_node, None, Message::CertRenew(CertRenew { csr: nova_pair::hex(&who.key.csr_der().unwrap()), nonce: "nonce".into() }))
}
async fn ask(session: &mut Session, envelope: Envelope) -> Envelope {
    let id = envelope.id.clone();
    session.send(&envelope).await.unwrap();
    loop { if let Event::Message(e) = session.next().await.unwrap() { if e.r#ref.as_deref() == Some(&id) { return e; } } }
}
fn bundle(reply: Envelope, id: &str, role: &str) -> Vec<u8> {
    let Message::CertRenewResult(result) = reply.message else { panic!("expected renewal result") };
    assert!(result.reason.is_none());
    let signed: nova_pair::SignedBundle = serde_json::from_str(result.bundle.as_ref().unwrap()).unwrap();
    let bundle: nova_pair::Bundle = serde_json::from_slice(&signed.bundle).unwrap();
    assert_eq!(bundle.node_id, id); assert_eq!(bundle.role, role); assert_eq!(bundle.nonce, "nonce");
    (0..bundle.client_cert.len()).step_by(2).map(|i| u8::from_str_radix(&bundle.client_cert[i..i+2], 16).unwrap()).collect()
}

#[tokio::test]
async fn node_renewal_keeps_old_and_new_certificates() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let f = Fixture::new().await; let node = f.enroll("node", Role::Node);
        let mut s = f.dial(&node, &node.cert, 12).await.unwrap();
        let new = bundle(ask(&mut s, renew(&node, "renew-1", "node")).await, "node", "node");
        assert_eq!(f.store.count_renewals_since("node", now()-86400).unwrap(), 1);
        for cert in [&new, &node.cert] { f.dial(&node, cert, 12).await.unwrap(); }
        f.server.shutdown().await;
    }).await.expect("node renewal timed out");
}

#[tokio::test]
async fn invalid_csrs_issue_nothing() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let f = Fixture::new().await; let node = f.enroll("node", Role::Node); let mut s = f.dial(&node, &node.cert, 12).await.unwrap();
        bundle(ask(&mut s, renew(&node, "valid", "node")).await, "node", "node");
        for (id, csr, expected) in [("bad", "00".to_string(), CertRenewReason::InvalidCsr), ("wrong", nova_pair::hex(&PkiKey::generate().unwrap().csr_der().unwrap()), CertRenewReason::KeyMismatch)] {
            let reply = ask(&mut s, Envelope::new(id, "node", None, Message::CertRenew(CertRenew { csr, nonce: "nonce".into() }))).await;
            assert!(matches!(reply.message, Message::CertRenewResult(r) if r.bundle.is_none() && r.reason == Some(expected)));
            assert_eq!(f.store.count_renewals_since("node", now()-86400).unwrap(), 1);
            assert_eq!(f.store.list_certificates("node").unwrap().len(), 2);
        }
        f.server.shutdown().await;
    }).await.expect("invalid CSR test timed out");
}

#[tokio::test]
async fn renewal_is_limited_to_five() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let f = Fixture::new().await; let node = f.enroll("node", Role::Node); let mut s = f.dial(&node, &node.cert, 12).await.unwrap();
        for n in 1..=6 { let reply = ask(&mut s, renew(&node, &format!("renew-{n}"), "node")).await;
            let Message::CertRenewResult(r) = reply.message else { panic!("expected renewal result") };
            if n == 6 { assert_eq!(r.reason, Some(CertRenewReason::RateLimited)); assert!(r.bundle.is_none()); } else { assert!(r.bundle.is_some()); assert!(r.reason.is_none()); }
        }
        assert_eq!(f.store.count_renewals_since("node", now()-86400).unwrap(), 5);
        assert_eq!(f.store.list_certificates("node").unwrap().len(), 6);
        f.server.shutdown().await;
    }).await.expect("rate limit timed out");
}

#[tokio::test]
async fn control_renewal_and_continuity() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let f = Fixture::new().await; let c = f.enroll("control", Role::Control); let mut s = f.dial(&c, &c.cert, 12).await.unwrap();
        let new = bundle(ask(&mut s, renew(&c, "renew", "control")).await, "control", "control");
        let reply = ask(&mut s, Envelope::new("alive", "control", None, Message::ControlAttentionList(ControlAttentionList { all: None }))).await;
        assert!(matches!(reply.message, Message::ControlAttentionListResult(_)));
        for cert in [&new, &c.cert] { f.dial(&c, cert, 12).await.unwrap(); }
        f.server.shutdown().await;
    }).await.expect("control renewal timed out");
}

#[tokio::test]
async fn forged_identity_issues_nothing_and_session_survives() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let f = Fixture::new().await; let node = f.enroll("node", Role::Node); let _other = f.enroll("other", Role::Node); let mut s = f.dial(&node, &node.cert, 12).await.unwrap();
        s.send(&renew(&node, "forged", "other")).await.unwrap();
        let reply = ask(&mut s, renew(&node, "correct", "node")).await;
        bundle(reply, "node", "node");
        for id in ["node", "other"] { assert_eq!(f.store.count_renewals_since(id, now()-86400).unwrap(), i64::from(id == "node")); assert_eq!(f.store.list_certificates(id).unwrap().len(), if id == "node" { 2 } else { 1 }); }
        assert_eq!(f.store.list_audit().unwrap().iter().filter(|a| a.action == "cert.renew").count(), 1);
        f.server.shutdown().await;
    }).await.expect("forged identity test timed out");
}

#[tokio::test]
async fn revoke_disconnects_and_rejects_both_certificates() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    tokio::time::timeout(Duration::from_secs(10), async {
        let f = Fixture::new().await; let node = f.enroll("node", Role::Node); let mut s = f.dial(&node, &node.cert, 12).await.unwrap();
        let new = bundle(ask(&mut s, renew(&node, "renew", "node")).await, "node", "node");
        let mut sock = tokio::net::UnixStream::connect(f.dir.join("operator.sock")).await.unwrap();
        sock.write_all(b"{\"id\":1,\"op\":\"node.revoke\",\"node_id\":\"node\"}\n").await.unwrap();
        let mut line = String::new(); BufReader::new(sock).read_line(&mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        loop { match s.next().await { Err(_) | Ok(Event::Offline) => break, _ => {} } }
        for cert in [&new, &node.cert] { assert!(f.dial(&node, cert, 12).await.is_err()); }
        f.server.shutdown().await;
    }).await.expect("revocation timed out");
}

#[tokio::test]
async fn node_remains_online_after_renewal() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let f = Fixture::new().await; let node = f.enroll("node", Role::Node); let mut s = f.dial(&node, &node.cert, 12).await.unwrap();
        bundle(ask(&mut s, renew(&node, "renew", "node")).await, "node", "node");
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(f.store.get_node("node").unwrap().status, NodeStatus::Online);
        f.server.shutdown().await;
    }).await.expect("node continuity timed out");
}

async fn assert_minor_11_unsupported(id: &str, role: Role) {
    tokio::time::timeout(Duration::from_secs(10), async {
        let f = Fixture::new().await;
        let who = f.enroll(id, role); let mut s = f.dial(&who, &who.cert, 11).await.unwrap();
        let reply = ask(&mut s, renew(&who, "minor-11", id)).await;
        assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, .. })));
        assert_eq!(f.store.count_renewals_since(id, now()-86400).unwrap(), 0);
        assert_eq!(f.store.list_certificates(id).unwrap().len(), 1);
        f.server.shutdown().await;
    }).await.expect("minor gate timed out");
}
#[tokio::test]
async fn minor_11_node_is_unsupported() { assert_minor_11_unsupported("node", Role::Node).await; }
#[tokio::test]
async fn minor_11_control_is_unsupported() { assert_minor_11_unsupported("control", Role::Control).await; }

#[tokio::test]
async fn rate_limit_survives_restart() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut f = Fixture::new().await;
        let node = f.enroll("node", Role::Node);
        let mut s = f.dial(&node, &node.cert, 12).await.unwrap();
        for n in 0..5 { bundle(ask(&mut s, renew(&node, &format!("before-{n}"), "node")).await, "node", "node"); }
        drop(s);
        f.server.shutdown().await;
        f.server = serve::start_with_hello_policy(Config { state_dir: f.dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }, None, None, Duration::from_secs(60), Duration::from_secs(3), nova_link::HelloPolicy { heartbeat_interval_secs: Some(1), ..Default::default() }).await.unwrap();
        let mut s = f.dial(&node, &node.cert, 12).await.unwrap();
        let reply = ask(&mut s, renew(&node, "after-restart", "node")).await;
        assert!(matches!(reply.message, Message::CertRenewResult(r) if r.bundle.is_none() && r.reason == Some(CertRenewReason::RateLimited)));
        assert_eq!(f.store.count_renewals_since("node", now()-86400).unwrap(), 5);
        assert_eq!(f.store.list_certificates("node").unwrap().len(), 6);
        f.server.shutdown().await;
    }).await.expect("restart rate limit timed out");
}

#[tokio::test]
async fn minor_11_back_to_back_renewals_are_unsupported() {
    for (id, role) in [("node", Role::Node), ("control", Role::Control)] {
        tokio::time::timeout(Duration::from_secs(10), async {
            let f = Fixture::new().await;
            let who = f.enroll(id, role);
            let mut s = f.dial(&who, &who.cert, 11).await.unwrap();
            s.send(&renew(&who, "first", id)).await.unwrap();
            s.send(&renew(&who, "second", id)).await.unwrap();
            let mut refs = std::collections::HashSet::new();
            while refs.len() < 2 {
                if let Event::Message(reply) = s.next().await.unwrap() {
                    if let Some(reference) = reply.r#ref {
                        if reference == "first" || reference == "second" {
                            assert!(matches!(reply.message, Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Unsupported, .. })), "{:?}", reply.message);
                            refs.insert(reference);
                        }
                    }
                }
            }
            assert_eq!(f.store.count_renewals_since(id, now()-86400).unwrap(), 0);
            assert_eq!(f.store.list_certificates(id).unwrap().len(), 1);
            f.server.shutdown().await;
        }).await.expect("minor gate timed out");
    }
}
