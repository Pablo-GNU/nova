use nova_core::{daemon::{init, server_cert}, pairing::PwaDevices, storage::Store};
use nova_pair::{App, ClientInfo, PairingClient, State};
use std::sync::Mutex;

#[test]
fn pair_creates_bound_control_and_session() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&state, &["127.0.0.1".into()], now).unwrap();
    let leaf = server_cert::load(&state).unwrap().der;
    let store = Mutex::new(Store::open(state.join("core.db")).unwrap());
    let devices = PwaDevices::new(&state).unwrap();
    let paired = devices.pair(&store, &leaf, &["127.0.0.1:1234".into()], " Phone ", now)
        .unwrap();
    assert!(paired.node_id.starts_with("pwa-"));
    assert_eq!(paired.node_id.len(), 12);
    let db = store.lock().unwrap();
    let node = db.get_node(&paired.node_id).unwrap();
    assert_eq!(
        (node.display_name.as_str(), node.os.as_str(), node.user.as_str(), node.host.as_str()),
        ("Phone", "ios", "pwa", "Phone")
    );
    assert_eq!(node.role, nova_core::storage::Role::Control);
    assert_eq!(db.get_setting(&format!("approvals.device.{}", paired.node_id)).unwrap().as_deref(),
        Some("0"));
    assert_eq!(db.list_certificates(&paired.node_id).unwrap().len(), 1);
    assert_eq!(db.list_audit().unwrap().last().unwrap().action, "pwa.pair");
    drop(db);
    let client = PairingClient::open(&state.join("pwa/devices").join(&paired.node_id),
        App::Control, ClientInfo { name: "Phone".into(), os: "ios".into(), user: "pwa".into() })
        .unwrap();
    assert_eq!(client.state(), State::Bound);
    assert_eq!(client.bound_credentials().unwrap().unwrap().node_id, paired.node_id);
    let token = paired.session.to_string();
    assert_eq!(token.len(), 43);
    use sha2::{Digest, Sha256};
    let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    assert_eq!(store.lock().unwrap().find_pwa_session(&hash).unwrap().unwrap().0,
        paired.node_id);
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        let dir = state.join("pwa/devices").join(&paired.node_id);
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(dir.join("identity.pem")).unwrap().permissions().mode()
            & 0o777, 0o600);
    }
}

#[tokio::test]
async fn paired_credentials_connect_to_running_core() {
    use nova_core::daemon::serve::{self, Config};
    use nova_link::Dialer;
    use std::{sync::Arc, time::Duration};
    let (_tmp, state, store, leaf, now) = setup();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: state.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_secs(60),
    ).await.unwrap();
    let devices = PwaDevices::new(&state).unwrap();
    let paired = devices.pair(&store, &leaf, &[server.local_addr.to_string()], "phone", now)
        .unwrap();
    let client = PairingClient::open(&state.join("pwa/devices").join(&paired.node_id),
        App::Control, ClientInfo { name: "phone".into(), os: "ios".into(), user: "pwa".into() })
        .unwrap();
    let credentials = client.bound_credentials().unwrap().unwrap();
    let tls = nova_pki::client_config(&credentials.ca_cert_der,
        credentials.client_cert_chain.iter().cloned().map(Into::into).collect(),
        &credentials.key).unwrap();
    let dialer = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls),
        nova_link::Config::new(&paired.node_id));
    let hello = nova_proto::Hello {
        node_id: paired.node_id.clone(), client_version: "test".into(), protocol_version: 1,
        protocol_minor: 17, os: "ios".into(), child_nodes: vec![], app: Some("control".into()),
        capabilities: Some(nova_proto::Capabilities {
            audio_out: Some(Default::default()), ..Default::default()
        }),
    };
    assert!(dialer.connect(&hello, Some(1)).await.is_ok());
    server.shutdown().await;
}

fn setup() -> (tempfile::TempDir, std::path::PathBuf, Mutex<Store>, Vec<u8>, i64) {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&state, &["127.0.0.1".into()], now).unwrap();
    let leaf = server_cert::load(&state).unwrap().der;
    let store = Mutex::new(Store::open(state.join("core.db")).unwrap());
    (tmp, state, store, leaf, now)
}

#[test]
fn pairing_rejects_invalid_names_without_side_effects() {
    let (_tmp, state, store, leaf, now) = setup();
    let devices = PwaDevices::new(&state).unwrap();
    for name in ["", "  ", "x\ny", "x\u{202e}y", &"x".repeat(41)] {
        assert!(devices.pair(&store, &leaf, &["127.0.0.1:1234".into()], name, now).is_err());
    }
    assert!(store.lock().unwrap().list_nodes().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(state.join("pwa/devices")).unwrap().count(), 0);
}

