use nova_pair::{
    connect, hex, Announcement, Announcer, App, Bundle, ClientInfo, PairingClient, RenewalRequest,
};
use nova_pki::{Ca, PkiKey};
use std::{path::Path, sync::Arc};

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
fn make_renewer(client: PairingClient) -> nova_pair::renewal::Renewer {
    let credentials = client.bound_credentials().unwrap().unwrap();
    nova_pair::renewal::Renewer::new(client, &credentials)
}

fn open(path: &Path) -> PairingClient {
    PairingClient::open(
        path,
        App::Client,
        ClientInfo {
            name: "node".into(),
            os: "test".into(),
            user: "test".into(),
        },
    )
    .unwrap()
}
struct Fixture {
    dir: tempfile::TempDir,
    client: PairingClient,
    ca: Ca,
    old: Vec<u8>,
    issued: i64,
}
impl Fixture {
    async fn new(issued: i64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let client = open(dir.path());
        let listener = client
            .start(Arc::new(Mdns), "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let mut contact = connect(&listener.endpoint.to_string(), None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let ca = Ca::generate(issued - 86400).unwrap();
        // Pair at the present time, then recreate an earlier valid durable snapshot if needed.
        let initial = ca
            .issue_client(&csr, "node", App::Client.role(), now())
            .unwrap();
        let mut bundle = Bundle {
            node_id: "node".into(),
            role: "node".into(),
            nonce: contact.hello.nonce.clone(),
            core_addrs: vec!["x:1".into()],
            ca_cert: hex(ca.cert_der()),
            client_cert: hex(&initial.der),
        };
        contact
            .send_bundle(&bundle.sign(&ca).unwrap())
            .await
            .unwrap();
        listener.wait().await;
        let old = ca
            .issue_client(&csr, "node", App::Client.role(), issued)
            .unwrap()
            .der;
        bundle.client_cert = hex(&old);
        let signed = bundle.sign(&ca).unwrap();
        std::fs::write(
            dir.path().join("bound.json"),
            serde_json::to_vec(&serde_json::json!({"bound_at": issued, "signed": signed})).unwrap(),
        )
        .unwrap();
        Self {
            dir,
            client,
            ca,
            old,
            issued,
        }
    }
    fn bundle(
        &self,
        request: &RenewalRequest,
        ca: &Ca,
        csr: &[u8],
        id: &str,
        role: &str,
        issued: i64,
    ) -> Bundle {
        let cert = ca
            .issue_client(
                csr,
                id,
                if role == "node" {
                    App::Client.role()
                } else {
                    App::Control.role()
                },
                issued,
            )
            .unwrap();
        Bundle {
            node_id: id.into(),
            role: role.into(),
            nonce: request.nonce.clone(),
            core_addrs: vec!["new:2".into()],
            ca_cert: hex(ca.cert_der()),
            client_cert: hex(&cert.der),
        }
    }
    fn stage(&self) -> Vec<u8> {
        let req = self.client.renewal_request().unwrap();
        let b = self.bundle(&req, &self.ca, &req.csr, "node", "node", now());
        let cert: Vec<u8> = (0..b.client_cert.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&b.client_cert[i..i + 2], 16).unwrap())
            .collect();
        self.client
            .store_renewal(&b.sign(&self.ca).unwrap(), &req.nonce)
            .unwrap();
        let dial = self.client.dial_credentials().unwrap().unwrap();
        assert_eq!(dial.credentials.client_cert_chain, vec![cert.clone()]);
        assert_eq!(dial.not_after, nova_pki::cert_validity(&cert).unwrap().1);
        assert!(dial.pending.is_some());
        cert
    }
    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.dir.path().join(name)).unwrap()
    }
    fn assert_fallback(&self) {
        let dial = self.client.dial_credentials().unwrap().unwrap();
        assert_eq!(dial.credentials.client_cert_chain, vec![self.old.clone()]);
        assert_eq!(
            dial.not_after,
            nova_pki::cert_validity(&self.old).unwrap().1
        );
        assert!(dial.pending.is_none());
    }
}

