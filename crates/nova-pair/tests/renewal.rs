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
