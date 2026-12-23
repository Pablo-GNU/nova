//! Transactional renewal for an authenticated mTLS peer.
use nova_pair::SignedBundle;
use nova_pki::Ca;
use crate::{pairing::{pki_role, signed_bundle}, storage::{self, CertStatus, Certificate, NewAuditEntry, NodeStatus, Store}};

pub struct Presented<'a> { pub id: &'a str, pub role: storage::Role, pub serial: &'a str }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused { Revoked, KeyMismatch, InvalidCsr, RateLimited, Unavailable }
impl From<Refused> for nova_proto::CertRenewReason {
    fn from(value: Refused) -> Self {
        match value { Refused::Revoked => Self::Revoked, Refused::KeyMismatch => Self::KeyMismatch, Refused::InvalidCsr => Self::InvalidCsr, Refused::RateLimited => Self::RateLimited, Refused::Unavailable => Self::Unavailable }
    }
}

/// The peer fields must originate from the authenticated mTLS certificate, not the request.
#[allow(clippy::too_many_arguments)]
pub fn renew(store: &Store, ca: &Ca, core_addrs: &[String], peer: Presented<'_>, csr_hex: &str, nonce: &str, now: i64) -> Result<SignedBundle, Refused> {
    let run = || -> Result<SignedBundle, Refused> {
        if !csr_hex.is_ascii() || !csr_hex.len().is_multiple_of(2) { return Err(Refused::InvalidCsr); }
        let csr: Vec<u8> = (0..csr_hex.len()).step_by(2).map(|i| u8::from_str_radix(&csr_hex[i..i+2], 16)).collect::<Result<_, _>>().map_err(|_| Refused::InvalidCsr)?;
        let fingerprint = nova_pki::csr_fingerprint(&csr).map_err(|_| Refused::InvalidCsr)?;
        let result = store.transaction(|s| {
            let node = match s.get_node(peer.id) { Ok(node) => node, Err(storage::Error::NotFound { .. }) => return Ok(Err(Refused::Revoked)), Err(e) => return Err(e) };
            if node.status == NodeStatus::Revoked || node.role != peer.role { return Ok(Err(Refused::Revoked)); }
            if s.cert_status(peer.serial)? != CertStatus::Valid { return Ok(Err(Refused::Revoked)); }
            let cert = match s.get_certificate(peer.serial) { Ok(cert) => cert, Err(storage::Error::NotFound { .. }) => return Ok(Err(Refused::Revoked)), Err(e) => return Err(e) };
            if cert.node_id != node.id { return Ok(Err(Refused::Revoked)); }
            if fingerprint != node.fingerprint { return Ok(Err(Refused::KeyMismatch)); }
            if s.count_renewals_since(&node.id, now.saturating_sub(86400))? >= 5 { return Ok(Err(Refused::RateLimited)); }
            let unavailable = |e: String| storage::Error::InvalidState(e);
            let issued = ca.issue_client(&csr, &node.id, pki_role(node.role), now).map_err(|e| unavailable(e.to_string()))?;
            let issued_key = nova_pki::cert_spki_fingerprint(&issued.der).map_err(|e| unavailable(e.to_string()))?;
            if issued_key != node.fingerprint { return Err(unavailable("issued key fingerprint mismatch".into())); }
            let bundle = signed_bundle(ca, core_addrs, &node.id, node.role, nonce, &issued).map_err(|e| unavailable(e.to_string()))?;
            s.insert_certificate(&Certificate { serial: issued.serial.clone(), node_id: node.id.clone(), role: node.role, fingerprint: issued.fingerprint, bundle_sent_at: Some(now), not_before: issued.not_before, not_after: issued.not_after, revoked_at: None, revoke_reason: None })?;
            s.append_audit(&NewAuditEntry { ts: now, actor: node.id.clone(), action: "cert.renew".into(), target_node: Some(node.id), params_json: serde_json::json!({"old_serial":peer.serial,"new_serial":issued.serial,"not_after":issued.not_after}).to_string(), outcome: "ok".into() })?;
            Ok(Ok(bundle))
        });
        match result { Ok(r) => r, Err(e) => { eprintln!("cert.renew {} Unavailable: {e}", peer.id); Err(Refused::Unavailable) } }
    };
    let result = run();
    if let Err(reason) = result { if reason != Refused::Unavailable { eprintln!("cert.renew {} {reason:?}", peer.id); } }
    result
}
