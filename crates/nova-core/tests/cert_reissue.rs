use nova_core::{daemon::{init, serve::{self, Config}}, storage::{Certificate, Node, NodeStatus, Role, Store}};
use nova_pki::{Ca, PkiKey};
use rustls_pki_types::{CertificateDer, ServerName};
use std::{fs, process::Command, sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
use webpki::EndEntityCert;

#[test]
fn invalid_name_leaves_leaf_and_ca_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let leaf = fs::read(dir.join("server/server.crt")).unwrap();
    let ca = fs::read(dir.join("ca/ca.crt")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_nova-core")).args(["cert", "reissue", "--state-dir"]).arg(&dir).args(["--name", "bad name with spaces"]).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
    assert_eq!(fs::read(dir.join("server/server.crt")).unwrap(), leaf);
    assert_eq!(fs::read(dir.join("ca/ca.crt")).unwrap(), ca);
    assert!(!dir.join("server/server.crt.bak").exists());
}

#[tokio::test]
async fn reissue_preserves_ca_names_and_backup_and_accepts_pinned_client() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        init::init(&dir, &["example.test".into(), "127.0.0.1".into()], now).unwrap();
        let ca_before = fs::read(dir.join("ca/ca.crt")).unwrap();
        let ca_key_before = fs::read(dir.join("ca/ca.key")).unwrap();
        let leaf_before = fs::read(dir.join("server/server.crt")).unwrap();
        let ca = Ca::load(&dir.join("ca")).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_client(&key.csr_der().unwrap(), "control", nova_pki::Role::Control, now).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node { id: "control".into(), display_name: "control".into(), parent_id: None, os: "test".into(), user: "user".into(), host: "host".into(), fingerprint: key.spki_fingerprint(), role: Role::Control, status: NodeStatus::Offline, bound_at: now, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        store.insert_certificate(&Certificate { serial: cert.serial.clone(), node_id: "control".into(), role: Role::Control, fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now), not_before: cert.not_before, not_after: cert.not_after, revoked_at: None, revoke_reason: None }).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_nova-core")).args(["cert", "reissue", "--state-dir"]).arg(&dir).args(["--name", "localhost"]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(fs::read(dir.join("ca/ca.crt")).unwrap(), ca_before);
        assert_eq!(fs::read(dir.join("ca/ca.key")).unwrap(), ca_key_before);
        assert_eq!(fs::read(dir.join("server/server.crt.bak")).unwrap(), leaf_before);
        let current_leaf = fs::read(dir.join("server/server.crt")).unwrap();
        let repeat = Command::new(env!("CARGO_BIN_EXE_nova-core")).args(["cert", "reissue", "--state-dir"]).arg(&dir).args(["--name", "127.0.0.3"]).output().unwrap();
        assert!(!repeat.status.success(), "existing backup must not be overwritten");
        assert_eq!(fs::read(dir.join("server/server.crt.bak")).unwrap(), leaf_before);
        assert_eq!(fs::read(dir.join("server/server.crt")).unwrap(), current_leaf);
        let leaf = CertificateDer::from(pem::parse(current_leaf).unwrap().into_contents());
        let ee = EndEntityCert::try_from(&leaf).unwrap();
        for name in ["example.test", "127.0.0.1", "localhost"] {
            ee.verify_is_valid_for_subject_name(&ServerName::try_from(name).unwrap()).unwrap();
        }
        let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let tls = Arc::new(nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap());
        let dial = nova_link::Dialer::new(server.local_addr.to_string(), "localhost", tls, nova_link::Config::new("control"));
        let hello = nova_proto::Hello { node_id: "control".into(), client_version: "test".into(), protocol_version: nova_proto::PROTOCOL_VERSION, protocol_minor: nova_proto::PROTOCOL_MINOR, os: "test".into(), child_nodes: vec![], app: Some("control".into()), capabilities: Some(nova_proto::Capabilities { audio_out: Some(Default::default()), ..Default::default() }) };
        let (_session, _) = dial.connect(&hello, Some(1)).await.unwrap();
        server.shutdown().await;
    }).await.unwrap();
}
