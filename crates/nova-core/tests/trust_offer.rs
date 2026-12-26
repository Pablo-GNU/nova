use nova_core::storage::{Certificate, Node, NodeStatus, Role, Store};
use nova_core::daemon::{init, serve::{self, Config, ServeHandle}};
use nova_link::{Dialer, Event, Session};
use nova_pki::{Ca, PkiKey, TrustOffer};
use nova_proto::{Envelope, Hello, Message, TrustUpdateResult};
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

fn node(id: &str, parent: Option<&str>, status: NodeStatus) -> Node {
    Node {
        id: id.into(), display_name: id.into(), parent_id: parent.map(str::to_owned),
        os: "linux".into(), user: "user".into(), host: "host".into(),
        fingerprint: id.into(), role: Role::Node, status, bound_at: 1, last_seen: None,
        client_version: None, inventory_json: None,
    }
}

#[test]
fn confirmations_are_fingerprint_specific_and_exclude_children_and_revoked() {
    let store = Store::open_in_memory().unwrap();
    store.insert_node(&node("parent", None, NodeStatus::Offline)).unwrap();
    store.insert_node(&node("child", Some("parent"), NodeStatus::Offline)).unwrap();
    store.insert_node(&node("revoked", None, NodeStatus::Revoked)).unwrap();
    assert_eq!(store.trust_missing("next").unwrap().len(), 1);
    store.confirm_trust("parent", "next", 10).unwrap();
    assert!(store.trust_confirmed("parent", "next").unwrap());
    assert!(!store.trust_confirmed("parent", "other").unwrap());
    assert!(store.trust_missing("next").unwrap().is_empty());
    assert_eq!(store.trust_missing("other").unwrap().len(), 1);
    store.set_node_status("parent", NodeStatus::Revoked).unwrap();
    assert!(!store.trust_confirmed("parent", "next").unwrap());
    store.delete_node("child").unwrap();
    store.delete_node("parent").unwrap();
    store.insert_node(&node("parent", None, NodeStatus::Offline)).unwrap();
    assert!(!store.trust_confirmed("parent", "next").unwrap());
}

#[test]
fn migrates_schema_19_with_nodes_intact() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("source.db");
    let old = tmp.path().join("old.db");
    let store = Store::open(&source).unwrap();
    store.insert_node(&node("existing", None, NodeStatus::Offline)).unwrap();
    drop(store);
    let db = rusqlite::Connection::open(&source).unwrap();
    let mut statement = db.prepare(
        "SELECT name, sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'
         ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 ELSE 2 END, name"
    ).unwrap();
    let schema = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    let previous = rusqlite::Connection::open(&old).unwrap();
    for (name, sql) in schema {
        if !matches!(name.as_str(), "trust_confirmations" | "trust_confirmation_revoke") {
            previous.execute_batch(&sql).unwrap();
        }
    }
    previous.execute("INSERT INTO nodes (id, display_name, os, user, host, fingerprint, status,
        bound_at) VALUES ('existing', 'existing', 'linux', 'user', 'host', 'existing', 'offline', 1)",
        []).unwrap();
    previous.pragma_update(None, "user_version", 19).unwrap();
    drop(previous);
    let migrated = Store::open(&old).unwrap();
    assert_eq!(migrated.get_node("existing").unwrap().id, "existing");
    assert_eq!(migrated.trust_missing("next").unwrap().len(), 1);
}

struct Fixture {
    _tmp: tempfile::TempDir,
    ca: Ca,
    store: Store,
    server: ServeHandle,
    key: PkiKey,
    cert: Vec<u8>,
    role: Role,
}