#[tokio::test]
async fn injected_clock_controls_renewal_verification_and_pending_selection() {
    use std::sync::atomic::{AtomicI64, Ordering};
    let at = now();
    let f = Fixture::new(at - 3600).await;
    let future = at + 10 * 86_400;
    let clock = Arc::new(AtomicI64::new(future));
    let value = clock.clone();
    let client = PairingClient::open_with_trust_clock(f.dir.path(), App::Client, ClientInfo {
        name: "node".into(), os: "test".into(), user: "test".into(),
    }, Arc::new(move || value.load(Ordering::SeqCst))).unwrap();
    let req = client.renewal_request().unwrap();
    let bundle = f.bundle(&req, &f.ca, &req.csr, "node", "node", future);
    let signed = bundle.sign(&f.ca).unwrap();
    assert!(f.client.store_renewal(&signed, &req.nonce).is_err());
    assert!(!f.dir.path().join("renewal.json").exists());
    client.store_renewal(&signed, &req.nonce).unwrap();
    assert!(client.dial_credentials().unwrap().unwrap().pending.is_some());
    assert!(f.client.dial_credentials().unwrap().unwrap().pending.is_none());
    clock.store(future + 31 * 86_400, Ordering::SeqCst);
    assert!(client.dial_credentials().unwrap().unwrap().pending.is_none());
}

#[tokio::test]
async fn startup_unavailable_trust_logs_bound_fallback_once() {
    const CHILD: &str = "NOVA_TEST_STARTUP_TRUST_LOG";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "startup_unavailable_trust_logs_bound_fallback_once", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.matches("trust unavailable at startup; using bound CA").count(), 1);
        return;
    }
    let f = Fixture::new(now() - 3600).await;
    std::fs::create_dir(f.dir.path().join("trust.json")).unwrap();
    let credentials = f.client.bound_credentials().unwrap().unwrap();
    assert_eq!(credentials.ca_certs, vec![f.ca.cert_der().to_vec()]);
    let renewer = nova_pair::renewal::Renewer::new(f.client.clone(), &credentials);
    assert!(renewer.dial().unwrap().is_some());
}

#[tokio::test]
async fn damaged_trust_uses_bound_ca_at_start_and_retries_on_dial() {
    let f = Fixture::new(now() - 3600).await;
    let next = Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let key = f.client.bound_credentials().unwrap().unwrap().key;
    nova_pair::accept_trust_offer(
        f.dir.path(), &key, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
    ).unwrap();
    let path = f.dir.path().join("trust.json");
    let valid = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"damaged").unwrap();
    let initial = f.client.bound_credentials().unwrap().unwrap();
    assert_eq!(initial.ca_certs, vec![f.ca.cert_der().to_vec()]);
    assert_eq!(f.client.dial_credentials().unwrap().unwrap().credentials.ca_certs,
        vec![f.ca.cert_der().to_vec()]);
    let renewer = make_renewer(f.client.clone());
    assert!(matches!(renewer.dial(), Ok(Some(_))));
    std::fs::write(&path, &valid).unwrap();
    let dial = f.client.dial_credentials().unwrap().unwrap();
    assert_eq!(dial.credentials.ca_certs, vec![f.ca.cert_der(), next.cert_der()]);
}

#[tokio::test]
async fn unavailable_trust_does_not_cross_identity_reset() {
    let f = Fixture::new(now() - 3600).await;
    let next = Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let key = f.client.bound_credentials().unwrap().unwrap().key;
    nova_pair::accept_trust_offer(
        f.dir.path(), &key, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
    ).unwrap();
    let renewer = make_renewer(f.client.clone());
    f.client.reset().unwrap();
    let listener = f.client.start(Arc::new(Mdns), "127.0.0.1:0".parse().unwrap())
        .await.unwrap();
    let mut contact = connect(&listener.endpoint.to_string(), None).await.unwrap();
    let csr = contact.fetch_csr().await.unwrap();
    let cert = f.ca.issue_client(&csr, "node", App::Client.role(), now()).unwrap();
    let bundle = Bundle {
        node_id: "node".into(), role: "node".into(), nonce: contact.hello.nonce.clone(),
        core_addrs: vec!["x:1".into()], ca_cert: hex(f.ca.cert_der()),
        client_cert: hex(&cert.der),
    };
    contact.send_bundle(&bundle.sign(&f.ca).unwrap()).await.unwrap();
    listener.wait().await;
    std::fs::create_dir(f.dir.path().join("trust.json")).unwrap();
    let dial = renewer.dial().unwrap().unwrap();
    assert_eq!(dial.credentials.ca_certs.len(), 1);
    assert_eq!(dial.credentials.ca_certs[0], f.ca.cert_der());
}

