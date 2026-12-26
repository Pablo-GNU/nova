//! Client-side pairing through the public API. The "core" here is a hand-rolled rogue or honest
//! peer built from `nova_pair::connect` and `nova_pki::Ca`.

use std::sync::Arc;

use nova_pair::{
    connect, dial, hex, is_lan_via, Announcement, Announcer, App, Bundle, ClientInfo, Dialed,
    PairError, PairingClient, Peer, Served, State,
};
use nova_pki::Ca;

#[tokio::test]
async fn bound_credentials_are_verified_and_usable() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let other = open(d.path(), App::Client);
        assert!(c.bound_credentials().unwrap().is_none());
        let (l, ep) = listening(&c).await;
        let ca = Ca::generate(now()).unwrap();
        let mut contact = connect(&ep, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca
            .issue_client(&csr, "win-desktop", App::Client.role(), now())
            .unwrap();
        let bundle = Bundle {
            node_id: "win-desktop".into(),
            role: "node".into(),
            nonce: contact.hello.nonce.clone(),
            core_addrs: vec!["core.lan:7443".into()],
            ca_cert: hex(ca.cert_der()),
            client_cert: hex(&cert.der),
        };
        contact
            .send_bundle(&bundle.sign(&ca).unwrap())
            .await
            .unwrap();
        l.wait().await;
        let credentials = other.bound_credentials().unwrap().unwrap();
        assert_eq!(credentials.node_id, "win-desktop");
        assert_eq!(credentials.role, "node");
        assert_eq!(credentials.core_addrs, ["core.lan:7443"]);
        assert_eq!(credentials.ca_cert_der, ca.cert_der());
        assert_eq!(credentials.client_cert_chain, vec![cert.der.clone()]);
        assert_eq!(
            nova_pki::cert_spki_fingerprint(&cert.der).unwrap(),
            credentials.key.spki_fingerprint()
        );
        nova_pki::client_config(
            &credentials.ca_cert_der,
            credentials
                .client_cert_chain
                .iter()
                .cloned()
                .map(Into::into)
                .collect(),
            &credentials.key,
        )
        .unwrap();
        let debug = format!("{credentials:?}");
        let key = credentials.key.private_key_der();
        assert!(!debug.contains(&format!("{:?}", key.secret_der())));
        assert!(!debug.contains(&hex(key.secret_der())));
        assert!(debug.contains("[REDACTED]"));
        std::fs::write(d.path().join("bound.json"), b"invalid").unwrap();
        assert!(other.bound_credentials().is_err());
    })
    .await
    .expect("test timed out");
}

struct FailingAnnouncer;
impl Announcer for FailingAnnouncer {
    fn announce(&self, _: &Announcement) -> std::io::Result<()> {
        Err(std::io::Error::other("announcement failed"))
    }
    fn withdraw(&self) {}
}