impl Fixture {
    async fn new(role: Role, next: u8) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], now()).unwrap();
        let ca = Ca::load(&dir.join("ca")).unwrap();
        if next == 1 {
            Ca::generate_next(now() + 60, &ca).unwrap().save_next(&dir.join("ca")).unwrap();
        } else if next == 2 {
            std::fs::create_dir(dir.join("ca/next")).unwrap();
        }
        let store = Store::open(dir.join("core.db")).unwrap();
        let key = PkiKey::generate().unwrap();
        let pki_role = if role == Role::Control { nova_pki::Role::Control } else {
            nova_pki::Role::Node
        };
        let cert = ca.issue_client(&key.csr_der().unwrap(), "peer", pki_role, now()).unwrap();
        let mut peer = node("peer", None, NodeStatus::Offline);
        peer.role = role;
        peer.fingerprint = key.spki_fingerprint();
        store.insert_node(&peer).unwrap();
        store.insert_certificate(&Certificate {
            serial: cert.serial.clone(), node_id: "peer".into(), role,
            fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now()),
            not_before: cert.not_before, not_after: cert.not_after,
            revoked_at: None, revoke_reason: None,
        }).unwrap();
        let server = serve::start_with_hello_policy(
            Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
            None, None, Duration::from_secs(60), Duration::from_secs(3),
            nova_link::HelloPolicy::default(),
        ).await.unwrap();
        Self { _tmp: tmp, ca, store, server, key, cert: cert.der, role }
    }

    async fn dial(&self, minor: u64) -> Session {
        let tls = nova_pki::client_config(self.ca.cert_der(), vec![self.cert.clone().into()],
            &self.key).unwrap();
        let dial = Dialer::new(self.server.local_addr.to_string(), "127.0.0.1",
            Arc::new(tls), nova_link::Config::new("peer"));
        let control = self.role == Role::Control;
        let hello = Hello {
            node_id: "peer".into(), client_version: "1".into(), protocol_version: 1,
            os: "linux".into(), child_nodes: vec![], protocol_minor: minor,
            app: control.then(|| "control".into()),
            capabilities: control.then(|| nova_proto::Capabilities {
                audio_out: Some(Default::default()), ..Default::default()
            }),
        };
        dial.connect(&hello, Some(1)).await.unwrap().0
    }
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

async fn offer(session: &mut Session) -> Option<TrustOffer> {
    tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            if let Event::Message(e) = session.next().await.unwrap() {
                if let Message::TrustUpdate(update) = e.message {
                    return TrustOffer { next_ca: unhex(&update.next_ca),
                        signature: unhex(&update.signature) };
                }
            }
        }
    }).await.ok()
}

async fn result(session: &mut Session, fingerprint: String, ok: bool) {
    session.send(&Envelope::new("trust-result", "peer", None,
        Message::TrustUpdateResult(TrustUpdateResult { fingerprint, ok, reason: None })))
        .await.unwrap();
}

#[tokio::test]
async fn sessions_offer_until_confirmed_for_both_roles() {
    for role in [Role::Node, Role::Control] {
        let f = Fixture::new(role, 1).await;
        let mut s = f.dial(17).await;
        let first = offer(&mut s).await.expect("offer");
        nova_pki::verify_offer(f.ca.cert_der(), &first, now()).unwrap();
        let fingerprint = nova_pki::sha384_hex(&first.next_ca);
        result(&mut s, fingerprint.clone(), false).await;
        drop(s);
        let mut s = f.dial(17).await;
        assert!(offer(&mut s).await.is_some());
        result(&mut s, "0".repeat(96), true).await;
        drop(s);
        let mut s = f.dial(17).await;
        assert!(offer(&mut s).await.is_some());
        result(&mut s, fingerprint.clone(), true).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            while !f.store.trust_confirmed("peer", &fingerprint).unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert!(f.store.trust_missing(&fingerprint).unwrap().is_empty());
        assert_eq!(f.store.list_audit().unwrap().iter()
            .filter(|entry| entry.action == "trust.confirmed").count(), 1);
        drop(s);
        let mut s = f.dial(17).await;
        assert!(offer(&mut s).await.is_none());
        f.server.shutdown().await;
    }
}

#[tokio::test]
async fn unsupported_absent_or_damaged_next_sends_no_offer() {
    for role in [Role::Node, Role::Control] {
        for (next, minor) in [(1, 16), (0, 17), (2, 17)] {
            let f = Fixture::new(role, next).await;
            let mut s = f.dial(minor).await;
            assert!(offer(&mut s).await.is_none());
            f.server.shutdown().await;
        }
    }
}