#[tokio::test]
async fn current_trust_removal_overrides_previous_anchors() {
    let f = Fixture::new(now() - 3600).await;
    let next = Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let key = f.client.bound_credentials().unwrap().unwrap().key;
    nova_pair::accept_trust_offer(
        f.dir.path(), &key, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
    ).unwrap();
    let mut renewer = make_renewer(f.client.clone());
    assert!(renewer.dial().unwrap().unwrap().credentials.ca_certs.contains(&offer.next_ca));
    std::fs::remove_file(f.dir.path().join("trust.json")).unwrap();
    assert!(renewer.poll(12, now()).unwrap().is_none());
    std::fs::write(f.dir.path().join("trust.json"), b"damaged").unwrap();
    let actual = renewer.dial().unwrap().unwrap().credentials.ca_certs;
    assert_eq!(actual.len(), 1);
    assert_eq!(actual[0], f.ca.cert_der());
}

#[tokio::test]
async fn removed_authority_cannot_promote_pending_renewal() {
    let f = Fixture::new(now() - 3600).await;
    let next = Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let key = f.client.bound_credentials().unwrap().unwrap().key;
    nova_pair::accept_trust_offer(
        f.dir.path(), &key, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
    ).unwrap();
    let request = f.client.renewal_request().unwrap();
    let bundle = f.bundle(&request, &next, &request.csr, "node", "node", now());
    f.client.store_renewal(&bundle.sign(&next).unwrap(), &request.nonce).unwrap();
    let mut renewer = make_renewer(f.client.clone());
    let token = renewer.dial().unwrap().unwrap().pending.unwrap();
    let bound = f.read("bound.json");
    let pending = f.read("renewal.json");
    std::fs::remove_file(f.dir.path().join("trust.json")).unwrap();
    assert!(!renewer.accepted(Some(&token)).unwrap());
    assert_eq!(f.read("bound.json"), bound);
    assert_eq!(f.read("renewal.json"), pending);
    std::fs::write(f.dir.path().join("trust.json"), b"damaged").unwrap();
    let dial = renewer.dial().unwrap().unwrap();
    assert!(dial.pending.is_none());
    assert_eq!(dial.credentials.ca_certs.len(), 1);
    assert_eq!(dial.credentials.ca_certs[0], f.ca.cert_der());
}

#[tokio::test]
async fn startup_damage_preserves_caller_credentials() {
    let f = Fixture::new(now() - 3600).await;
    let next = Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let key = f.client.bound_credentials().unwrap().unwrap().key;
    nova_pair::accept_trust_offer(
        f.dir.path(), &key, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
    ).unwrap();
    let loaded = f.client.bound_credentials().unwrap().unwrap();
    std::fs::write(f.dir.path().join("trust.json"), b"damaged").unwrap();
    let renewer = nova_pair::renewal::Renewer::new(f.client.clone(), &loaded);
    assert_eq!(renewer.dial().unwrap().unwrap().credentials.ca_certs, loaded.ca_certs);
}