struct Mdns;
impl Announcer for Mdns {
    fn announce(&self, _: &Announcement) -> std::io::Result<()> {
        Ok(())
    }
    fn withdraw(&self) {}
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn open(dir: &std::path::Path, app: App) -> PairingClient {
    PairingClient::open(
        dir,
        app,
        ClientInfo {
            name: "win-desktop".into(),
            os: "linux".into(),
            user: "u".into(),
        },
    )
    .unwrap()
}

async fn listening(c: &PairingClient) -> (nova_pair::Listening, String) {
    let l = c
        .start(Arc::new(Mdns), "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let ep = l.endpoint.to_string();
    (l, ep)
}

/// Honest bundle for `app`, with knobs to break one thing at a time.
async fn offer(
    ep: &str,
    ca: &Ca,
    id: &str,
    app: App,
    nonce: Option<&str>,
    sign_with: Option<&Ca>,
) -> Result<(), PairError> {
    let mut c = connect(ep, None).await?;
    let csr = c.fetch_csr().await?;
    let cert = ca.issue_client(&csr, id, app.role(), now()).unwrap();
    let b = Bundle {
        node_id: id.into(),
        role: app.role().as_str().into(),
        nonce: nonce.map_or_else(|| c.hello.nonce.clone(), Into::into),
        core_addrs: vec!["core.lan:7443".into()],
        ca_cert: hex(ca.cert_der()),
        client_cert: hex(&cert.der),
    };
    c.send_bundle(&b.sign(sign_with.unwrap_or(ca)).unwrap())
        .await
}

#[cfg(unix)]
fn mode(p: &std::path::Path) -> u32 {
    std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(p).unwrap().permissions()) & 0o777
}

#[tokio::test]
async fn inspect_while_listening_and_missing_key() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (l, _) = listening(&c).await;
        let status = PairingClient::inspect(d.path(), App::Client).unwrap();
        assert_eq!(status.fingerprint, c.fingerprint());
        assert_eq!(status.state, State::Unpaired);
        l.stop().await;
        std::fs::remove_file(d.path().join("identity.pem")).unwrap();
        assert!(PairingClient::inspect(d.path(), App::Client).is_err());
        assert!(!d.path().join("identity.pem").exists());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn connect_refusal_preserves_address_and_cause() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap().to_string();
        drop(sock);
        match connect(&addr, None).await {
            Err(PairError::Unreachable {
                addr: actual,
                cause,
            }) => {
                assert_eq!(actual, addr);
                assert_eq!(cause.kind(), std::io::ErrorKind::ConnectionRefused);
            }
            _ => panic!("expected connection refusal"),
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn bad_signature_nonce_identity_or_key_are_rejected_and_client_stays_unbound() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (l, ep) = listening(&c).await;
        let ca = Ca::generate(now()).unwrap();
        let other = Ca::generate(now()).unwrap();

        let cases = [
            offer(&ep, &ca, "win-desktop", App::Client, None, Some(&other)).await, // signed by another CA key
            offer(&ep, &ca, "win-desktop", App::Client, Some("00"), None).await,   // replayed nonce
            offer(&ep, &ca, "win-desktop", App::Control, None, None).await, // wrong role for this app
        ];
        for r in cases {
            assert!(matches!(r, Err(PairError::Rejected(_))), "{r:?}");
        }
        // A certificate issued for somebody else's key.
        let mut k = connect(&ep, None).await.unwrap();
        let _ = k.fetch_csr().await.unwrap();
        let foreign = nova_pki::PkiKey::generate().unwrap().csr_der().unwrap();
        let cert = ca
            .issue_client(&foreign, "win-desktop", nova_pki::Role::Node, now())
            .unwrap();
        let b = Bundle {
            node_id: "win-desktop".into(),
            role: "node".into(),
            nonce: k.hello.nonce.clone(),
            core_addrs: vec!["x:1".into()],
            ca_cert: hex(ca.cert_der()),
            client_cert: hex(&cert.der),
        };
        assert!(matches!(
            k.send_bundle(&b.sign(&ca).unwrap()).await,
            Err(PairError::Rejected(_))
        ));

        assert_eq!(c.state(), State::Announcing);
        assert!(!d.path().join("bound.json").exists());
        assert!(
            offer(&ep, &ca, "win-desktop", App::Client, None, None)
                .await
                .is_ok(),
            "honest bundle still binds"
        );
        l.wait().await;
        assert_eq!(c.state(), State::Bound);
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn second_bundle_after_bound_gets_already_bound_and_state_is_unchanged() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (l, ep) = listening(&c).await;
        let ca = Ca::generate(now()).unwrap();
        offer(&ep, &ca, "win-desktop", App::Client, None, None)
            .await
            .unwrap();
        l.wait().await;
        let before = c.status();

        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap().to_string();
        let c2 = c.clone();
        let served = tokio::spawn(async move {
            c2.serve_connection(sock.accept().await.unwrap().0, None)
                .await
        });
        let rogue = Ca::generate(now()).unwrap();
        let r = offer(&addr, &rogue, "win-desktop", App::Client, None, None).await;
        assert!(matches!(r, Err(PairError::AlreadyBound)), "{r:?}");
        assert!(matches!(
            served.await.unwrap().unwrap(),
            Served::AlreadyBound
        ));
        assert_eq!(c.status(), before);
        assert!(
            connect(&ep, None).await.is_err(),
            "listener is closed for good"
        );
        assert!(matches!(
            c.start(Arc::new(Mdns), "127.0.0.1:0".parse().unwrap())
                .await,
            Err(PairError::AlreadyBound)
        ));
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn reset_returns_to_unpaired_locally_and_bound_files_are_private() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let old_fp = c.fingerprint();
        let (l, ep) = listening(&c).await;
        let ca = Ca::generate(now()).unwrap();
        offer(&ep, &ca, "win-desktop", App::Client, None, None)
            .await
            .unwrap();
        l.wait().await;
        #[cfg(unix)]
        assert_eq!(
            (
                mode(&d.path().join("bound.json")),
                mode(&d.path().join("identity.pem")),
                mode(d.path())
            ),
            (0o600, 0o600, 0o700)
        );

        let again = open(d.path(), App::Client); // Bound survives a restart
        assert_eq!(
            (again.state(), again.fingerprint()),
            (State::Bound, old_fp.clone())
        );

        c.reset().unwrap();
        assert_eq!(c.state(), State::Unpaired);
        assert!(!d.path().join("bound.json").exists());
        assert_ne!(c.fingerprint(), old_fp, "keypair is replaced");
        #[cfg(unix)]
        assert_eq!(mode(&d.path().join("identity.pem")), 0o600);
        assert_eq!(open(d.path(), App::Client).state(), State::Unpaired);
        let (l, _) = listening(&c).await; // announces again
        l.stop().await;
    })
    .await
    .expect("test timed out");
}

