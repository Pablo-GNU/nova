use nova_pair::{
    connect, hex, Announcement, Announcer, App, Bundle, ClientInfo, PairingClient, RenewalRequest,
};
use nova_pki::Ca;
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
}

use nova_pair::renewal::{RenewalOutcome, RenewalReply, Renewer, RetryReason};

fn make_renewer(client: PairingClient) -> Renewer {
    let credentials = client.bound_credentials().unwrap().unwrap();
    Renewer::new(client, &credentials)
}

fn send(r: &mut Renewer, t: i64) -> nova_pair::renewal::RenewalSend {
    let request = r.poll(12, t).unwrap().unwrap();
    r.sent("id", t);
    request
}
fn reply_bundle(f: &Fixture, request: &nova_pair::renewal::RenewalSend) -> nova_pair::SignedBundle {
    let csr = (0..request.csr.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&request.csr[i..i + 2], 16).unwrap())
        .collect::<Vec<_>>();
    let cert =
        f.ca.issue_client(&csr, "node", App::Client.role(), now())
            .unwrap();
    Bundle {
        node_id: "node".into(),
        role: "node".into(),
        nonce: request.nonce.clone(),
        core_addrs: vec!["new:2".into()],
        ca_cert: hex(f.ca.cert_der()),
        client_cert: hex(&cert.der),
    }
    .sign(&f.ca)
    .unwrap()
}

#[tokio::test]
async fn pending_newest_certificate_controls_renewal_and_can_be_replaced() {
    let t = now();
    let f = Fixture::new(t - 21 * 86400).await;
    let original = f.read("bound.json");
    let request = f.client.renewal_request().unwrap();
    let pending = f.bundle(&request, &f.ca, &request.csr, "node", "node", t - 11 * 86400);
    f.client.store_renewal(&pending.sign(&f.ca).unwrap(), &request.nonce).unwrap();
    let old_pending = f.client.dial_credentials().unwrap().unwrap();
    let mut r = make_renewer(f.client.clone());
    assert!(r.poll(12, old_pending.not_after - 20 * 86400 - 12 * 3600 - 1).unwrap().is_none());
    let request = send(&mut r, t);
    let bundle = reply_bundle(&f, &request);
    assert!(matches!(r.reply("id", RenewalReply::Bundle(&bundle), t), RenewalOutcome::Stored));
    let replacement = r.dial().unwrap().unwrap();
    assert!(replacement.pending.is_some());
    assert_ne!(replacement.credentials.client_cert_chain, old_pending.credentials.client_cert_chain);
    assert!(replacement.not_after > old_pending.not_after);
    assert_eq!(f.read("bound.json"), original);
}

