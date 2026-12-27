use nova_core::daemon::{init, server_cert, serve::{self, Config}};
use std::{sync::{Arc, atomic::{AtomicI64, Ordering}}, time::Duration};

#[tokio::test]
async fn clients_accept_future_clock_renewals_after_clock_correction() {
    let now = chrono::Utc::now().timestamp();
    for days in [335, 9 * 365] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let old = server_cert::load(&dir).unwrap();
        assert!(matches!(
            server_cert::renew_if_due(&dir, &old, now + days * 86_400).unwrap(),
            server_cert::Outcome::Renewed(_)
        ));
        let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
        let key = nova_pki::PkiKey::generate().unwrap();
        let cert = ca.issue_client(&key.csr_der().unwrap(), "control", nova_pki::Role::Control, now)
            .unwrap();
        let tls = Arc::new(nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key)
            .unwrap());
        let server = serve::start_with_server_cert_clock(
            Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() },
            Arc::new(move || now), Duration::from_secs(60),
        ).await.unwrap();
        let tcp = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
        let name = rustls_pki_types::ServerName::try_from("127.0.0.1").unwrap();
        tokio_rustls::TlsConnector::from(tls).connect(name, tcp).await.unwrap();
        server.shutdown().await;
    }
}

#[tokio::test]
async fn startup_renews_a_near_expiry_server_certificate() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 340 * 86_400).unwrap();
    let old = server_cert::load(&dir).unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now),
        Duration::from_secs(60),
    ).await.unwrap();
    let new = server_cert::load(&dir).unwrap();
    assert_ne!(old.der, new.der);
    assert!(new.not_after > old.not_after);
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let key = nova_pki::PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "control", nova_pki::Role::Control, now)
        .unwrap();
    let config = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let tcp = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let name = rustls_pki_types::ServerName::try_from("127.0.0.1").unwrap();
    let tls = connector.connect(name, tcp).await.unwrap();
    let chain = tls.get_ref().1.peer_certificates().unwrap();
    assert_eq!(chain[0].as_ref(), new.der);
    let store = nova_core::storage::Store::open(dir.join("core.db")).unwrap();
    let audit = store.list_audit().unwrap();
    let entry = audit.iter().find(|entry| entry.action == "cert.server.reissue").unwrap();
    assert_eq!(entry.actor, "core");
    let params: serde_json::Value = serde_json::from_str(&entry.params_json).unwrap();
    assert_eq!(params["not_after"], new.not_after);
    server.shutdown().await;
}