#[test]
fn pairing_rolls_back_every_database_stage() {
    for table in ["nodes", "certificates", "settings", "pwa_sessions", "audit_log"] {
        let (_tmp, state, store, leaf, now) = setup();
        let devices = PwaDevices::new(&state).unwrap();
        let db = rusqlite::Connection::open(state.join("core.db")).unwrap();
        let trigger = format!("CREATE TRIGGER reject_pwa BEFORE INSERT ON {table} \
            BEGIN SELECT RAISE(FAIL, 'injected'); END;");
        db.execute_batch(&trigger).unwrap();
        drop(db);
        assert!(devices.pair(&store, &leaf, &["127.0.0.1:1234".into()], "phone", now)
            .is_err(), "{table}");
        let db = store.lock().unwrap();
        assert!(db.list_nodes().unwrap().is_empty(), "{table}");
        drop(db);
        assert_eq!(std::fs::read_dir(state.join("pwa/devices")).unwrap().count(), 0, "{table}");
    }
}

#[test]
fn busy_issuer_leaves_nothing() {
    let (_tmp, state, store, leaf, now) = setup();
    let devices = PwaDevices::new(&state).unwrap();
    let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
        .open(state.join("server/renew.lock")).unwrap();
    lock.lock().unwrap();
    let error = devices.pair(&store, &leaf, &["127.0.0.1:1234".into()], "phone", now).unwrap_err();
    assert!(format!("{error:?}").contains("Busy"));
    assert!(store.lock().unwrap().list_nodes().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(state.join("pwa/devices")).unwrap().count(), 0);
}

#[test]
fn concurrent_pairs_get_distinct_identities() {
    use std::sync::{Arc, Barrier};
    let (_tmp, state, store, leaf, now) = setup();
    let store = Arc::new(store);
    let devices = Arc::new(PwaDevices::new(&state).unwrap());
    let barrier = Arc::new(Barrier::new(2));
    let threads: Vec<_> = (0..2).map(|_| {
        let devices = Arc::clone(&devices);
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        let leaf = leaf.clone();
        std::thread::spawn(move || {
            barrier.wait();
            devices.pair(&store, &leaf, &["127.0.0.1:1234".into()], "phone", now).unwrap()
        })
    }).collect();
    let pairs: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_ne!(pairs[0].node_id, pairs[1].node_id);
    assert_ne!(pairs[0].session.to_string(), pairs[1].session.to_string());
    assert_eq!(store.lock().unwrap().list_nodes().unwrap().len(), 2);
}

#[cfg(unix)]
#[test]
fn replacing_device_root_with_symlink_never_writes_through_it() {
    use std::os::unix::fs::symlink;
    let (_tmp, state, store, leaf, now) = setup();
    let devices = PwaDevices::new(&state).unwrap();
    let root = state.join("pwa/devices");
    let outside = state.join("other");
    std::fs::create_dir(&outside).unwrap();
    std::fs::rename(&root, state.join("pwa/old-devices")).unwrap();
    symlink(&outside, &root).unwrap();
    let result = devices.pair(&store, &leaf, &["127.0.0.1:1234".into()], "phone", now);
    assert!(result.is_err());
    assert_eq!(std::fs::read_dir(outside).unwrap().count(), 0);
    assert!(store.lock().unwrap().list_nodes().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn remove_and_sweep_refuse_symlinks_and_remove_inactive() {
    use std::os::unix::fs::symlink;
    let (_tmp, state, store, leaf, now) = setup();
    let devices = PwaDevices::new(&state).unwrap();
    let paired = devices.pair(&store, &leaf, &["127.0.0.1:1234".into()], "phone", now).unwrap();
    let root = state.join("pwa/devices");
    let outside = state.join("untouched");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("identity.pem"), b"untouched").unwrap();
    symlink(&outside, root.join("pwa-12345678")).unwrap();
    assert!(devices.remove("../untouched").is_err());
    assert!(devices.remove("pwa-12345678").is_err());
    assert_eq!(std::fs::read(outside.join("identity.pem")).unwrap(), b"untouched");
    assert_eq!(devices.sweep(&store), 0);
    store.lock().unwrap().set_node_status(&paired.node_id,
        nova_core::storage::NodeStatus::Revoked).unwrap();
    assert_eq!(devices.sweep(&store), 1);
    assert!(!root.join(&paired.node_id).exists());
    assert_eq!(std::fs::read(outside.join("identity.pem")).unwrap(), b"untouched");
}