#[tokio::test]
async fn threshold_and_jitter() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    let end = f.client.dial_credentials().unwrap().unwrap().not_after;
    let mut r = make_renewer(f.client.clone());
    assert!(r
        .poll(12, end - 20 * 86400 - 12 * 3600 - 1)
        .unwrap()
        .is_none());
    assert!(r.poll(12, end - 20 * 86400).unwrap().is_some());
}
#[tokio::test]
async fn one_in_flight_and_timeout() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    let mut r = make_renewer(f.client.clone());
    let req = send(&mut r, t);
    assert!(r.poll(12, t + 119).unwrap().is_none());
    let bundle = reply_bundle(&f, &req);
    assert!(matches!(
        r.reply("id", RenewalReply::Bundle(&bundle), t + 119),
        RenewalOutcome::Stored
    ));
    let f = Fixture::new(t - 11 * 86400).await;
    let mut r = make_renewer(f.client.clone());
    let _ = send(&mut r, t);
    assert!(r.poll(12, t + 120).unwrap().is_none());
    assert!(r.poll(12, t + 120 + 3599).unwrap().is_none());
    assert!(r.poll(12, t + 120 + 4200).unwrap().is_some());
}
#[tokio::test]
async fn retries_for_every_reason_and_invalid_bundle() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    for (reason, delay) in [
        (RetryReason::Unavailable, 4200),
        (RetryReason::RateLimited, 86400),
        (RetryReason::Revoked, 86400),
        (RetryReason::KeyMismatch, 86400),
        (RetryReason::InvalidCsr, 86400),
        (RetryReason::Unknown, 86400),
    ] {
        let mut r = make_renewer(f.client.clone());
        let _ = send(&mut r, t);
        assert!(matches!(
            r.reply("id", RenewalReply::Refused(reason), t),
            RenewalOutcome::Failed
        ));
        let earliest = if delay == 86400 { 86400 } else { 3600 };
        assert!(r.poll(12, t + earliest - 1).unwrap().is_none());
        assert!(r.poll(12, t + delay).unwrap().is_some());
    }
    let mut r = make_renewer(f.client.clone());
    let req = send(&mut r, t);
    let mut bad = reply_bundle(&f, &req);
    bad.sig[0] ^= 1;
    assert!(matches!(
        r.reply("id", RenewalReply::Bundle(&bad), t),
        RenewalOutcome::InvalidBundle(_)
    ));
    assert!(r.poll(12, t + 3599).unwrap().is_none());
    assert!(r.poll(12, t + 4200).unwrap().is_some());
}
#[tokio::test]
async fn disconnect_and_wall_clock_jumps_do_not_bypass_delay() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    let mut r = make_renewer(f.client.clone());
    let _ = send(&mut r, t);
    r.disconnected(t);
    r.disconnected(t);
    assert!(r.poll(12, t - 100000).unwrap().is_none());
    assert!(r.poll(12, t - 100000 + 3599).unwrap().is_none());
    assert!(r.poll(12, t - 100000 + 86400).unwrap().is_some());
}
#[tokio::test]
async fn old_minor_leaves_state_untouched() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    let mut r = make_renewer(f.client.clone());
    let _ = send(&mut r, t);
    assert!(r.poll(11, t + 100000).unwrap().is_none());
    assert!(matches!(
        r.reply("id", RenewalReply::Refused(RetryReason::Unavailable), t + 1),
        RenewalOutcome::Failed
    ));
    assert!(r.poll(12, t + 3600).unwrap().is_none());
}
#[tokio::test]
async fn storage_error_is_reported_and_delayed() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    let mut r = make_renewer(f.client.clone());
    std::fs::write(f.dir.path().join("bound.json"), b"bad").unwrap();
    assert!(r.poll(12, t).is_err());
    assert!(r.poll(12, t + 1).unwrap().is_none());
}
#[tokio::test]
async fn cycle_promotes_only_after_accept_and_restart_suppresses() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    let original = f.read("bound.json");
    let mut r = make_renewer(f.client.clone());
    let req = send(&mut r, t);
    let bundle = reply_bundle(&f, &req);
    assert!(matches!(
        r.reply("id", RenewalReply::Bundle(&bundle), t),
        RenewalOutcome::Stored
    ));
    assert_eq!(f.read("bound.json"), original);
    let dial = r.dial().unwrap().unwrap();
    assert!(dial.pending.is_some());
    assert!(r.poll(12, t + 100000).unwrap().is_none());
    let mut restarted = make_renewer(f.client.clone());
    assert!(restarted.poll(12, t + 100000).unwrap().is_none());
    assert!(r.accepted(dial.pending.as_ref()).unwrap());
    assert_ne!(f.read("bound.json"), original);
    assert!(r.dial().unwrap().unwrap().pending.is_none());
}
#[tokio::test]
async fn refused_falls_back_only_if_old_valid() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    let mut r = make_renewer(f.client.clone());
    assert!(!r.refused(None).unwrap());
    let pending = f.stage();
    let raw = f.read("renewal.json");
    let token = r.dial().unwrap().unwrap().pending.unwrap();
    assert!(r.refused(Some(&token)).unwrap());
    assert_eq!(f.read("renewal.json"), raw);
    let old = r.dial().unwrap().unwrap();
    assert_eq!(old.credentials.client_cert_chain, vec![f.old.clone()]);
    assert!(old.pending.is_none());
    assert!(!r.refused(None).unwrap());
    assert!(!r.refused(Some(&token)).unwrap());
    let restarted = make_renewer(f.client.clone());
    assert_eq!(restarted.dial().unwrap().unwrap().credentials.client_cert_chain, vec![pending]);
    assert!(r.poll(12, t).unwrap().is_none());
    let f = Fixture::new(t - 31 * 86400).await;
    f.stage();
    let mut r = make_renewer(f.client.clone());
    let token = r.dial().unwrap().unwrap().pending.unwrap();
    assert!(!r.refused(Some(&token)).unwrap());
    assert!(r.dial().unwrap().unwrap().pending.is_some());
}
#[tokio::test]
async fn refused_retry_delay_starts_at_refusal() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    f.stage();
    let mut r = make_renewer(f.client.clone());
    let token = r.dial().unwrap().unwrap().pending.unwrap();
    assert!(r.refused(Some(&token)).unwrap());
    assert!(r.poll(12, now() + 3599).unwrap().is_none());
    let request = send(&mut r, now() + 4201);
    let bundle = reply_bundle(&f, &request);
    assert!(matches!(r.reply("id", RenewalReply::Bundle(&bundle), now() + 4201), RenewalOutcome::Stored));
    let replacement = r.dial().unwrap().unwrap();
    assert!(replacement.pending.is_some());
    assert_ne!(replacement.pending, Some(token));
}

#[tokio::test]
async fn refused_pending_is_reused_after_old_expiry() {
    let t = now();
    let f = Fixture::new(t - 30 * 86400 + 4).await;
    let pending = f.stage();
    let mut r = make_renewer(f.client.clone());
    let token = r.dial().unwrap().unwrap().pending.unwrap();
    assert!(r.refused(Some(&token)).unwrap());
    assert!(r.dial().unwrap().unwrap().pending.is_none());
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    let dial = r.dial().unwrap().unwrap();
    assert_eq!(dial.pending, Some(token.clone()));
    assert!(!r.refused(Some(&token)).unwrap());
    assert_eq!(dial.credentials.client_cert_chain, vec![pending]);
    assert!(f.dir.path().join("renewal.json").exists());
}
#[tokio::test]
async fn wrong_ref_and_late_reply_do_not_store() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    let original = f.read("bound.json");
    let mut r = make_renewer(f.client.clone());
    let req = send(&mut r, t);
    let b = reply_bundle(&f, &req);
    assert!(matches!(
        r.reply("wrong", RenewalReply::Bundle(&b), t),
        RenewalOutcome::Ignored
    ));
    assert!(matches!(
        r.reply("id", RenewalReply::Bundle(&b), t + 120),
        RenewalOutcome::Ignored
    ));
    assert_eq!(f.read("bound.json"), original);
    assert!(!f.dir.path().join("renewal.json").exists());
    assert!(r.poll(12, t + 121).unwrap().is_none());
}
#[tokio::test]
async fn request_secrets_not_debuggable() {
    let t = now();
    let f = Fixture::new(t - 11 * 86400).await;
    let mut r = make_renewer(f.client.clone());
    let req = send(&mut r, t);
    let debug = format!("{:?}", req);
    assert!(!debug.contains(&req.csr));
    assert!(!debug.contains(&req.nonce));
}