#[tokio::test]
async fn live_renewal_changes_new_handshakes_without_interrupting_a_session() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 350 * 86_400).unwrap();
    let old = server_cert::load(&dir).unwrap();
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let key = nova_pki::PkiKey::generate().unwrap();
    let cert = ca.issue_client(
        &key.csr_der().unwrap(), "control", nova_pki::Role::Control, now - 20 * 86_400,
    ).unwrap();
    assert!(cert.not_before <= now - 20 * 86_400 && cert.not_after > now);
    let store = nova_core::storage::Store::open(dir.join("core.db")).unwrap();
    use nova_core::storage::{Certificate, Node, NodeStatus, Role};
    store.insert_node(&Node { id: "control".into(), display_name: "control".into(),
        parent_id: None, os: "test".into(), user: "test".into(), host: "test".into(),
        fingerprint: key.spki_fingerprint(), role: Role::Control, status: NodeStatus::Offline,
        bound_at: now, last_seen: None, client_version: None, inventory_json: None }).unwrap();
    store.insert_certificate(&Certificate { serial: cert.serial.clone(), node_id: "control".into(),
        role: Role::Control, fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now),
        not_before: cert.not_before, not_after: cert.not_after, revoked_at: None,
        revoke_reason: None }).unwrap();
    let clock = Arc::new(AtomicI64::new(now - 20 * 86_400));
    let source = clock.clone();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || source.load(Ordering::SeqCst)), Duration::from_millis(50),
    ).await.unwrap();
    let tls = Arc::new(nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap());
    let dial = nova_link::Dialer::new(server.local_addr.to_string(), "127.0.0.1", tls.clone(),
        nova_link::Config::new("control"));
    let hello = nova_proto::Hello { node_id: "control".into(), client_version: "test".into(),
        protocol_version: nova_proto::PROTOCOL_VERSION, protocol_minor: nova_proto::PROTOCOL_MINOR,
        os: "test".into(), child_nodes: vec![], app: Some("control".into()),
        capabilities: Some(nova_proto::Capabilities { audio_out: Some(Default::default()),
            ..Default::default() }) };
    let (mut session, _) = dial.connect(&hello, Some(1)).await.unwrap();
    clock.store(now, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let tcp = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
            let connector = tokio_rustls::TlsConnector::from(tls.clone());
            let name = rustls_pki_types::ServerName::try_from("127.0.0.1").unwrap();
            let conn = connector.connect(name, tcp).await.unwrap();
            let peer = conn.get_ref().1.peer_certificates().unwrap();
            if peer[0].as_ref() != old.der { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }).await.expect("new certificate never appeared");
    let request = nova_proto::Envelope::new("alive", "control", None,
        nova_proto::Message::ControlAttentionList(nova_proto::ControlAttentionList { all: None }));
    session.send(&request).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let nova_link::Event::Message(reply) = session.next().await.unwrap() {
                if reply.r#ref.as_deref() == Some("alive") { break; }
            }
        }
    }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), server.shutdown()).await.unwrap();
}

#[tokio::test]
async fn failed_renewal_notice_is_unique_across_restart_and_resolves() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 360 * 86_400).unwrap();
    let leaf = server_cert::load(&dir).unwrap();
    std::fs::create_dir(dir.join("server/server.crt.auto.bak")).unwrap();
    let start = || serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50),
    );
    let store = nova_core::storage::Store::open(dir.join("core.db")).unwrap();
    let server = start().await.unwrap();
    let id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let items = store.list_attention(true).unwrap();
            if let Some(item) = items.iter().find(|item| item.session == "nova.server.cert") {
                let date = chrono::DateTime::from_timestamp(leaf.not_after, 0).unwrap()
                    .with_timezone(&chrono_tz::Europe::Madrid).format("%d/%m/%Y");
                assert_eq!(item.title, format!("El certificado del servidor caduca el {date}"));
                break item.id;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }).await.expect("warning missing");
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(store.list_attention(false).unwrap().len(), 1);
    server.shutdown().await;
    let server = start().await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(store.list_attention(false).unwrap().len(), 1);
    assert_eq!(store.list_attention(true).unwrap()[0].id, id);
    std::fs::rename(dir.join("server/server.crt.auto.bak"), dir.join("server/blocked-backup"))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store.get_attention(id).unwrap().resolved_at.is_some() { break; }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }).await.expect("warning not resolved");
    assert_eq!(store.list_attention(false).unwrap().len(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn manual_recovery_clears_notice_on_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 360 * 86_400).unwrap();
    std::fs::create_dir(dir.join("server/server.crt.auto.bak")).unwrap();
    let start = || serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50));
    let store = nova_core::storage::Store::open(dir.join("core.db")).unwrap();
    let server = start().await.unwrap();
    let item = store.open_attention("core", "nova.server.cert", "failed").unwrap().unwrap();
    server.shutdown().await;
    std::fs::rename(dir.join("server/server.crt.auto.bak"), dir.join("server/blocked")).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_nova-core"))
        .args(["cert", "reissue", "--state-dir"]).arg(&dir)
        .args(["--name", "127.0.0.1"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let untrusted = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now - 86_400), Duration::from_millis(50),
    ).await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(store.get_attention(item.id).unwrap().resolved_at.is_none());
    untrusted.shutdown().await;
    let server = start().await.unwrap();
    assert!(store.get_attention(item.id).unwrap().resolved_at.is_some());
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_certificate_starts_and_is_not_renewed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 340 * 86_400).unwrap();
    let path = dir.join("server/server.crt");
    std::fs::rename(&path, dir.join("server/original.crt")).unwrap();
    std::os::unix::fs::symlink("original.crt", &path).unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50)).await.unwrap();
    assert!(std::fs::symlink_metadata(path).unwrap().file_type().is_symlink());
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let key = nova_pki::PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "control", nova_pki::Role::Control, now).unwrap();
    let tls = Arc::new(nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap());
    let tcp = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
    let name = rustls_pki_types::ServerName::try_from("127.0.0.1").unwrap();
    tokio_rustls::TlsConnector::from(tls).connect(name, tcp).await.unwrap();
    assert!(!dir.join("server/server.crt.bak").exists());
    server.shutdown().await;
}

