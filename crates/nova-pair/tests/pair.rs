//! Client-side pairing through the public API. The "core" here is a hand-rolled rogue or honest
//! peer built from `nova_pair::connect` and `nova_pki::Ca`.

use std::sync::Arc;

use nova_pair::{
    connect, hex, Announcement, Announcer, App, Bundle, ClientInfo, PairError, PairingClient,
    Served, State,
};
use nova_pki::Ca;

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

fn mode(p: &std::path::Path) -> u32 {
    std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(p).unwrap().permissions()) & 0o777
}

#[tokio::test]
async fn bad_signature_nonce_identity_or_key_are_rejected_and_client_stays_unbound() {
    let d = tempfile::tempdir().unwrap();
    let c = open(d.path(), App::Client);
    let (l, ep) = listening(&c).await;
    let ca = Ca::generate(now()).unwrap();
    let other = Ca::generate(now()).unwrap();

    let cases = [
        offer(&ep, &ca, "win-desktop", App::Client, None, Some(&other)).await, // signed by another CA key
        offer(&ep, &ca, "win-desktop", App::Client, Some("00"), None).await,   // replayed nonce
        offer(&ep, &ca, "win-desktop", App::Control, None, None).await,        // wrong role for this app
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
}

#[tokio::test]
async fn second_bundle_after_bound_gets_already_bound_and_state_is_unchanged() {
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
}

#[tokio::test]
async fn reset_returns_to_unpaired_locally_and_bound_files_are_private() {
    let d = tempfile::tempdir().unwrap();
    let c = open(d.path(), App::Client);
    let old_fp = c.fingerprint();
    let (l, ep) = listening(&c).await;
    let ca = Ca::generate(now()).unwrap();
    offer(&ep, &ca, "win-desktop", App::Client, None, None)
        .await
        .unwrap();
    l.wait().await;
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
    assert_eq!(mode(&d.path().join("identity.pem")), 0o600);
    assert_eq!(open(d.path(), App::Client).state(), State::Unpaired);
    let (l, _) = listening(&c).await; // announces again
    l.stop().await;
}

#[tokio::test]
async fn tampered_state_file_fails_closed_and_wrong_app_is_refused() {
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
}

#[tokio::test]
async fn non_lan_peer_is_refused_before_any_exchange() {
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
}

#[tokio::test]
async fn core_pins_the_listener_key() {
    let d = tempfile::tempdir().unwrap();
    let c = open(d.path(), App::Client);
    let (l, ep) = listening(&c).await;
    let other = nova_pki::PkiKey::generate().unwrap().spki_fingerprint();
    assert!(matches!(
        connect(&ep, Some(&other)).await,
        Err(PairError::Tls(_))
    ));
    assert!(connect(&ep, Some(&c.fingerprint())).await.is_ok());
    l.stop().await;
}