#[cfg(unix)]
#[tokio::test]
async fn pending_bound_ca_renewal_survives_damaged_trust() {
    use std::os::unix::fs::PermissionsExt;
    for unreadable in [false, true] {
        if unreadable && rustix::process::geteuid().is_root() { continue; }
        let f = Fixture::new(now() - 3600).await;
        let next = Ca::generate_next(now(), &f.ca).unwrap();
        let offer = f.ca.sign_offer(next.cert_der()).unwrap();
        let key = f.client.bound_credentials().unwrap().unwrap().key;
        nova_pair::accept_trust_offer(
            f.dir.path(), &key, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
        ).unwrap();
        let cert = f.stage();
        let renewer = make_renewer(f.client.clone());
        let path = f.dir.path().join("trust.json");
        if unreadable {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0)).unwrap();
        } else {
            std::fs::write(&path, b"damaged").unwrap();
        }
        let restarted = open(f.dir.path()).dial_credentials().unwrap().unwrap();
        assert_eq!(restarted.credentials.client_cert_chain, vec![cert.clone()]);
        assert_eq!(restarted.credentials.ca_certs, vec![f.ca.cert_der().to_vec()]);
        let selected = renewer.dial().unwrap().expect("pending renewal must be dialed");
        assert_eq!(selected.credentials.client_cert_chain, vec![cert.clone()]);
        assert!(selected.credentials.ca_certs.contains(&next.cert_der().to_vec()));
        assert!(f.client.promote_renewal(&selected.pending.unwrap()).unwrap());
        if unreadable {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(f.client.bound_credentials().unwrap().unwrap().client_cert_chain, vec![cert]);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn bound_ca_renewal_survives_unreadable_trust() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        return;
    }
    let f = Fixture::new(now() - 3600).await;
    let next = Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let key = f.client.bound_credentials().unwrap().unwrap().key;
    nova_pair::accept_trust_offer(
        f.dir.path(), &key, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
    ).unwrap();
    let request = f.client.renewal_request().unwrap();
    let present = f.bundle(&request, &f.ca, &request.csr, "node", "node", now());
    let successor = f.bundle(&request, &next, &request.csr, "node", "node", now());
    let path = f.dir.path().join("trust.json");
    let bound = f.read("bound.json");
    let trust = f.read("trust.json");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0)).unwrap();
    let same_result = f.client.store_renewal(&present.sign(&f.ca).unwrap(), &request.nonce);
    let pending = std::fs::read(f.dir.path().join("renewal.json")).ok();
    let next_result = f.client.store_renewal(&successor.sign(&next).unwrap(), &request.nonce);
    let after = std::fs::read(f.dir.path().join("renewal.json")).ok();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(same_result.is_ok(), "{same_result:?}");
    assert!(pending.is_some());
    assert!(matches!(next_result, Err(nova_pair::PairError::State(_))));
    assert_eq!(after, pending);
    assert_eq!(f.read("bound.json"), bound);
    assert_eq!(f.read("trust.json"), trust);
    f.client.store_renewal(&successor.sign(&next).unwrap(), &request.nonce).unwrap();
}

#[tokio::test]
async fn successor_offer_allows_renewal_and_survives_promotion() {
    let f = Fixture::new(now() - 3600).await;
    let next = Ca::generate_next(now(), &f.ca).unwrap();
    let offer = f.ca.sign_offer(next.cert_der()).unwrap();
    let req = f.client.renewal_request().unwrap();
    let bundle = f.bundle(&req, &next, &req.csr, "node", "node", now());
    let signed = bundle.sign(&next).unwrap();
    assert!(f.client.store_renewal(&signed, &req.nonce).is_err());
    let key = f.client.bound_credentials().unwrap().unwrap().key;
    nova_pair::accept_trust_offer(
        f.dir.path(), &key, f.ca.cert_der(), &offer.next_ca, &offer.signature, now(),
    ).unwrap();
    assert_eq!(
        nova_pair::trusted_cas(f.dir.path(), &key, f.ca.cert_der(), now()).unwrap(),
        vec![f.ca.cert_der().to_vec(), next.cert_der().to_vec()]
    );
    assert_eq!(
        f.client.bound_credentials().unwrap().unwrap().ca_certs,
        vec![f.ca.cert_der().to_vec(), next.cert_der().to_vec()]
    );
    f.client.store_renewal(&signed, &req.nonce).unwrap();
    let pending = f.read("renewal.json");
    let dial = f.client.dial_credentials().unwrap().unwrap();
    assert_eq!(dial.credentials.ca_certs, vec![f.ca.cert_der(), next.cert_der()]);
    assert_eq!(hex(&dial.credentials.client_cert_chain[0]), bundle.client_cert);
    let token = dial.pending.unwrap();
    assert!(f.client.promote_renewal(&token).unwrap());
    assert_eq!(f.read("bound.json"), pending);
    assert_eq!(f.client.bound_credentials().unwrap().unwrap().ca_cert_der, next.cert_der());
    assert_eq!(
        f.client.bound_credentials().unwrap().unwrap().ca_certs,
        vec![next.cert_der().to_vec(), f.ca.cert_der().to_vec()]
    );
    assert_eq!(
        nova_pair::trusted_cas(f.dir.path(), &key, next.cert_der(), now()).unwrap(),
        vec![next.cert_der().to_vec(), f.ca.cert_der().to_vec()]
    );
    let renewer = make_renewer(f.client.clone());
    let path = f.dir.path().join("trust.json");
    let mut file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["seal"] = "00".into();
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    let dial = renewer.dial().unwrap().unwrap();
    assert_eq!(dial.credentials.ca_certs, vec![next.cert_der().to_vec()]);
    let restarted = open(f.dir.path()).dial_credentials().unwrap().unwrap();
    assert_eq!(restarted.credentials.ca_certs, vec![next.cert_der().to_vec()]);
}

