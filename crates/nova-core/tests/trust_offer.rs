use nova_core::storage::{Certificate, Node, NodeStatus, Role, Store};
use nova_core::daemon::{init, serve::{self, Config, ServeHandle}};
use nova_link::{Dialer, Event, Session};
use nova_pki::{Ca, PkiKey, TrustOffer};
use nova_proto::{Envelope, Hello, Message, TrustUpdateResult};
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};

struct Mdns;
impl nova_pair::Announcer for Mdns {
    fn announce(&self, _: &nova_pair::Announcement) -> std::io::Result<()> { Ok(()) }
    fn withdraw(&self) {}
}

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
        if !matches!(name.as_str(), "trust_confirmations" | "trust_confirmation_revoke"
            | "push_subscriptions" | "push_subscription_revoke"
            | "pwa_sessions" | "pwa_session_revoke") {
            previous.execute_batch(&sql).unwrap();
        }
    }
    previous.execute_batch("DROP TABLE pending_skill_proposals; DROP TABLE repeated_requests; ALTER TABLE scheduled_tasks DROP COLUMN voice_targets_json; DROP TABLE voice_groups; ALTER TABLE attention DROP COLUMN question_json;").unwrap();
    previous.execute("INSERT INTO nodes (id, display_name, os, user, host, fingerprint, status,
        bound_at) VALUES ('existing', 'existing', 'linux', 'user', 'host', 'existing', 'offline', 1)",
        []).unwrap();
    previous.pragma_update(None, "user_version", 19).unwrap();
    drop(previous);
    let migrated = Store::open(&old).unwrap();
    assert_eq!(migrated.get_node("existing").unwrap().id, "existing");
    assert_eq!(migrated.trust_missing("next").unwrap().len(), 1);
    assert_eq!(migrated.schema_version().unwrap(), nova_core::storage::SCHEMA_VERSION);
    drop(migrated);
    assert_eq!(Store::open(&old).unwrap().get_node("existing").unwrap().id, "existing");
}

#[test]
fn interrupted_schema_20_migration_rolls_back() {
    const CHILD: &str = "NOVA_TEST_MIGRATION_CHILD";
    if let Some(path) = std::env::var_os(CHILD) {
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch("BEGIN IMMEDIATE;
            CREATE TABLE trust_confirmations (
                node_id TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
                fingerprint TEXT NOT NULL, confirmed_at INTEGER NOT NULL
            );").unwrap();
        std::process::exit(73);
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("core.db");
    let store = Store::open(&path).unwrap();
    store.insert_node(&node("maple", None, NodeStatus::Offline)).unwrap();
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP TABLE pending_skill_proposals; DROP TABLE repeated_requests; ALTER TABLE scheduled_tasks DROP COLUMN voice_targets_json; DROP TABLE voice_groups; ALTER TABLE attention DROP COLUMN question_json;\
        DROP TRIGGER pwa_session_revoke; DROP TABLE pwa_sessions;\
        DROP TRIGGER push_subscription_revoke; DROP TABLE push_subscriptions;\
        DROP TRIGGER trust_confirmation_revoke; DROP TABLE trust_confirmations;\
        PRAGMA user_version=19;").unwrap();
    drop(db);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "interrupted_schema_20_migration_rolls_back"])
        .env(CHILD, &path)
        .status().unwrap();
    assert_eq!(status.code(), Some(73));
    let db = rusqlite::Connection::open(&path).unwrap();
    let version: u32 = db.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, 19);
    let count: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name='trust_confirmations'", [], |r| r.get(0),
    ).unwrap();
    assert_eq!(count, 0);
    drop(db);
    let migrated = Store::open(&path).unwrap();
    assert_eq!(migrated.schema_version().unwrap(), nova_core::storage::SCHEMA_VERSION);
    assert_eq!(migrated.get_node("maple").unwrap().id, "maple");
    drop(migrated);
    assert!(Store::open(&path).is_ok());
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
            std::fs::write(dir.join("ca/next/ca.key"), b"incomplete").unwrap();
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
        assert!(offer(&mut s).await.is_some());
        f.server.shutdown().await;
    }
}

