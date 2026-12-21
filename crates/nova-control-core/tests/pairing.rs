use nova_control_core::{fingerprint, pair, pair_with_timeout, reset, status, Paired, Status};
use nova_pair::{connect, hex, App, Bundle};
use nova_pki::Ca;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[test]
fn unpaired_pending_reset_transitions() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(status(dir.path()).unwrap(), Status::Unpaired);
    let first = fingerprint(dir.path()).unwrap();
    assert_eq!(fingerprint(dir.path()).unwrap(), first);
    assert_eq!(
        status(dir.path()).unwrap(),
        Status::Pending {
            fingerprint: first.clone()
        }
    );
    reset(dir.path()).unwrap();
    assert_eq!(
        status(dir.path()).unwrap(),
        Status::Pending { fingerprint: first }
    );
}

#[tokio::test]
async fn pairing_deadline_and_bind_failure() {
    let dir = tempfile::tempdir().unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        pair_with_timeout(
            dir.path(),
            "127.0.0.1:0".parse().unwrap(),
            "control",
            |_| {},
            Some(Duration::from_millis(100)),
        ),
    )
    .await
    .expect("pairing must finish");
    assert!(
        matches!(result, Err(nova_pair::PairError::State(message)) if message == "pairing timed out")
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (announced, received) = tokio::sync::oneshot::channel();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        pair(
            dir.path(),
            listener.local_addr().unwrap(),
            "control",
            move |_| { let _ = announced.send(()); },
        ),
    )
    .await
    .expect("bind failure must finish");
    assert!(matches!(result, Err(nova_pair::PairError::Io(_))));
    assert!(received.await.is_err(), "a failed bind must not announce");
}

#[tokio::test]
async fn control_pairing_round_trip() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            pair(
                &path,
                "127.0.0.1:0".parse().unwrap(),
                "control",
                move |announcement| {
                    let error = std::net::TcpListener::bind(&announcement.endpoint).unwrap_err();
                    assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
                    let _ = tx.send(announcement);
                },
            )
            .await
            .unwrap()
        });
        let announcement = rx.await.unwrap();
        assert_eq!(announcement.app, App::Control);
        assert_eq!(
            status(dir.path()).unwrap(),
            Status::Pending {
                fingerprint: announcement.fingerprint.clone()
            }
        );
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca
            .issue_client(&csr, "control", App::Control.role(), now)
            .unwrap();
        let bundle = Bundle {
            node_id: "control".into(),
            role: "control".into(),
            nonce: contact.hello.nonce.clone(),
            core_addrs: vec!["core.lan:7443".into()],
            ca_cert: hex(ca.cert_der()),
            client_cert: hex(&cert.der),
        };
        contact
            .send_bundle(&bundle.sign(&ca).unwrap())
            .await
            .unwrap();
        let expected = Paired {
            id: "control".into(),
            core_addr: "core.lan:7443".into(),
        };
        assert_eq!(task.await.unwrap(), expected);
        assert_eq!(
            status(dir.path()).unwrap(),
            Status::Paired {
                id: expected.id,
                core_addr: expected.core_addr
            }
        );
        assert_eq!(nova_control_core::installation_id(dir.path(), "windows").unwrap(), "control");
        reset(dir.path()).unwrap();
        let Status::Pending { fingerprint: after } = status(dir.path()).unwrap() else {
            panic!("reset must leave an unbound identity");
        };
        assert_ne!(after, announcement.fingerprint);
        assert_eq!(fingerprint(dir.path()).unwrap(), after);
    })
    .await
    .unwrap();
}