#[test]
fn reset_dir_recovers_missing_or_corrupt_identity() {
    for corrupt in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let old = c.fingerprint();
        drop(c);
        std::fs::write(d.path().join("bound.json"), b"damaged pin").unwrap();
        if corrupt {
            std::fs::write(d.path().join("identity.pem"), b"damaged identity").unwrap();
        } else {
            std::fs::remove_file(d.path().join("identity.pem")).unwrap();
        }
        let fp = PairingClient::reset_dir(d.path(), App::Client)
            .unwrap()
            .unwrap();
        assert_ne!(fp, old);
        assert!(!d.path().join("bound.json").exists());
        let status = PairingClient::inspect(d.path(), App::Client).unwrap();
        assert_eq!(status.state, State::Unpaired);
        assert_eq!(status.fingerprint, fp);
    }
}

#[test]
fn reset_valid_unpaired_keeps_identity() {
    let d = tempfile::tempdir().unwrap();
    let c = open(d.path(), App::Client);
    let before = c.fingerprint();
    c.reset().unwrap();
    assert_eq!(c.state(), State::Unpaired);
    assert_eq!(c.fingerprint(), before);
}

#[tokio::test]
async fn reset_recovers_missing_or_corrupt_identity() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        for corrupt in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let c = open(d.path(), App::Client);
            let old = c.fingerprint();
            let (l, ep) = listening(&c).await;
            offer(
                &ep,
                &Ca::generate(now()).unwrap(),
                "win-desktop",
                App::Client,
                None,
                None,
            )
            .await
            .unwrap();
            l.wait().await;
            let key = d.path().join("identity.pem");
            if corrupt {
                std::fs::write(&key, b"corrupt").unwrap();
            } else {
                std::fs::remove_file(&key).unwrap();
            }
            c.reset().unwrap();
            assert_eq!(c.state(), State::Unpaired);
            assert!(!d.path().join("bound.json").exists());
            assert_ne!(c.fingerprint(), old);
            assert_eq!(open(d.path(), App::Client).state(), State::Unpaired);
            let (l, ep) = listening(&c).await;
            offer(
                &ep,
                &Ca::generate(now()).unwrap(),
                "win-desktop",
                App::Client,
                None,
                None,
            )
            .await
            .unwrap();
            l.wait().await;
            assert_eq!(c.state(), State::Bound);
        }
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn failed_announce_still_allows_manual_pairing() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let l = c
            .start(Arc::new(FailingAnnouncer), "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        assert_eq!(c.state(), State::Announcing);
        offer(
            &l.endpoint.to_string(),
            &Ca::generate(now()).unwrap(),
            "win-desktop",
            App::Client,
            None,
            None,
        )
        .await
        .unwrap();
        l.wait().await;
        assert_eq!(c.state(), State::Bound);
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn tampered_state_file_fails_closed_and_wrong_app_is_refused() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (l, ep) = listening(&c).await;
        offer(
            &ep,
            &Ca::generate(now()).unwrap(),
            "win-desktop",
            App::Client,
            None,
            None,
        )
        .await
        .unwrap();
        l.wait().await;
        let f = d.path().join("bound.json");
        let good = std::fs::read(&f).unwrap();
        std::fs::write(&f, &good[..good.len() / 2]).unwrap();
        let info = || ClientInfo {
            name: "p".into(),
            os: "l".into(),
            user: "u".into(),
        };
        assert!(PairingClient::open(d.path(), App::Client, info()).is_err());
        std::fs::write(&f, &good).unwrap();
        assert!(
            PairingClient::open(d.path(), App::Control, info()).is_err(),
            "a control must not load a node bundle"
        );
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn non_lan_peer_is_refused_before_any_exchange() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (a, _b) = tokio::io::duplex(64);
        let r = c
            .serve_connection(a, Some("8.8.8.8".parse().unwrap()))
            .await;
        assert!(matches!(r, Err(PairError::NotLan)));
        for ip in [
            "10.1.2.3",
            "192.168.0.9",
            "127.0.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "fd00::1",
            "fe80::1",
            "::1",
        ] {
            assert!(nova_pair::is_lan(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "100.128.0.1", "2001:db8::1"] {
            assert!(!nova_pair::is_lan(ip.parse().unwrap()), "{ip}");
        }
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn core_pins_the_listener_key() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (l, ep) = listening(&c).await;
        let other = nova_pki::PkiKey::generate().unwrap().spki_fingerprint();
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first = sock.local_addr().unwrap().to_string();
        let client = c.clone();
        let served = tokio::spawn(async move {
            client.serve_connection(sock.accept().await.unwrap().0, None).await
        });
        assert!(matches!(
            connect(&first, Some(&other)).await,
            Err(PairError::Tls(_))
        ));
        assert!(served.await.unwrap().is_err());
        assert!(connect(&ep, Some(&c.fingerprint())).await.is_ok());
        l.stop().await;
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn one_directory_one_pin() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let a = open(d.path(), App::Client);
        let b = open(d.path(), App::Client);
        let (l, ep) = listening(&a).await;
        offer(
            &ep,
            &Ca::generate(now()).unwrap(),
            "a",
            App::Client,
            None,
            None,
        )
        .await
        .unwrap();
        l.wait().await;
        let hash = || nova_pki::sha384_hex(&std::fs::read(d.path().join("bound.json")).unwrap());
        let old = hash();
        if let Ok(l) = b
            .start(Arc::new(Mdns), "127.0.0.1:0".parse().unwrap())
            .await
        {
            let r = offer(
                &l.endpoint.to_string(),
                &Ca::generate(now()).unwrap(),
                "b",
                App::Client,
                None,
                None,
            )
            .await;
            l.stop().await;
            assert!(r.is_err());
        }
        assert_eq!(hash(), old);
        assert_eq!(open(d.path(), App::Client).status(), a.status());
    })
    .await
    .expect("test timed out");
}