#[cfg(unix)]
async fn real_node_session(check_tls: bool) {
    use nova_pair::{App, Bundle, ClientInfo, PairingClient};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("core");
    let client_dir = tmp.path().join("client");
    init::init(&state, &["127.0.0.1".into()], now()).unwrap();
    let ca = Ca::load(&state.join("ca")).unwrap();
    let next = Ca::generate_next(now() + 60, &ca).unwrap();
    next.save_next(&state.join("ca")).unwrap();
    let fingerprint = nova_pki::sha384_hex(next.cert_der());
    let store = Store::open(state.join("core.db")).unwrap();
    let server = serve::start_with_hello_policy(
        Config { state_dir: state.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        None, None, Duration::from_secs(60), Duration::from_secs(3),
        nova_link::HelloPolicy::default(),
    ).await.unwrap();
    let client = PairingClient::open(&client_dir, App::Client, ClientInfo {
        name: "peer".into(), os: "test".into(), user: "test".into(),
    }).unwrap();
    let listener = client.start(Arc::new(Mdns), "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let mut contact = nova_pair::connect(&listener.endpoint.to_string(), None).await.unwrap();
    let csr = contact.fetch_csr().await.unwrap();
    let cert = ca.issue_client(&csr, "peer", App::Client.role(), now()).unwrap();
    let bundle = Bundle {
        node_id: "peer".into(), role: "node".into(), nonce: contact.hello.nonce.clone(),
        core_addrs: vec![server.local_addr.to_string()], ca_cert: nova_pair::hex(ca.cert_der()),
        client_cert: nova_pair::hex(&cert.der),
    };
    contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
    listener.wait().await;
    let initial_credentials = client.bound_credentials().unwrap().unwrap();
    let key = initial_credentials.key.clone();
    let mut peer = node("peer", None, NodeStatus::Offline);
    peer.fingerprint = key.spki_fingerprint();
    store.insert_node(&peer).unwrap();
    store.insert_certificate(&Certificate {
        serial: cert.serial, node_id: "peer".into(), role: Role::Node,
        fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now()),
        not_before: cert.not_before, not_after: cert.not_after,
        revoked_at: None, revoke_reason: None,
    }).unwrap();
    let mut original = Vec::new();
    for round in 0..3 {
        if round == 2 {
            std::fs::remove_file(client_dir.join("trust.json")).unwrap();
        }
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = client.clone();
        let dir = client_dir.clone();
        let task = tokio::spawn(async move {
            nova_client::run::pair_then_serve_with_state_dir(
                client, "127.0.0.1:0".parse().unwrap(), Arc::new(Mdns),
                async {
                    let _ = stopped.await;
                }, None, &dir,
            ).await
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !store.trust_confirmed("peer", &fingerprint).unwrap()
                || !client_dir.join("trust.json").exists()
                || store.get_node("peer").unwrap().status != NodeStatus::Online
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        assert!(client_dir.join("trust.json").exists());
        assert!(store.trust_missing(&fingerprint).unwrap().is_empty());
        if round == 0 {
            original = std::fs::read(client_dir.join("trust.json")).unwrap();
        }
        if round >= 1 {
            let mut socket = tokio::net::UnixStream::connect(state.join("operator.sock"))
                .await.unwrap();
            socket.write_all(
                b"{\"id\":1,\"op\":\"inventory\",\"node\":\"peer\",\"refresh\":true}\n",
            ).await.unwrap();
            let mut line = String::new();
            tokio::time::timeout(
                Duration::from_secs(10), BufReader::new(socket).read_line(&mut line),
            ).await.unwrap().unwrap();
            let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["ok"], true, "{reply}");
            if round == 1 {
                assert_eq!(std::fs::read(client_dir.join("trust.json")).unwrap(), original);
            }
            assert_eq!(store.list_audit().unwrap().iter()
                .filter(|entry| entry.action == "trust.confirmed").count(), 1);
        }
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while store.get_node("peer").unwrap().status != NodeStatus::Offline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
    }
    server.shutdown().await;
    if check_tls {
        let third = Ca::generate(now() - 86400).unwrap();
        for (authority, before_offer, expected) in [
            (&next, true, false),
            (&next, false, true),
            (&ca, false, true),
            (&third, false, false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let key = PkiKey::generate().unwrap();
            let leaf = authority.issue_server(&["127.0.0.1".into()], &key, now()).unwrap();
            let roots = [ca.cert_der(), next.cert_der()];
            let tls = nova_pki::server_config_with(&roots, vec![leaf.der.into()], &key, None)
                .unwrap();
            let acceptor = nova_link::Acceptor::with_trust(
                tls, roots.iter().map(|ca| ca.to_vec()).collect(),
                nova_link::Config::new("core"), Arc::new(|_| nova_link::CertStatus::Valid),
                Arc::new(now),
            );
            let mut credentials = client.bound_credentials().unwrap().unwrap();
            if before_offer {
                credentials.ca_certs = initial_credentials.ca_certs.clone();
            }
            credentials.core_addrs = vec![listener.local_addr().unwrap().to_string()];
            let dialer = nova_client::run::dialers_for_renewal(
                &credentials, &nova_link::Config::new("peer"),
            ).unwrap().remove(0);
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                if let Ok(mut session) = acceptor.accept(socket).await {
                    session.serve_hello(&nova_link::HelloPolicy::default()).await.unwrap();
                }
            });
            let hello = Hello {
                node_id: "peer".into(), client_version: "1".into(), protocol_version: 1,
                os: "test".into(), child_nodes: vec![], protocol_minor: 17,
                app: Some("client".into()), capabilities: None,
            };
            let result = tokio::time::timeout(Duration::from_secs(10),
                dialer.connect(&hello, Some(1))).await.unwrap();
            assert_eq!(result.is_ok(), expected, "unexpected TLS result: {:?}", result.err());
            server.await.unwrap();
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn node_client_stores_offer_and_recovers_after_loss() {
    real_node_session(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn node_client_accepts_both_authorities() {
    real_node_session(true).await;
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