#[tokio::test]
async fn startup_with_contended_lock_serves_old_leaf_without_notice() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 360 * 86_400).unwrap();
    let old = server_cert::load(&dir).unwrap();
    let lock = std::fs::File::create(dir.join("server/renew.lock")).unwrap();
    lock.lock().unwrap();
    let server = tokio::time::timeout(Duration::from_secs(3), serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50))).await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(server_cert::load(&dir).unwrap().der, old.der);
    let store = nova_core::storage::Store::open(dir.join("core.db")).unwrap();
    assert!(store.list_attention(true).unwrap().is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn changed_on_disk_swaps_without_reissue_audit() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let ca = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let key = nova_pki::PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), "control", nova_pki::Role::Control, now).unwrap();
    let tls = Arc::new(nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap());
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now), Duration::from_millis(50)).await.unwrap();
    init::reissue_server(&dir, &[], now + 1).unwrap();
    let new = server_cert::load(&dir).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let tcp = tokio::net::TcpStream::connect(server.local_addr).await.unwrap();
            let name = rustls_pki_types::ServerName::try_from("127.0.0.1").unwrap();
            let conn = tokio_rustls::TlsConnector::from(tls.clone()).connect(name, tcp).await.unwrap();
            if conn.get_ref().1.peer_certificates().unwrap()[0].as_ref() == new.der { break; }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }).await.unwrap();
    let store = nova_core::storage::Store::open(dir.join("core.db")).unwrap();
    assert!(!store.list_audit().unwrap().iter().any(|entry| entry.action == "cert.server.reissue"));
    server.shutdown().await;
}

#[test]
fn startup_tls_failure_uses_previous_leaf() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 340 * 86_400).unwrap();
    let old = server_cert::load(&dir).unwrap();
    let next = match server_cert::renew_if_due(&dir, &old, now).unwrap() {
        server_cert::Outcome::Renewed(next) => next,
        _ => panic!("expected renewal"),
    };
    let (selected, _) = serve::select_startup_server_tls(&old, &next, |loaded| {
        if loaded.der == next.der {
            return Err(init::Error::Io(std::io::Error::other("injected TLS failure")));
        }
        server_cert::tls_config(&dir, loaded)
    }).unwrap();
    assert_eq!(selected.der, old.der);
}

#[tokio::test]
async fn startup_keeps_current_leaf_when_renewal_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = chrono::Utc::now().timestamp();
    init::init(&dir, &["127.0.0.1".into()], now - 340 * 86_400).unwrap();
    let old = server_cert::load(&dir).unwrap();
    std::fs::create_dir(dir.join("server/server.crt.auto.bak")).unwrap();
    let server = serve::start_with_server_cert_clock(
        Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() },
        Arc::new(move || now),
        Duration::from_secs(60),
    ).await.unwrap();
    assert_eq!(server_cert::load(&dir).unwrap().der, old.der);
    server.shutdown().await;
}