#[tokio::test]
async fn store_rejects_invalid_bundles_without_changing_files() {
    let f = Fixture::new(now() - 3600).await;
    f.stage();
    let bound = f.read("bound.json");
    let pending = f.read("renewal.json");
    let req = f.client.renewal_request().unwrap();
    let rogue = Ca::generate(now() - 86400).unwrap();
    let other_key = PkiKey::generate().unwrap().csr_der().unwrap();
    let valid = f.bundle(&req, &f.ca, &req.csr, "node", "node", now());
    let mut cases = Vec::new();
    cases.push(("wrong signature", valid.clone(), &rogue));
    let mut b = valid.clone();
    b.nonce = "wrong".into();
    cases.push(("nonce", b, &f.ca));
    let mut b = valid.clone();
    b.client_cert = hex(&rogue
        .issue_client(&req.csr, "node", App::Client.role(), now())
        .unwrap()
        .der);
    cases.push(("chain", b, &f.ca));
    cases.push((
        "CA",
        f.bundle(&req, &rogue, &req.csr, "node", "node", now()),
        &rogue,
    ));
    cases.push((
        "node",
        f.bundle(&req, &f.ca, &req.csr, "other", "node", now()),
        &f.ca,
    ));
    cases.push((
        "role",
        f.bundle(&req, &f.ca, &req.csr, "node", "control", now()),
        &f.ca,
    ));
    cases.push((
        "key",
        f.bundle(&req, &f.ca, &other_key, "node", "node", now()),
        &f.ca,
    ));
    cases.push((
        "equal expiry",
        f.bundle(&req, &f.ca, &req.csr, "node", "node", f.issued),
        &f.ca,
    ));
    cases.push((
        "earlier expiry",
        f.bundle(&req, &f.ca, &req.csr, "node", "node", f.issued - 1),
        &f.ca,
    ));
    for (name, b, signer) in cases {
        assert!(
            f.client
                .store_renewal(&b.sign(signer).unwrap(), &req.nonce)
                .is_err(),
            "{name}"
        );
        assert_eq!(f.read("bound.json"), bound, "{name}");
        assert_eq!(f.read("renewal.json"), pending, "{name}");
    }
}