#[cfg(unix)]
#[test]
fn broken_pin() {
    let d = tempfile::tempdir().unwrap();
    let _ = open(d.path(), App::Client);
    std::os::unix::fs::symlink("missing", d.path().join("bound.json")).unwrap();
    assert!(PairingClient::open(
        d.path(),
        App::Client,
        ClientInfo {
            name: "a".into(),
            os: "x".into(),
            user: "u".into()
        }
    )
    .is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn stale_temp() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        use std::fs::*;
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let temp = d.path().join("bound.tmp");
        write(&temp, []).unwrap();
        set_permissions(temp, Permissions::from_mode(0o644)).unwrap();
        let (l, ep) = listening(&c).await;
        offer(
            &ep,
            &Ca::generate(now()).unwrap(),
            "a",
            App::Client,
            None,
            None,
        )
        .await
        .unwrap();
        l.wait().await;
        assert_eq!(mode(&d.path().join("bound.json")), 0o600);
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn real_nonce() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (l, ep) = listening(&c).await;
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first = sock.local_addr().unwrap().to_string();
        let client = c.clone();
        let served = tokio::spawn(async move {
            client.serve_connection(sock.accept().await.unwrap().0, None).await
        });
        let old = connect(&first, None).await.unwrap().hello.nonce;
        assert!(served.await.unwrap().is_err());
        let err = offer(
            &ep,
            &Ca::generate(now()).unwrap(),
            "a",
            App::Client,
            Some(&old),
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "pairing peer refused: pairing bundle rejected: nonce mismatch"
        );
        assert!(!d.path().join("bound.json").exists());
        l.stop().await;
    })
    .await
    .expect("test timed out");
}

#[test]
fn state_directory_lock_is_exclusive_across_processes() {
    let d = tempfile::tempdir().unwrap();
    drop(open(d.path(), App::Client));
    // Another process holds the advisory lock file: simulated by an independent file handle.
    let other = std::fs::File::create(d.path().join("state.lock")).unwrap();
    other.lock().unwrap();
    let info = || ClientInfo {
        name: "a".into(),
        os: "x".into(),
        user: "u".into(),
    };
    let e = PairingClient::open(d.path(), App::Client, info()).err();
    assert_eq!(
        e.map(|e| e.to_string()),
        Some("state: state directory is in use by another process".to_string())
    );
    other.unlock().unwrap();
    PairingClient::open(d.path(), App::Client, info()).unwrap();
}

#[tokio::test]
async fn second_handle_sees_the_pin_made_by_the_first() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let a = open(d.path(), App::Client);
        let b = open(d.path(), App::Client);
        let (l, ep) = listening(&a).await;
        offer(
            &ep,
            &Ca::generate(now()).unwrap(),
            "a",
            App::Client,
            None,
            None,
        )
        .await
        .unwrap();
        l.wait().await;
        assert_eq!(b.state(), State::Bound);
        assert!(matches!(
            b.start(Arc::new(Mdns), "127.0.0.1:0".parse().unwrap())
                .await,
            Err(PairError::AlreadyBound)
        ));
    })
    .await
    .expect("test timed out");
}

#[cfg(unix)]
#[test]
fn directory_or_unreadable_pin_is_an_error_not_unpaired() {
    use std::os::unix::fs::PermissionsExt;
    let info = || ClientInfo {
        name: "a".into(),
        os: "x".into(),
        user: "u".into(),
    };
    let d = tempfile::tempdir().unwrap();
    drop(open(d.path(), App::Client));
    std::fs::create_dir(d.path().join("bound.json")).unwrap();
    assert!(PairingClient::open(d.path(), App::Client, info()).is_err());
    std::fs::remove_dir(d.path().join("bound.json")).unwrap();
    let f = d.path().join("bound.json");
    std::fs::write(&f, b"{}").unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&f).is_err() {
        assert!(PairingClient::open(d.path(), App::Client, info()).is_err());
    }
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(PairingClient::open(d.path(), App::Client, info()).is_err());
    std::fs::remove_file(&f).unwrap();
    assert_eq!(open(d.path(), App::Client).state(), State::Unpaired);
}