#[tokio::test]
async fn dial_falls_back_for_corrupt_truncated_and_expired_pending() {
    let f = Fixture::new(now() - 32 * 86400).await;
    f.stage();
    let path = f.dir.path().join("renewal.json");
    let good = f.read("renewal.json");
    for bytes in [b"not json".as_slice(), &good[..good.len() / 2]] {
        std::fs::write(&path, bytes).unwrap();
        f.assert_fallback();
    }
    let req = f.client.renewal_request().unwrap();
    let past = now() - 31 * 86400;
    let b = f.bundle(&req, &f.ca, &req.csr, "node", "node", past);
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({"bound_at":past,"signed":b.sign(&f.ca).unwrap()}))
            .unwrap(),
    )
    .unwrap();
    f.assert_fallback();
}
#[cfg(unix)]
#[tokio::test]
async fn dial_falls_back_for_symlink() {
    let f = Fixture::new(now() - 3600).await;
    std::os::unix::fs::symlink("bound.json", f.dir.path().join("renewal.json")).unwrap();
    f.assert_fallback();
}
#[tokio::test]
async fn stale_stage_is_harmless_after_reopen() {
    let f = Fixture::new(now() - 3600).await;
    let cert = f.stage();
    std::fs::write(
        f.dir.path().join(".renewal.json.0123456789abcdef.tmp"),
        b"partial",
    )
    .unwrap();
    let reopened = open(f.dir.path());
    assert_eq!(
        reopened
            .dial_credentials()
            .unwrap()
            .unwrap()
            .credentials
            .client_cert_chain,
        vec![cert]
    );
}
#[tokio::test]
async fn promotion_survives_restart_and_leftover_pending() {
    let f = Fixture::new(now() - 3600).await;
    let cert = f.stage();
    let raw = f.read("renewal.json");
    let token = f
        .client
        .dial_credentials()
        .unwrap()
        .unwrap()
        .pending
        .unwrap();
    let Fixture { dir, client, .. } = f;
    drop(client);
    let reopened = open(dir.path());
    assert!(reopened.promote_renewal(&token).unwrap());
    assert_eq!(
        reopened
            .bound_credentials()
            .unwrap()
            .unwrap()
            .client_cert_chain,
        vec![cert.clone()]
    );
    assert_eq!(reopened.status().core_addrs, vec!["new:2"]);
    assert_eq!(std::fs::read(dir.path().join("bound.json")).unwrap(), raw);
    std::fs::write(dir.path().join("renewal.json"), &raw).unwrap();
    drop(reopened);
    let reopened = open(dir.path());
    let dial = reopened.dial_credentials().unwrap().unwrap();
    assert_eq!(dial.credentials.client_cert_chain, vec![cert]);
    assert!(dial.pending.is_none());
}
#[tokio::test]
async fn expired_original_reopens_dials_and_promotes() {
    let f = Fixture::new(now() - 31 * 86400).await;
    let cert = f.stage();
    let Fixture { dir, client, .. } = f;
    drop(client);
    let c = open(dir.path());
    let dial = c.dial_credentials().unwrap().unwrap();
    assert_eq!(dial.credentials.client_cert_chain, vec![cert.clone()]);
    assert!(c.promote_renewal(&dial.pending.unwrap()).unwrap());
    drop(c);
    assert_eq!(
        open(dir.path())
            .bound_credentials()
            .unwrap()
            .unwrap()
            .client_cert_chain,
        vec![cert]
    );
}
async fn stale_token() {
    let f = Fixture::new(now() - 3600).await;
    f.stage();
    let token = f
        .client
        .dial_credentials()
        .unwrap()
        .unwrap()
        .pending
        .unwrap();
    f.stage();
    let bound = f.read("bound.json");
    let pending = f.read("renewal.json");
    assert!(!f.client.promote_renewal(&token).unwrap());
    assert_eq!(f.read("bound.json"), bound);
    assert_eq!(f.read("renewal.json"), pending);
}
#[tokio::test]
async fn stale_promote_token_changes_nothing() {
    stale_token().await;
}
#[cfg(unix)]
#[tokio::test]
async fn pending_and_promoted_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(now() - 3600).await;
    f.stage();
    assert_eq!(
        std::fs::metadata(f.dir.path().join("renewal.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let token = f
        .client
        .dial_credentials()
        .unwrap()
        .unwrap()
        .pending
        .unwrap();
    assert!(f.client.promote_renewal(&token).unwrap());
    assert_eq!(
        std::fs::metadata(f.dir.path().join("bound.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}
#[tokio::test]
async fn reset_removes_pending_and_unbound_renewal_operations_are_safe() {
    let f = Fixture::new(now() - 3600).await;
    f.stage();
    let token = f
        .client
        .dial_credentials()
        .unwrap()
        .unwrap()
        .pending
        .unwrap();
    let req = f.client.renewal_request().unwrap();
    let bundle = f
        .bundle(&req, &f.ca, &req.csr, "node", "node", now())
        .sign(&f.ca)
        .unwrap();
    std::fs::write(f.dir.path().join("trust.json"), b"test").unwrap();
    f.client.reset().unwrap();
    assert!(!f.dir.path().join("trust.json").exists());
    assert!(!f.dir.path().join("renewal.json").exists());
    assert!(f.client.renewal_request().is_err());
    assert!(f.client.store_renewal(&bundle, &req.nonce).is_err());
    assert!(f.client.dial_credentials().unwrap().is_none());
    assert!(!f.client.promote_renewal(&token).unwrap());
    let f = Fixture::new(now() - 3600).await;
    f.stage();
    PairingClient::reset_dir(f.dir.path(), App::Client).unwrap();
    assert!(!f.dir.path().join("renewal.json").exists());
}
#[tokio::test]
async fn second_handle_observes_pending_and_promotion() {
    let f = Fixture::new(now() - 3600).await;
    let second = open(f.dir.path());
    let cert = f.stage();
    let dial = second.dial_credentials().unwrap().unwrap();
    assert_eq!(dial.credentials.client_cert_chain, vec![cert.clone()]);
    assert!(f.client.promote_renewal(&dial.pending.unwrap()).unwrap());
    assert_eq!(
        second
            .bound_credentials()
            .unwrap()
            .unwrap()
            .client_cert_chain,
        vec![cert]
    );
    assert_eq!(second.status().core_addrs, vec!["new:2"]);
}