#[test]
fn cgnat_peers_need_a_cgnat_local_address() {
    let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
    assert!(is_lan_via(ip("100.64.0.5"), Some(ip("100.100.1.1"))));
    assert!(!is_lan_via(ip("100.64.0.5"), Some(ip("192.168.0.2"))));
    assert!(!is_lan_via(ip("100.64.0.5"), Some(ip("0.0.0.0"))));
    assert!(!is_lan_via(ip("100.64.0.5"), None));
    assert!(is_lan_via(ip("192.168.0.9"), Some(ip("192.168.0.2"))));
    assert!(is_lan_via(ip("10.0.0.9"), None));
    assert!(!is_lan_via(ip("8.8.8.8"), Some(ip("100.100.1.1"))));
}

#[tokio::test]
async fn cgnat_peer_on_a_lan_interface_is_refused_before_any_exchange() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let peer = |remote: &str, local: Option<&str>| Peer {
            remote: remote.parse().unwrap(),
            local: local.map(|l| l.parse().unwrap()),
        };
        for local in [Some("192.168.0.2"), None] {
            let (a, _b) = tokio::io::duplex(64);
            let r = c
                .serve_connection_from(a, Some(peer("100.64.0.5", local)))
                .await;
            assert!(matches!(r, Err(PairError::NotLan)), "{local:?}: {r:?}");
        }
        let (a, _b) = tokio::io::duplex(64);
        let r = c
            .serve_connection(a, Some("100.64.0.5".parse().unwrap()))
            .await;
        assert!(matches!(r, Err(PairError::NotLan)), "{r:?}");
        // On the Tailscale interface the peer passes the LAN check (the TLS exchange then fails).
        let (a, b) = tokio::io::duplex(64);
        drop(b);
        let r = c
            .serve_connection_from(a, Some(peer("100.64.0.5", Some("100.100.1.1"))))
            .await;
        assert!(!matches!(r, Err(PairError::NotLan)), "{r:?}");
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn stalled_peers_do_not_block_a_real_core() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (l, ep) = listening(&c).await;
        // Three peers that connect and never speak (the cap is four concurrent connections).
        let mut stalled = Vec::new();
        for _ in 0..4 {
            stalled.push(tokio::net::TcpStream::connect(&ep).await.unwrap());
        }
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.2:0".parse().unwrap()).unwrap();
        let tcp = socket.connect(ep.parse().unwrap()).await.unwrap();
        let tls = tokio_rustls::TlsConnector::from(Arc::new(
            nova_pki::pairing_client_config(None).unwrap(),
        ))
        .connect(
            rustls::pki_types::ServerName::try_from("nova-pairing").unwrap(),
            tcp,
        )
        .await
        .unwrap();
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (read, mut write) = tokio::io::split(tls);
        let mut read = BufReader::new(read);
        let mut line = String::new();
        read.read_line(&mut line).await.unwrap();
        let hello: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(hello["t"], "hello");
        write.write_all(b"{\"t\":\"csr_request\"}\n").await.unwrap();
        line.clear();
        read.read_line(&mut line).await.unwrap();
        let csr: serde_json::Value = serde_json::from_str(&line).unwrap();
        let hex_csr = csr["csr"].as_str().unwrap();
        let der: Vec<u8> = (0..hex_csr.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex_csr[i..i + 2], 16).unwrap())
            .collect();
        let ca = Ca::generate(now()).unwrap();
        let cert = ca
            .issue_client(&der, "a", App::Client.role(), now())
            .unwrap();
        let bundle = Bundle {
            node_id: "a".into(),
            role: "node".into(),
            nonce: hello["nonce"].as_str().unwrap().into(),
            core_addrs: vec!["x:1".into()],
            ca_cert: hex(ca.cert_der()),
            client_cert: hex(&cert.der),
        }
        .sign(&ca)
        .unwrap();
        let message =
            serde_json::json!({"t":"bundle", "bundle":hex(&bundle.bundle), "sig":hex(&bundle.sig)});
        write
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        line.clear();
        read.read_line(&mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap()["t"],
            "bound"
        );
        l.wait().await;
        assert_eq!(c.state(), State::Bound);
        drop(stalled);
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn bound_client_reports_its_core_and_certificate() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (l, ep) = listening(&c).await;
        let ca = Ca::generate(now()).unwrap();
        offer(&ep, &ca, "win-desktop", App::Client, None, None)
            .await
            .unwrap();
        l.wait().await;

        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap().to_string();
        let c2 = c.clone();
        tokio::spawn(async move {
            c2.serve_connection(sock.accept().await.unwrap().0, None)
                .await
        });
        match dial(&addr, None).await.unwrap() {
            Dialed::Bound { core_fingerprint } => {
                assert_eq!(core_fingerprint, nova_pki::sha384_hex(ca.cert_der()));
            }
            Dialed::Open(_) => panic!("a bound client must not open a session"),
        }
        // `connect` keeps reporting the plain refusal.
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap().to_string();
        let c2 = c.clone();
        tokio::spawn(async move {
            c2.serve_connection(sock.accept().await.unwrap().0, None)
                .await
        });
        assert!(matches!(
            connect(&addr, None).await,
            Err(PairError::AlreadyBound)
        ));
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn already_bound_wire_contains_only_certificate_fingerprint() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (l, ep) = listening(&c).await;
        let ca = Ca::generate(now()).unwrap();
        let mut contact = connect(&ep, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca
            .issue_client(&csr, "win-desktop", App::Client.role(), now())
            .unwrap();
        let bundle = Bundle {
            node_id: "win-desktop".into(),
            role: "node".into(),
            nonce: contact.hello.nonce.clone(),
            core_addrs: vec!["x:1".into()],
            ca_cert: hex(ca.cert_der()),
            client_cert: hex(&cert.der),
        };
        contact
            .send_bundle(&bundle.sign(&ca).unwrap())
            .await
            .unwrap();
        l.wait().await;
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let c2 = c.clone();
        let served = tokio::spawn(async move {
            c2.serve_connection(sock.accept().await.unwrap().0, None)
                .await
        });
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let tls = tokio_rustls::TlsConnector::from(Arc::new(
            nova_pki::pairing_client_config(None).unwrap(),
        ))
        .connect(
            rustls::pki_types::ServerName::try_from("nova-pairing").unwrap(),
            tcp,
        )
        .await
        .unwrap();
        let mut line = String::new();
        BufReader::new(tls).read_line(&mut line).await.unwrap();
        let msg: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(msg["t"], "already_bound");
        assert_eq!(msg["cert_fingerprint"], nova_pki::sha384_hex(&cert.der));
        assert!(msg.get("cert").is_none());
        assert!(!line.contains(&hex(&cert.der)));
        served.await.unwrap().unwrap();
    })
    .await
    .expect("test timed out");
}

#[cfg(unix)]
#[tokio::test]
async fn failed_reset_leaves_memory_and_disk_unchanged() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let c = open(d.path(), App::Client);
        let (l, ep) = listening(&c).await;
        offer(
            &ep,
            &Ca::generate(now()).unwrap(),
            "win-desktop",
            App::Client,
            None,
            None,
        )
        .await
        .unwrap();
        l.wait().await;
        let before = c.status();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let writable = std::fs::File::create(d.path().join("probe")).is_ok();
        if !writable {
            assert!(c.reset().is_err());
            assert_eq!(c.status(), before);
        }
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_file(d.path().join("probe"));
        assert_eq!(open(d.path(), App::Client).status(), before);
    })
    .await
    .expect("test timed out");
}
